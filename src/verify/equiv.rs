//! Round-trip functional equivalence verifier comparing input `CpldIr` against decoded `.jed` fuses.

use std::collections::BTreeMap;

use crate::chipdb::ChipDb;
use crate::ir::{CpldIr, Cube, FitterOptions, SignalKind, StorageKind, VarMask};
use crate::pnr::FitResult;
use crate::verify::decode::{ChipSimState, decode_fuses};

/// Deterministic xorshift64 PRNG for high-coverage vector verification when state+input > 12 bits.
struct XorShift64(u64);

impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_varmask(&mut self) -> VarMask {
        let lo = ((self.next() as u128) << 64) | (self.next() as u128);
        let hi = ((self.next() as u128) << 64) | (self.next() as u128);
        VarMask([lo, hi])
    }
}

/// Evaluate `CpldIr` combinational nodes, output pins, and next-state register inputs
/// for a given assignment to primary inputs and registers.
fn eval_ir(
    ir: &CpldIr,
    mut sig_bits: VarMask,
    open_drain_default: bool,
) -> Result<(VarMask, Vec<Option<bool>>, Vec<(bool, bool, bool, bool, bool)>), String> {
    let base_inputs = sig_bits;
    // Relax intermediate CombNodes, transparent latches, and bidirectional pad readbacks to fixed point
    let max_iters = ir.nodes.len() + ir.outputs.len() + ir.registers.len() + 8;
    let mut converged = false;
    for _ in 0..max_iters {
        let prev = sig_bits;
        for node in &ir.nodes {
            sig_bits.set(node.signal, node.expr.eval(sig_bits));
        }
        for reg in &ir.registers {
            if reg.kind == StorageKind::Latch {
                let raw_d = reg.data.eval(sig_bits);
                let clk = reg.clk.eval(sig_bits);
                let ce = reg.ce.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(true);
                let ar = reg.ar.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(false);
                let ap = reg.ap.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(false);
                let eff_q = if ar {
                    false
                } else if ap {
                    true
                } else if clk && ce {
                    raw_d
                } else {
                    base_inputs.contains(reg.signal)
                };
                sig_bits.set(reg.signal, eff_q);
            }
        }
        // Update bidirectional pad readbacks (restoring external stimulus when not actively driving)
        for out in &ir.outputs {
            if let Some(fb_sig) = out.bidir_feedback_sig {
                let oe_on = out.oe.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(true);
                let data_v = out.data.eval(sig_bits);
                let eff_od = out.open_drain || open_drain_default;
                let actively_driving = if eff_od {
                    oe_on && !data_v
                } else {
                    oe_on
                };
                if actively_driving {
                    let driven_v = if eff_od { false } else { data_v };
                    sig_bits.set(fb_sig, driven_v);
                } else {
                    sig_bits.set(fb_sig, base_inputs.contains(fb_sig));
                }
            }
        }
        if sig_bits == prev {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err("IR combinational evaluation failed to converge".to_string());
    }

    let mut out_vals = Vec::with_capacity(ir.outputs.len());
    for out in &ir.outputs {
        let oe_on = out.oe.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(true);
        let data_v = out.data.eval(sig_bits);
        let driven = if out.open_drain || open_drain_default {
            if oe_on && !data_v { Some(false) } else { None }
        } else if oe_on {
            Some(data_v)
        } else {
            None
        };
        out_vals.push(driven);
    }

    // For each register: compute effective (next_d, clk, ce, ar, as)
    let mut reg_evals = Vec::with_capacity(ir.registers.len());
    for reg in &ir.registers {
        let raw_d = reg.data.eval(sig_bits);
        let cur_q = sig_bits.contains(reg.signal);
        let eff_d = match reg.kind {
            StorageKind::Dff | StorageKind::Latch => raw_d,
            StorageKind::Tff => raw_d ^ cur_q,
        };
        let clk = reg.clk.eval(sig_bits);
        let ce = reg.ce.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(true);
        let ar = reg.ar.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(false);
        let ap = reg.ap.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(false);
        reg_evals.push((eff_d, clk, ce, ar, ap));
    }

    Ok((sig_bits, out_vals, reg_evals))
}

/// Decode `fuses` and verify functional equivalence and configuration fuses against `ir` and `options`.
///
/// Uses exhaustive truth-table verification for `<= 12` primary+register variables (up to 4096
/// vectors) and up to 4096 cube-targeted + boundary + pseudo-random vectors for larger designs.
pub fn verify_fitted_bitstream(
    db: &ChipDb,
    ir: &CpldIr,
    fit: &FitResult,
    fuses: &[u8],
    options: &FitterOptions,
) -> Result<(), String> {
    let decoded = decode_fuses(db, fuses)?;
    if !decoded.armed {
        return Err("verification failed: generated bitstream left arming_switch in 'safe' mode".to_string());
    }
    if decoded.jtag_enabled != options.jtag_enabled {
        return Err(format!(
            "config mismatch: jtag_enabled expected {}, got {}",
            options.jtag_enabled, decoded.jtag_enabled
        ));
    }
    let exp_term = if options.pin_keeper {
        "bus_keeper"
    } else {
        "high_z"
    };
    if let Some(got_term) = decoded.config_opts.get("termination") {
        if got_term != exp_term {
            return Err(format!(
                "config mismatch: termination expected '{exp_term}', got '{got_term}'"
            ));
        }
    }
    let exp_sec = if options.security { "on" } else { "off" };
    if let Some(got_sec) = decoded.config_opts.get("read_protection") {
        if got_sec != exp_sec {
            return Err(format!(
                "config mismatch: read_protection expected '{exp_sec}', got '{got_sec}'"
            ));
        }
    }
    if let Some(got_rh) = decoded.config_opts.get("reset_hysteresis") {
        let exp_rh = if options.power_reset_hysteresis {
            "large"
        } else {
            "small"
        };
        if got_rh != exp_rh {
            return Err(format!(
                "config mismatch: reset_hysteresis expected '{exp_rh}', got '{got_rh}'"
            ));
        }
    }
    if let Some(exp_ues) = options.ues_ascii {
        if decoded.user_bytes.len() >= 2
            && (decoded.user_bytes[0] != exp_ues[0] || decoded.user_bytes[1] != exp_ues[1])
        {
            return Err(format!(
                "config mismatch: user_bytes expected {:02X?}, got {:02X?}",
                exp_ues,
                &decoded.user_bytes[..2]
            ));
        }
    }

    // Verify per-output electrical options and active macrocell low_power option
    for out in &ir.outputs {
        let is_undriven_inout = out.oe.as_ref().map(|s| s.is_zero()).unwrap_or(false);
        if is_undriven_inout {
            continue;
        }
        let pad = fit
            .output_pads
            .get(&out.name)
            .ok_or_else(|| format!("missing placed pad for output '{}'", out.name))?;
        let mc_idx = db
            .pad_to_macrocell(pad)
            .ok_or_else(|| format!("pad '{pad}' for output '{}' has no macrocell", out.name))?;
        let dmc = &decoded.macrocells[mc_idx];
        // Optimization may legally prove an output's OE is algebraically 0, leaving the
        // pad unconfigured (`oe_mux = "GND"`). The vector loop below still enforces
        // `ir_outs[out_idx] == None` across all vectors.
        if dmc.opts["oe_mux"] == "GND" {
            continue;
        }
        let exp_drv = if out.open_drain || options.open_drain_default {
            "open_drain"
        } else {
            "push_pull"
        };
        if dmc.opts["output_driver"] != exp_drv {
            return Err(format!(
                "output '{}' (MC{}) output_driver mismatch: expected '{exp_drv}', got '{}'",
                out.name,
                mc_idx + 1,
                dmc.opts["output_driver"]
            ));
        }
        let exp_slew = if ir
            .fast_slew_overrides
            .get(&out.name)
            .copied()
            .unwrap_or(out.fast_slew && options.fast_slew_default)
        {
            "fast"
        } else {
            "slow"
        };
        if dmc.opts["slew_rate"] != exp_slew {
            return Err(format!(
                "output '{}' (MC{}) slew_rate mismatch: expected '{exp_slew}', got '{}'",
                out.name,
                mc_idx + 1,
                dmc.opts["slew_rate"]
            ));
        }
    }
    let exp_lp = if options.low_power { "on" } else { "off" };
    for dmc in &decoded.macrocells {
        if dmc.pt_power_on && dmc.opts["low_power"] != exp_lp {
            return Err(format!(
                "MC{} low_power mismatch: expected '{exp_lp}', got '{}'",
                dmc.mc_idx + 1,
                dmc.opts["low_power"]
            ));
        }
    }

    // Verify per-register storage type and required power-on reset state
    let por = decoded.power_on_state();
    for (reg_idx, reg) in ir.registers.iter().enumerate() {
        let mc_idx = *fit.register_mcs.get(&reg_idx).ok_or_else(|| {
            format!(
                "missing placed macrocell for register '{}'",
                ir.signals[reg.signal].name
            )
        })?;
        let rname = &ir.signals[reg.signal].name;
        let exp_storage = match reg.kind {
            StorageKind::Latch => "latch",
            StorageKind::Dff | StorageKind::Tff => "dff",
        };
        let got_storage = decoded.macrocells[mc_idx].opts["storage"].as_str();
        if got_storage != exp_storage {
            return Err(format!(
                "register '{rname}' (MC{}) storage mismatch: expected '{exp_storage}', got '{got_storage}'",
                mc_idx + 1
            ));
        }
        if let Some(exp_init) = reg.init.or(options.power_up_reset) {
            if por.ff_q[mc_idx] != exp_init {
                return Err(format!(
                    "register '{rname}' (MC{}) power-on state mismatch: expected {exp_init}, reset fuse gives {}",
                    mc_idx + 1,
                    por.ff_q[mc_idx]
                ));
            }
        }
    }

    // Collect independent variables: primary inputs, bidir external stimulus, and registers
    let mut free_vars: Vec<(usize, Option<String>, Option<usize>)> = Vec::new();
    for (in_name, sig_id) in &ir.inputs {
        let pad = fit
            .input_pads
            .get(in_name)
            .ok_or_else(|| format!("missing placed pad for input '{in_name}'"))?
            .clone();
        free_vars.push((*sig_id, Some(pad), None));
    }
    for out in &ir.outputs {
        if let Some(fb_sig) = out.bidir_feedback_sig {
            if !free_vars.iter().any(|(s, _, _)| *s == fb_sig) {
                let pad = fit
                    .output_pads
                    .get(&out.name)
                    .ok_or_else(|| format!("missing placed pad for bidir '{}'", out.name))?
                    .clone();
                free_vars.push((fb_sig, Some(pad), None));
            }
        }
    }
    for (reg_idx, reg) in ir.registers.iter().enumerate() {
        let mc_idx = *fit
            .register_mcs
            .get(&reg_idx)
            .ok_or_else(|| format!("missing placed macrocell for register '{}'", ir.signals[reg.signal].name))?;
        free_vars.push((reg.signal, None, Some(mc_idx)));
    }

    let num_free = free_vars.len();
    let exhaustive = num_free <= 12;
    let mut rng = XorShift64(0xA7F1_5024_1508_CAFE);

    let vectors: Vec<VarMask> = if exhaustive {
        (0..(1usize << num_free))
            .map(|v| VarMask([v as u128, 0]))
            .collect()
    } else {
        let mut sig_to_free_pos: BTreeMap<usize, usize> = BTreeMap::new();
        for (pos, &(sig_id, _, _)) in free_vars.iter().enumerate() {
            sig_to_free_pos.insert(sig_id, pos);
        }
        let mut vecs: Vec<VarMask> = Vec::with_capacity(4096);
        vecs.push(VarMask::ZERO);
        vecs.push(VarMask::MAX);
        for bit_pos in 0..num_free.min(256) {
            vecs.push(VarMask::bit(bit_pos));
        }

        // Cube-targeted & 1-bit-flip boundary vectors for high coverage on wide (>12-var) cones
        const TARGETED_CAP: usize = 3072;
        let mut collect_cube = |c: &Cube, out_vecs: &mut Vec<VarMask>| {
            if out_vecs.len() >= TARGETED_CAP || c.is_contradiction() || c.is_tautology() {
                return;
            }
            let mut base = rng.next_varmask();
            let mut lit_positions: Vec<usize> = Vec::new();
            let mut pm = c.pos;
            while let Some(v) = pm.pop_first() {
                if let Some(&pos) = sig_to_free_pos.get(&v) {
                    base.set(pos, true);
                    lit_positions.push(pos);
                }
            }
            let mut nm = c.neg;
            while let Some(v) = nm.pop_first() {
                if let Some(&pos) = sig_to_free_pos.get(&v) {
                    base.set(pos, false);
                    lit_positions.push(pos);
                }
            }
            out_vecs.push(base);
            if let Some(&pos0) = lit_positions.first() {
                if out_vecs.len() < TARGETED_CAP {
                    let mut flipped = base;
                    flipped.set(pos0, !base.contains(pos0));
                    out_vecs.push(flipped);
                }
            }
            if let Some(&pos1) = lit_positions.last() {
                if lit_positions.len() > 1 && out_vecs.len() < TARGETED_CAP {
                    let mut flipped = base;
                    flipped.set(pos1, !base.contains(pos1));
                    out_vecs.push(flipped);
                }
            }
        };
        for out in &ir.outputs {
            for c in &out.data.cubes {
                collect_cube(c, &mut vecs);
            }
            if let Some(ref oe) = out.oe {
                for c in &oe.cubes {
                    collect_cube(c, &mut vecs);
                }
            }
        }
        for reg in &ir.registers {
            for c in &reg.data.cubes {
                collect_cube(c, &mut vecs);
            }
            for c in &reg.clk.cubes {
                collect_cube(c, &mut vecs);
            }
            if let Some(ref ce) = reg.ce {
                for c in &ce.cubes {
                    collect_cube(c, &mut vecs);
                }
            }
            if let Some(ref ar) = reg.ar {
                for c in &ar.cubes {
                    collect_cube(c, &mut vecs);
                }
            }
            if let Some(ref ap) = reg.ap {
                for c in &ap.cubes {
                    collect_cube(c, &mut vecs);
                }
            }
        }
        for node in &ir.nodes {
            for c in &node.expr.cubes {
                collect_cube(c, &mut vecs);
            }
        }
        while vecs.len() < 4096 {
            vecs.push(rng.next_varmask());
        }
        vecs
    };

    for (vec_idx, &sample_bits) in vectors.iter().enumerate() {

        let mut sig_bits = VarMask::ZERO;
        let mut ext_pads: BTreeMap<String, bool> = BTreeMap::new();
        let mut sim_state = ChipSimState {
            ff_q: vec![false; db.macrocells.len()],
        };

        for (bit_pos, (sig_id, pad_opt, mc_opt)) in free_vars.iter().enumerate() {
            let val = sample_bits.contains(bit_pos);
            if val {
                sig_bits.set(*sig_id, true);
            }
            if let Some(pad) = pad_opt {
                ext_pads.insert(pad.clone(), val);
            }
            if let Some(mc_idx) = mc_opt {
                sim_state.ff_q[*mc_idx] = val;
            }
        }

        for sig in &ir.signals {
            if matches!(sig.kind, SignalKind::InputPad | SignalKind::Register) {
                continue;
            }
        }

        let (_settled_ir, ir_outs, ir_regs) = eval_ir(ir, sig_bits, options.open_drain_default)?;
        let chip_eval = decoded.eval_combinational(db, &ext_pads, &sim_state)?;

        for (out_idx, out) in ir.outputs.iter().enumerate() {
            let pad = &fit.output_pads[&out.name];
            let chip_val = *chip_eval
                .driven_pads
                .get(pad)
                .ok_or_else(|| format!("pad '{pad}' for output '{}' is not a macrocell output pad", out.name))?;
            let expected = ir_outs[out_idx];
            if chip_val != expected {
                return Err(format!(
                    "equivalence mismatch on output '{}' (pad {pad}) at vector #{vec_idx}: expected {expected:?}, decoded bitstream produced {chip_val:?}",
                    out.name
                ));
            }
        }

        for (reg_idx, reg) in ir.registers.iter().enumerate() {
            let mc_idx = fit.register_mcs[&reg_idx];
            let (exp_d, exp_clk, exp_ce, exp_ar, exp_as) = ir_regs[reg_idx];
            let got_ar = chip_eval.mc_ff_ar[mc_idx];
            let got_as = chip_eval.mc_ff_as[mc_idx];
            let got_ce = chip_eval.mc_ff_ce[mc_idx];
            let got_clk = chip_eval.mc_ff_clk[mc_idx];
            let got_d = chip_eval.mc_ff_d[mc_idx];

            let rname = &ir.signals[reg.signal].name;
            if got_ar != exp_ar {
                return Err(format!(
                    "register '{rname}' (MC{}) AR mismatch at vector #{vec_idx}: expected {exp_ar}, got {got_ar}",
                    mc_idx + 1
                ));
            }
            if got_as != exp_as {
                return Err(format!(
                    "register '{rname}' (MC{}) AS mismatch at vector #{vec_idx}: expected {exp_as}, got {got_as}",
                    mc_idx + 1
                ));
            }
            if !exp_ar && !exp_as {
                if reg.kind == StorageKind::Latch {
                    // Transparent latches may legally fold CE into the gate enable (`clk' = clk & ce`, `ce' = 1`).
                    let exp_en = exp_clk && exp_ce;
                    let got_en = got_clk && got_ce;
                    if got_en != exp_en {
                        return Err(format!(
                            "register '{rname}' (MC{}) latch enable mismatch at vector #{vec_idx}: expected {exp_en} (clk={exp_clk}, ce={exp_ce}), got {got_en} (clk={got_clk}, ce={got_ce})",
                            mc_idx + 1
                        ));
                    }
                    if exp_en && got_d != exp_d {
                        return Err(format!(
                            "register '{rname}' (MC{}) D mismatch at vector #{vec_idx}: expected {exp_d}, got {got_d}",
                            mc_idx + 1
                        ));
                    }
                } else {
                    if got_clk != exp_clk {
                        return Err(format!(
                            "register '{rname}' (MC{}) CLK mismatch at vector #{vec_idx}: expected {exp_clk}, got {got_clk}",
                            mc_idx + 1
                        ));
                    }
                    let cur_q = sim_state.ff_q[mc_idx];
                    if got_ce != exp_ce {
                        // Allow CE folded into D/T next-state logic (`got_ce == true`, `exp_ce == false`)
                        // ONLY if the decoded next-state `got_d` strictly holds `cur_q`.
                        if got_ce && !exp_ce {
                            if got_d != cur_q {
                                return Err(format!(
                                    "register '{rname}' (MC{}) folded-CE hold mismatch at vector #{vec_idx}: expected hold Q={cur_q}, got D={got_d} (got_ce=true, exp_ce=false)",
                                    mc_idx + 1
                                ));
                            }
                        } else {
                            return Err(format!(
                                "register '{rname}' (MC{}) CE mismatch at vector #{vec_idx}: expected {exp_ce}, got {got_ce}",
                                mc_idx + 1
                            ));
                        }
                    }
                    if exp_ce && got_d != exp_d {
                        return Err(format!(
                            "register '{rname}' (MC{}) D mismatch at vector #{vec_idx}: expected {exp_d}, got {got_d}",
                            mc_idx + 1
                        ));
                    }
                }
            }
        }
    }

    Ok(())
}
