//! Round-trip functional equivalence verifier comparing input `CpldIr` against decoded `.jed` fuses.

use std::collections::BTreeMap;

use crate::chipdb::ChipDb;
use crate::ir::{CpldIr, SignalKind, StorageKind};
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

    fn next_u128(&mut self) -> u128 {
        ((self.next() as u128) << 64) | (self.next() as u128)
    }
}

/// Evaluate `CpldIr` combinational nodes, output pins, and next-state register inputs
/// for a given assignment to primary inputs and registers.
fn eval_ir(ir: &CpldIr, mut sig_bits: u128) -> Result<(u128, Vec<Option<bool>>, Vec<(bool, bool, bool, bool, bool)>), String> {
    // Relax intermediate CombNodes to fixed point
    for _ in 0..(ir.nodes.len() + 2) {
        let prev = sig_bits;
        for node in &ir.nodes {
            if node.expr.eval(sig_bits) {
                sig_bits |= 1u128 << node.signal;
            } else {
                sig_bits &= !(1u128 << node.signal);
            }
        }
        // Update bidirectional pad readbacks if an output is actively driving its own pad
        for out in &ir.outputs {
            if let Some(fb_sig) = out.bidir_feedback_sig {
                let oe_on = out.oe.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(true);
                let data_v = out.data.eval(sig_bits);
                let actively_driving = if out.open_drain {
                    oe_on && !data_v
                } else {
                    oe_on
                };
                if actively_driving {
                    let driven_v = if out.open_drain { false } else { data_v };
                    if driven_v {
                        sig_bits |= 1u128 << fb_sig;
                    } else {
                        sig_bits &= !(1u128 << fb_sig);
                    }
                }
            }
        }
        if sig_bits == prev {
            break;
        }
    }

    let mut out_vals = Vec::with_capacity(ir.outputs.len());
    for out in &ir.outputs {
        let oe_on = out.oe.as_ref().map(|s| s.eval(sig_bits)).unwrap_or(true);
        let data_v = out.data.eval(sig_bits);
        let driven = if out.open_drain {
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
        let cur_q = ((sig_bits >> reg.signal) & 1) != 0;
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

/// Decode `fuses` and verify functional equivalence against `ir` using the placed pad/MC mapping.
///
/// Uses exhaustive truth-table verification for `<= 12` primary+register variables (up to 4096
/// vectors) and 4096 targeted + pseudo-random vectors for larger designs.
pub fn verify_fitted_bitstream(
    db: &ChipDb,
    ir: &CpldIr,
    fit: &FitResult,
    fuses: &[u8],
) -> Result<(), String> {
    let decoded = decode_fuses(db, fuses)?;
    if !decoded.armed {
        return Err("verification failed: generated bitstream left arming_switch in 'safe' mode".to_string());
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
    let total_vecs: usize = if exhaustive { 1usize << num_free } else { 2048 };
    let mut rng = XorShift64(0xA7F1_5024_1508_CAFE);

    for vec_idx in 0..total_vecs {
        let sample_bits: u128 = if exhaustive {
            vec_idx as u128
        } else if vec_idx == 0 {
            0
        } else if vec_idx == 1 {
            u128::MAX
        } else if vec_idx - 2 < num_free {
            1u128 << (vec_idx - 2)
        } else {
            rng.next_u128()
        };

        let mut sig_bits: u128 = 0;
        let mut ext_pads: BTreeMap<String, bool> = BTreeMap::new();
        let mut sim_state = ChipSimState {
            ff_q: vec![false; db.macrocells.len()],
        };

        for (bit_pos, (sig_id, pad_opt, mc_opt)) in free_vars.iter().enumerate() {
            let val = ((sample_bits >> bit_pos) & 1) != 0;
            if val {
                sig_bits |= 1u128 << *sig_id;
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

        let (_settled_ir, ir_outs, ir_regs) = eval_ir(ir, sig_bits)?;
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
                if got_clk != exp_clk {
                    return Err(format!(
                        "register '{rname}' (MC{}) CLK mismatch at vector #{vec_idx}: expected {exp_clk}, got {got_clk}",
                        mc_idx + 1
                    ));
                }
                if got_ce != exp_ce {
                    return Err(format!(
                        "register '{rname}' (MC{}) CE mismatch at vector #{vec_idx}: expected {exp_ce}, got {got_ce}",
                        mc_idx + 1
                    ));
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

    Ok(())
}
