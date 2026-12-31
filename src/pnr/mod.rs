//! Joint Placer, Global Net Promoter, Cascade Legalizer, UIM Bipartite Router,
//! and Hardware Fuse Encoder.

pub mod uim;

use std::collections::{BTreeMap, BTreeSet};

use crate::chipdb::{ChipDb, SignalSource};
use crate::ir::{CpldIr, Cube, FitterOptions, IrNode, PreassignMode, SignalKind, Sop, StorageKind, VarMask};
use crate::opt::synthesize_comb_cone;
use crate::pack::{ClearSource, ClockSource, EncCube, OeSource, PackedUnit, find_best_foldback_group, pack_design};
use crate::pnr::uim::route_block_uim;

#[derive(Debug, Clone)]
pub struct BlockStat {
    pub block_name: String,
    pub used_mcs: usize,
    pub used_uim: usize,
    pub used_foldbacks: usize,
    pub used_cascades: usize,
}

#[derive(Debug, Clone)]
pub struct FitResult {
    pub fuses: Vec<u8>,
    pub input_pads: BTreeMap<String, String>,
    pub output_pads: BTreeMap<String, String>,
    pub register_mcs: BTreeMap<usize, usize>,
    pub used_macrocells: usize,
    pub used_product_terms: usize,
    pub used_foldbacks: usize,
    pub max_cascade_hops: usize,
    pub max_comb_levels: usize,
    pub has_comb_paths: bool,
    pub uses_global_clock: bool,
    pub uses_array_clock: bool,
    pub uses_pterm_ce: bool,
    pub uses_pterm_oe: bool,
    pub uses_pterm_async: bool,
    pub has_array_reg_data: bool,
    pub any_slow_slew_output: bool,
    pub block_stats: Vec<BlockStat>,
    pub pin_summary: Vec<String>,
}

struct Rng64(u64);
impl Rng64 {
    fn next_usize(&mut self, bound: usize) -> usize {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x as usize) % bound
    }
}

/// Compute conservative per-output sum-product-term cube caps imposed by pin-locked
/// half-block cascade boundaries (used by speed-mode critical-path flattening).
pub fn compute_locked_output_cube_caps(
    db: &ChipDb,
    package: &str,
    ir: &CpldIr,
    options: &FitterOptions,
) -> BTreeMap<usize, usize> {
    let mut caps = BTreeMap::new();
    if options.preassign == PreassignMode::Ignore {
        return caps;
    }
    let Some(pkg_pins) = db.packages.get(package) else {
        return caps;
    };
    let mut locked_out_mcs: BTreeSet<usize> = BTreeSet::new();
    let mut out_locked_mc: Vec<Option<usize>> = vec![None; ir.outputs.len()];
    for (oidx, out) in ir.outputs.iter().enumerate() {
        if let Some(&pin) = ir.pin_constraints.get(&out.name) {
            if let Some(pad) = db.pin_to_pad(package, pin) {
                if let Some(mc_idx) = db.pad_to_macrocell(pad) {
                    if pkg_pins.contains_key(pad) {
                        locked_out_mcs.insert(mc_idx);
                        out_locked_mc[oidx] = Some(mc_idx);
                    }
                }
            }
        } else if let Some(&mc_num) = ir.mc_constraints.get(&out.name).or_else(|| {
            out.direct_reg
                .and_then(|r| ir.mc_constraints.get(&ir.signals[ir.registers[r].signal].name))
        }) {
            if mc_num >= 1 && mc_num <= db.macrocells.len() {
                let mc_idx = mc_num - 1;
                if pkg_pins.contains_key(&db.macrocells[mc_idx].pad) {
                    locked_out_mcs.insert(mc_idx);
                    out_locked_mc[oidx] = Some(mc_idx);
                }
            }
        }
    }
    for &mc_num in ir.mc_constraints.values() {
        if mc_num >= 1 && mc_num <= db.macrocells.len() {
            locked_out_mcs.insert(mc_num - 1);
        }
    }
    for (oidx, opt_mc) in out_locked_mc.into_iter().enumerate() {
        let Some(mc_idx) = opt_mc else {
            continue;
        };
        let half_start = (mc_idx / 8) * 8;
        let mut max_donors = 0usize;
        let mut cursor = mc_idx;
        while cursor > half_start {
            let prev = cursor - 1;
            if locked_out_mcs.contains(&prev) {
                break;
            }
            max_donors += 1;
            cursor = prev;
        }
        let mut local_cap = 5usize;
        if let Some(ridx) = ir.outputs[oidx].direct_reg {
            let reg = &ir.registers[ridx];
            if reg.ce.is_some()
                || reg
                    .clk
                    .cubes
                    .first()
                    .map(|c| c.literal_count() > 1)
                    .unwrap_or(false)
            {
                local_cap = local_cap.saturating_sub(1);
            }
            if reg.ap.is_some() || ir.outputs[oidx].oe.is_some() {
                local_cap = local_cap.saturating_sub(1);
            }
            if let Some(ref ar_s) = reg.ar {
                let is_pin_r = ar_s.cubes.len() == 1
                    && ar_s.cubes[0].literal_count() == 1
                    && ir
                        .pin_constraints
                        .get(&ir.signals[ar_s.cubes[0].used_vars_mask().first_var().unwrap_or(0)].name)
                        .and_then(|&p| db.pin_to_pad(package, p))
                        == Some("R");
                if !is_pin_r {
                    local_cap = local_cap.saturating_sub(1);
                }
            }
        } else if ir.outputs[oidx].oe.is_some() {
            local_cap = local_cap.saturating_sub(1);
        }
        caps.insert(oidx, local_cap + max_donors * 5);
    }
    caps
}

/// Split excess sum product terms off a pin-locked unit that lacks enough upstream cascade slots
/// in its 8-MC half-block, creating movable auxiliary buried `CombNode`s.
fn legalize_locked_cascades(
    db: &ChipDb,
    package: &str,
    ir: &mut CpldIr,
    options: &FitterOptions,
) -> Result<(), String> {
    if options.preassign == PreassignMode::Ignore {
        return Ok(());
    }
    let pkg_pins = db
        .packages
        .get(package)
        .ok_or_else(|| format!("unsupported package '{package}'"))?;

    // Find which macrocell indices are locked by outputs or buried MC constraints
    let mut locked_out_mcs: BTreeSet<usize> = BTreeSet::new();
    let mut out_locked_mc: Vec<Option<usize>> = vec![None; ir.outputs.len()];
    for (oidx, out) in ir.outputs.iter().enumerate() {
        if let Some(&pin) = ir.pin_constraints.get(&out.name) {
            if let Some(pad) = db.pin_to_pad(package, pin) {
                if let Some(mc_idx) = db.pad_to_macrocell(pad) {
                    if pkg_pins.contains_key(pad) {
                        locked_out_mcs.insert(mc_idx);
                        out_locked_mc[oidx] = Some(mc_idx);
                    }
                }
            }
        } else if let Some(&mc_num) = ir.mc_constraints.get(&out.name).or_else(|| {
            out.direct_reg
                .and_then(|r| ir.mc_constraints.get(&ir.signals[ir.registers[r].signal].name))
        }) {
            if mc_num >= 1 && mc_num <= db.macrocells.len() {
                let mc_idx = mc_num - 1;
                if pkg_pins.contains_key(&db.macrocells[mc_idx].pad) {
                    locked_out_mcs.insert(mc_idx);
                    out_locked_mc[oidx] = Some(mc_idx);
                }
            }
        }
    }
    for &mc_num in ir.mc_constraints.values() {
        if mc_num >= 1 && mc_num <= db.macrocells.len() {
            locked_out_mcs.insert(mc_num - 1);
        }
    }

    // Count registers likely to have an idle PT1 Foldback slot (`sum_cubes <= 2`, no AP)
    let pt1_donor_supply = ir
        .registers
        .iter()
        .filter(|r| {
            r.ap.is_none()
                && crate::opt::try_synthesize_reg_cone(
                    r.kind,
                    r.signal,
                    &r.data,
                    r.init.or(options.power_up_reset),
                )
                .map(|c| c.sum_cubes.len() <= 2)
                .unwrap_or(false)
        })
        .count();

    // Check each locked combinational or registered output for cascade blockage in its 8-MC half-block
    for oidx in 0..ir.outputs.len() {
        let Some(mc_idx) = out_locked_mc[oidx] else {
            continue;
        };
        // Count maximum contiguous free upstream macrocells in the same 8-MC half-block.
        // Note: JTAG-reserved pads (`oe_mux = GND`) leave their macrocells available for buried/cascade logic!
        let half_start = (mc_idx / 8) * 8;
        let mut max_donors = 0usize;
        let mut cursor = mc_idx;
        while cursor > half_start {
            let prev = cursor - 1;
            if locked_out_mcs.contains(&prev) {
                break;
            }
            max_donors += 1;
            cursor = prev;
        }

        if let Some(reg_idx) = ir.outputs[oidx].direct_reg {
            let reg = &ir.registers[reg_idx];
            let primary_in_mask = ir
                .inputs
                .iter()
                .fold(VarMask::ZERO, |mut m, &(_, s)| {
                    m.set(s, true);
                    m
                });
            let clk_can_use_gclk =
                if reg.clk.cubes.len() == 1 && reg.clk.cubes[0].literal_count() == 1 {
                    if let Some(sig_id) = reg.clk.cubes[0].used_vars_mask().first_var() {
                        if primary_in_mask.contains(sig_id) {
                            let clk3 = db.specials.get("CLK3").map(|s| s.as_str());
                            match ir
                                .pin_constraints
                                .get(&ir.signals[sig_id].name)
                                .and_then(|&p| db.pin_to_pad(package, p))
                            {
                                Some(pad) => pad == "C1" || pad == "C2" || Some(pad) == clk3,
                                None => true,
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
            let folded_ce_data = if !clk_can_use_gclk && reg.kind != StorageKind::Latch {
                if let Some(ref ce_s) = reg.ce {
                    if ce_s.is_zero() {
                        Some(match reg.kind {
                            StorageKind::Tff => Sop::zero(),
                            StorageKind::Dff => Sop::var(reg.signal, true),
                            StorageKind::Latch => unreachable!(),
                        })
                    } else if ce_s.is_one() {
                        None
                    } else {
                        let q = Sop::var(reg.signal, true);
                        match reg.kind {
                            StorageKind::Tff => crate::opt::try_and_sop(ce_s, &reg.data).ok(),
                            StorageKind::Dff => {
                                crate::opt::try_complement_sop(ce_s).ok().and_then(|nce| {
                                    let t1 = crate::opt::try_and_sop(ce_s, &reg.data).ok()?;
                                    let t2 = crate::opt::try_and_sop(&nce, &q).ok()?;
                                    Some(crate::opt::minimize_sop(&crate::opt::try_or_sop(&t1, &t2).ok()?))
                                })
                            }
                            StorageKind::Latch => unreachable!(),
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let eff_data = folded_ce_data.as_ref().unwrap_or(&reg.data);
            let cone = crate::opt::try_synthesize_reg_cone(
                reg.kind,
                reg.signal,
                eff_data,
                reg.init.or(options.power_up_reset),
            )?;
            let mut local_cap = 5usize;
            if cone.xor_pt2_cube.is_some() {
                local_cap = local_cap.saturating_sub(1);
            }
            if (reg.ce.is_some() && folded_ce_data.is_none())
                || reg.clk.cubes.first().map(|c| c.literal_count() > 1).unwrap_or(false)
            {
                local_cap = local_cap.saturating_sub(1);
            }
            if reg.ap.is_some() || ir.outputs[oidx].oe.is_some() {
                local_cap = local_cap.saturating_sub(1);
            }
            // Note: single-input AR on pin 1 (R) uses GCLR (`0` PTs); only non-pin-1 AR reserves PT3
            if let Some(ref ar_s) = reg.ar {
                let is_pin_r = ar_s.cubes.len() == 1
                    && ar_s.cubes[0].literal_count() == 1
                    && ir
                        .pin_constraints
                        .get(&ir.signals[ar_s.cubes[0].used_vars_mask().first_var().unwrap_or(0)].name)
                        .and_then(|&p| db.pin_to_pad(package, p))
                        == Some("R");
                if !is_pin_r {
                    local_cap = local_cap.saturating_sub(1);
                }
            }
            let (min_d, needed_b) = crate::pack::simulate_foldback_donors(
                &cone.sum_cubes,
                local_cap,
                pt1_donor_supply.min(6),
            );
            if min_d > max_donors || needed_b + 1 + min_d > 15 {
                // Factor D/T data cone into a movable buried CombNode (`data = helper_node`, 1 cube!)
                let helper_name = format!("$cas_d_{oidx}_{}", ir.signals.len());
                let sig_id = ir.intern_unique_signal(
                    &helper_name,
                    SignalKind::CombNode,
                    ir.signals.len() as u64,
                )?;
                let had_folded_ce = folded_ce_data.is_some();
                let node_expr = folded_ce_data.unwrap_or_else(|| ir.registers[reg_idx].data.clone());
                ir.nodes.push(IrNode {
                    signal: sig_id,
                    expr: node_expr,
                });
                ir.registers[reg_idx].data = Sop::var(sig_id, true);
                if had_folded_ce {
                    ir.registers[reg_idx].ce = None;
                }
                ir.registers[reg_idx].fast_input_pad = None;
            }
        } else {
            // Look through single-literal `IrNode` wrapper if `out.data` was split for output feedback sharing
            let mut target_node_idx: Option<usize> = None;
            if ir.outputs[oidx].data.cubes.len() == 1
                && ir.outputs[oidx].data.cubes[0].literal_count() == 1
                && ir.outputs[oidx].data.cubes[0].neg.is_empty()
            {
                let ref_sig = ir.outputs[oidx].data.cubes[0].pos.first_var().unwrap();
                target_node_idx = ir.nodes.iter().position(|n| n.signal == ref_sig);
            }

            let target_sop = if let Some(nidx) = target_node_idx {
                ir.nodes[nidx].expr.clone()
            } else {
                ir.outputs[oidx].data.clone()
            };

            let cone = synthesize_comb_cone(&target_sop);
            let mut local_cap = 5usize;
            if cone.xor_pt2_cube.is_some() {
                local_cap = local_cap.saturating_sub(1);
            }
            if ir.outputs[oidx].oe.is_some() {
                local_cap = local_cap.saturating_sub(1);
            }
            let max_cubes = local_cap + max_donors * 5;
            // Account for self-PT1 and neighbor-PT1 Foldback NAND prefix compression before spilling
            let (min_d, needed_b) = crate::pack::simulate_foldback_donors(
                &cone.sum_cubes,
                local_cap,
                pt1_donor_supply.min(6),
            );
            let fits_with_foldback = min_d <= max_donors && needed_b + 1 + min_d <= 15;

            if cone.sum_cubes.len() > max_cubes && !fits_with_foldback {
                // Keep as many cubes as possible on `mc_idx` (+ its free upstream cascade donors),
                // and spill only the excess into optimal 1..4-MC (5..20-PT) buried CombNodes!
                let mut cur_cubes = cone.sum_cubes.clone();
                let mut c_idx = 0usize;
                while cur_cubes.len() > max_cubes {
                    let excess = cur_cubes.len() - max_cubes;
                    let target_sz = if excess <= 4 {
                        excess + 1
                    } else if excess <= 9 {
                        (excess + 1).min(10)
                    } else if excess <= 14 {
                        (excess + 1).min(15)
                    } else {
                        20
                    };
                    let chunk_sz = target_sz.min(cur_cubes.len() - 1);
                    let spill_chunk: Vec<Cube> = cur_cubes.drain(..chunk_sz).collect();
                    let helper_sig = if let Some(existing) = ir
                        .nodes
                        .iter()
                        .find(|n| n.expr.cubes == spill_chunk)
                        .map(|n| n.signal)
                    {
                        existing
                    } else {
                        let helper_name = format!("$cas_o_{oidx}_{c_idx}_{}", ir.signals.len());
                        c_idx += 1;
                        let sig_id = ir.intern_unique_signal(
                            &helper_name,
                            SignalKind::CombNode,
                            ir.signals.len() as u64,
                        )?;
                        ir.nodes.push(IrNode {
                            signal: sig_id,
                            expr: Sop { cubes: spill_chunk },
                        });
                        sig_id
                    };
                    cur_cubes.push(Cube::tautology().with_lit(helper_sig, true));
                }
                let rebuilt = if cone.xor_invert_on || cone.xor_pt2_cube.is_some() {
                    // Active-high sum OR hardware PT2-XOR (`sum_cubes = target ^ xc` is positive polarity)
                    Sop { cubes: cur_cubes }
                } else {
                    // For small active-low remainders, try exact complementation when it stays compact
                    // (so `synthesize_comb_cone` recovers `xor_invert = "off"` directly on the output MC
                    // without spending an extra `$cas_inv` macrocell); otherwise wrap in a helper node
                    // to avoid De Morgan blowup.
                    let work_sop = Sop { cubes: cur_cubes };
                    let compact_comp = if work_sop.cubes.len() <= 10 {
                        crate::opt::try_complement_sop(&work_sop)
                            .ok()
                            .map(|s| crate::opt::minimize_sop(&s))
                            .filter(|s| s.cubes.len() <= 48)
                    } else {
                        None
                    };
                    if let Some(comp) = compact_comp {
                        comp
                    } else {
                        let helper_name = format!("$cas_inv_{oidx}_{}", ir.signals.len());
                        let h_sig = ir.intern_unique_signal(
                            &helper_name,
                            SignalKind::CombNode,
                            ir.signals.len() as u64,
                        )?;
                        ir.nodes.push(IrNode {
                            signal: h_sig,
                            expr: work_sop,
                        });
                        Sop::var(h_sig, false)
                    }
                };
                let final_sop = if let Some(xc) = cone.xor_pt2_cube {
                    crate::opt::try_xor_sop(&rebuilt, &Sop { cubes: vec![xc] })?
                } else {
                    rebuilt
                };
                if let Some(nidx) = target_node_idx {
                    ir.nodes[nidx].expr = final_sop;
                } else {
                    ir.outputs[oidx].data = final_sop;
                }
            }
        }
    }

    Ok(())
}

/// Fit an optimized `CpldIr` onto `db` in `package`, returning the encoded fuse image and report metadata.
pub fn fit_design(
    db: &ChipDb,
    package_query: &str,
    ir: &mut CpldIr,
    options: &FitterOptions,
) -> Result<FitResult, String> {
    let package = db
        .resolve_package_name(package_query)
        .ok_or_else(|| {
            format!(
                "unknown package '{package_query}' for {:?} (available: {:?})",
                db.family,
                db.packages.keys().collect::<Vec<_>>()
            )
        })?
        .to_string();

    if options.open_drain_default {
        for out in &mut ir.outputs {
            out.open_drain = true;
        }
    }
    for out in &mut ir.outputs {
        out.fast_slew = ir
            .fast_slew_overrides
            .get(&out.name)
            .copied()
            .unwrap_or(out.fast_slew && options.fast_slew_default);
    }

    // Snapshot pre-legalization IR so round-trip verification catches any bug in `legalize_locked_cascades`.
    let orig_ir = ir.clone();

    legalize_locked_cascades(db, &package, ir, options)?;

    let n_mcs = db.macrocells.len();
    let pkg_map = &db.packages[&package];

    // Identify bonded pads in this package
    let bonded_pads: BTreeSet<String> = pkg_map.keys().cloned().collect();
    let dedicated_pads: Vec<String> = ["C1", "C2", "E1", "R"]
        .iter()
        .filter(|p| bonded_pads.contains(**p))
        .map(|p| (*p).to_string())
        .collect();
    let clk3_pad = db.specials.get("CLK3").cloned();

    // 1. Pre-resolve pad constraints for outputs & inputs before packing so `pack_design`
    //    knows the EXACT `(sig_id, inverted)` pairs that will land on `GCLK1..3` and `GCLR`!
    let mut pad_used_for_io: BTreeSet<String> = BTreeSet::new();
    if options.jtag_enabled {
        for k in ["TDI", "TMS", "TCK", "TDO"] {
            if let Some(jpad) = db.specials.get(k) {
                pad_used_for_io.insert(jpad.clone());
            }
        }
    }

    let mut out_locked_mc_pre: Vec<Option<usize>> = vec![None; ir.outputs.len()];
    let mut out_undriven_pad_pre: Vec<Option<String>> = vec![None; ir.outputs.len()];
    let mut input_pads: BTreeMap<String, String> = BTreeMap::new();
    let mut claimed_mc_pre: BTreeMap<usize, String> = BTreeMap::new();

    for (oidx, out) in ir.outputs.iter().enumerate() {
        let out_name = &out.name;
        let is_undriven_inout = out.oe.as_ref().map(|s| s.is_zero()).unwrap_or(false);
        if options.preassign != PreassignMode::Ignore {
            if let Some(&pin) = ir.pin_constraints.get(out_name) {
                let pad = db.pin_to_pad(&package, pin).ok_or_else(|| {
                    format!("pin {pin} (for output '{out_name}') does not exist on {package}")
                })?;
                if options.jtag_enabled && db.is_jtag_pad(pad) {
                    if options.preassign == PreassignMode::Keep {
                        return Err(format!(
                            "output '{out_name}' is constrained to JTAG pin {pin} ({pad}) while JTAG is enabled; pass `--jtag off` or `-strategy JTAG=off`"
                        ));
                    }
                } else if let Some(mc_idx) = db.pad_to_macrocell(pad) {
                    if pad_used_for_io.contains(pad) {
                        return Err(format!("multiple signals constrained to pin {pin} ({pad})"));
                    }
                    pad_used_for_io.insert(pad.to_string());
                    if is_undriven_inout {
                        out_undriven_pad_pre[oidx] = Some(pad.to_string());
                    } else {
                        out_locked_mc_pre[oidx] = Some(mc_idx);
                        claimed_mc_pre.insert(mc_idx, out_name.clone());
                    }
                } else if options.preassign == PreassignMode::Keep {
                    return Err(format!(
                        "output '{out_name}' cannot be placed on dedicated input-only pin {pin} ({pad})"
                    ));
                }
            } else if let Some(&mc_num) = ir.mc_constraints.get(out_name).or_else(|| {
                out.direct_reg
                    .and_then(|r| ir.mc_constraints.get(&ir.signals[ir.registers[r].signal].name))
            }) {
                if mc_num == 0 || mc_num > n_mcs {
                    if options.preassign == PreassignMode::Keep {
                        return Err(format!(
                            "output '{out_name}' is constrained to invalid macrocell MC{mc_num} (device has 1..={n_mcs})"
                        ));
                    }
                } else {
                    let mc_idx = mc_num - 1;
                    let pad = &db.macrocells[mc_idx].pad;
                    if !bonded_pads.contains(pad) {
                        if options.preassign == PreassignMode::Keep {
                            return Err(format!(
                                "output '{out_name}' is constrained to unbonded macrocell MC{mc_num} ({pad}) on {package}"
                            ));
                        }
                    } else if options.jtag_enabled && db.is_jtag_pad(pad) {
                        if options.preassign == PreassignMode::Keep {
                            return Err(format!(
                                "output '{out_name}' is constrained to JTAG macrocell MC{mc_num} ({pad}) while JTAG is enabled; pass `--jtag off`"
                            ));
                        }
                    } else if pad_used_for_io.contains(pad) || claimed_mc_pre.contains_key(&mc_idx) {
                        if options.preassign == PreassignMode::Keep {
                            return Err(format!(
                                "output '{out_name}' macrocell constraint MC{mc_num} ({pad}) conflicts with another constrained signal"
                            ));
                        }
                    } else {
                        pad_used_for_io.insert(pad.clone());
                        if is_undriven_inout {
                            out_undriven_pad_pre[oidx] = Some(pad.clone());
                        } else {
                            out_locked_mc_pre[oidx] = Some(mc_idx);
                            claimed_mc_pre.insert(mc_idx, out_name.clone());
                        }
                    }
                }
            }
        }
    }

    // Lock constrained inputs
    for (in_name, _) in &ir.inputs {
        if options.preassign != PreassignMode::Ignore {
            if let Some(&pin) = ir.pin_constraints.get(in_name) {
                let pad = db.pin_to_pad(&package, pin).ok_or_else(|| {
                    format!("pin {pin} (for input '{in_name}') does not exist on {package}")
                })?;
                if options.jtag_enabled && db.is_jtag_pad(pad) {
                    if options.preassign == PreassignMode::Keep {
                        return Err(format!(
                            "input '{in_name}' is constrained to JTAG pin {pin} ({pad}) while JTAG is enabled; pass `--jtag off` or `-strategy JTAG=off`"
                        ));
                    }
                } else {
                    if pad_used_for_io.contains(pad) {
                        return Err(format!("pin {pin} ({pad}) is assigned to multiple signals"));
                    }
                    pad_used_for_io.insert(pad.to_string());
                    input_pads.insert(in_name.clone(), pad.to_string());
                }
            }
        }
    }

    // 2. Assign unconstrained high-fanout clock / reset / OE primary inputs (never bidir `$pad` signals!)
    //    to dedicated pads (C1, C2, CLK3, R, E1).
    let primary_input_sigs: VarMask = ir.inputs.iter().fold(VarMask::ZERO, |mut m, &(_, s)| {
        m.set(s, true);
        m
    });
    let single_input_lit = |sop: &Sop| -> Option<(usize, bool)> {
        if sop.cubes.len() != 1 || sop.cubes[0].literal_count() != 1 {
            return None;
        }
        let c = sop.cubes[0];
        let sig_id = c.used_vars_mask().first_var()?;
        if !primary_input_sigs.contains(sig_id) {
            return None;
        }
        let pol = !(c.pos & VarMask::bit(sig_id)).is_empty();
        Some((sig_id, !pol)) // `(sig_id, inverted)`
    };

    let mut clock_pair_usage: BTreeMap<(usize, bool), (usize, usize)> = BTreeMap::new();
    let mut clock_sig_usage: BTreeMap<usize, usize> = BTreeMap::new();
    let mut clear_pair_usage: BTreeMap<(usize, bool), usize> = BTreeMap::new();
    let mut clear_sig_usage: BTreeMap<usize, usize> = BTreeMap::new();
    let mut oe_sig_usage: BTreeMap<usize, usize> = BTreeMap::new();
    for reg in &ir.registers {
        if let Some((sig_id, inv)) = single_input_lit(&reg.clk) {
            let entry = clock_pair_usage.entry((sig_id, inv)).or_insert((0, 0));
            if reg.ce.is_some() {
                entry.0 += 1;
            }
            entry.1 += 1;
            *clock_sig_usage.entry(sig_id).or_insert(0) += 1;
        }
        if let Some(ref ar) = reg.ar {
            if let Some((sig_id, inv)) = single_input_lit(ar) {
                *clear_pair_usage.entry((sig_id, inv)).or_insert(0) += 1;
                *clear_sig_usage.entry(sig_id).or_insert(0) += 1;
            }
        }
    }
    for out in &ir.outputs {
        if let Some(ref oe) = out.oe {
            if let Some((sig_id, _)) = single_input_lit(oe) {
                *oe_sig_usage.entry(sig_id).or_insert(0) += 1;
            }
        }
    }

    // Prefer R for top clear input
    let mut clr_candidates: Vec<(usize, usize)> = clear_sig_usage.into_iter().collect();
    clr_candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (sig_id, _) in clr_candidates {
        let in_name = &ir.signals[sig_id].name;
        if !input_pads.contains_key(in_name)
            && bonded_pads.contains("R")
            && !pad_used_for_io.contains("R")
        {
            pad_used_for_io.insert("R".to_string());
            input_pads.insert(in_name.clone(), "R".to_string());
            break;
        }
    }

    // Prefer C1, C2, CLK3 for top clock inputs
    let mut gclk_pads: Vec<String> = Vec::new();
    for p in ["C1", "C2"] {
        if bonded_pads.contains(p) {
            gclk_pads.push(p.to_string());
        }
    }
    if let Some(ref c3) = clk3_pad {
        if bonded_pads.contains(c3) {
            gclk_pads.push(c3.clone());
        }
    }
    let mut clk_sig_list: Vec<(usize, usize)> = clock_sig_usage.into_iter().collect();
    clk_sig_list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (sig_id, _) in clk_sig_list {
        let in_name = &ir.signals[sig_id].name;
        if input_pads.contains_key(in_name) {
            continue;
        }
        for gp in &gclk_pads {
            if !pad_used_for_io.contains(gp) {
                pad_used_for_io.insert(gp.clone());
                input_pads.insert(in_name.clone(), gp.clone());
                break;
            }
        }
    }

    // Prefer E1 for top OE input
    let mut oe_candidates: Vec<(usize, usize)> = oe_sig_usage.into_iter().collect();
    oe_candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (sig_id, _) in oe_candidates {
        let in_name = &ir.signals[sig_id].name;
        if !input_pads.contains_key(in_name)
            && bonded_pads.contains("E1")
            && !pad_used_for_io.contains("E1")
        {
            pad_used_for_io.insert("E1".to_string());
            input_pads.insert(in_name.clone(), "E1".to_string());
            break;
        }
    }

    // Pre-compute EXACT GCLR (1 slot, polarity-specific) and GCLK1..3 (3 slots, polarity-specific)
    let mut clr_pairs: Vec<((usize, bool), usize)> = clear_pair_usage.into_iter().collect();
    clr_pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let guaranteed_gclr: Option<(usize, bool)> = clr_pairs.into_iter().find_map(|((sig_id, inv), _)| {
        let in_name = &ir.signals[sig_id].name;
        if input_pads.get(in_name).map(|s| s.as_str()) == Some("R") {
            Some((sig_id, inv))
        } else {
            None
        }
    });

    let mut clk_pairs: Vec<((usize, bool), (usize, usize))> =
        clock_pair_usage.into_iter().collect();
    clk_pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut pre_gclk_slots: [Option<(usize, bool)>; 3] = [None, None, None];
    let mut guaranteed_gclks: BTreeSet<(usize, bool)> = BTreeSet::new();
    for ((sig_id, inv), _) in &clk_pairs {
        let in_name = &ir.signals[*sig_id].name;
        let Some(pad) = input_pads.get(in_name) else {
            continue;
        };
        let net_name = SignalSource::Pad(pad.clone()).to_db_net_name();
        for slot in 0..3 {
            if pre_gclk_slots[slot].is_none() {
                if let Some(ref mux) = db.gclk[slot].mux {
                    if mux.values.contains_key(&net_name) {
                        pre_gclk_slots[slot] = Some((*sig_id, *inv));
                        guaranteed_gclks.insert((*sig_id, *inv));
                        break;
                    }
                }
            }
        }
    }
    let clk_pair_priority: BTreeMap<(usize, bool), (usize, usize)> =
        clk_pairs.into_iter().collect();

    let mut units = pack_design(
        ir,
        n_mcs,
        &guaranteed_gclks,
        guaranteed_gclr,
        options.power_up_reset,
        options.preassign != PreassignMode::Ignore,
    )?;

    let mut unit_locked_mc: Vec<Option<usize>> = vec![None; units.len()];
    let mut undriven_bidir_pad: BTreeMap<usize, String> = BTreeMap::new();
    for u in &units {
        if let Some(oidx) = u.output_idx {
            if let Some(ref p) = out_undriven_pad_pre[oidx] {
                undriven_bidir_pad.insert(u.id, p.clone());
            }
            if !u.is_placed_on_mc() {
                continue;
            }
            if let Some(mc_idx) = out_locked_mc_pre[oidx] {
                unit_locked_mc[u.id] = Some(mc_idx);
                continue;
            }
        }
        let split_from_constrained_output = u.output_idx.is_none()
            && u.primary_reg_idx.is_some_and(|r| {
                ir.outputs.iter().enumerate().any(|(oidx, o)| {
                    o.direct_reg == Some(r)
                        && (out_locked_mc_pre[oidx].is_some()
                            || out_undriven_pad_pre[oidx].is_some())
                })
            });
        if options.preassign != PreassignMode::Ignore
            && unit_locked_mc[u.id].is_none()
            && !split_from_constrained_output
        {
            if let Some(&mc_num) = ir.mc_constraints.get(&u.label) {
                if mc_num == 0 || mc_num > n_mcs {
                    if options.preassign == PreassignMode::Keep {
                        return Err(format!(
                            "unit '{}' is constrained to invalid macrocell MC{mc_num} (device has 1..={n_mcs})",
                            u.label
                        ));
                    }
                } else {
                    let mc_idx = mc_num - 1;
                    if let Some(prev_name) = claimed_mc_pre.get(&mc_idx) {
                        if options.preassign == PreassignMode::Keep {
                            return Err(format!(
                                "macrocell MC{mc_num} is assigned to both '{prev_name}' and '{}'",
                                u.label
                            ));
                        }
                    } else {
                        unit_locked_mc[u.id] = Some(mc_idx);
                        claimed_mc_pre.insert(mc_idx, u.label.clone());
                    }
                }
            }
        }
    }

    // Compute max contiguous upstream cascade slots per locked unit in its 8-MC half-block
    let locked_mc_set: BTreeSet<usize> = unit_locked_mc.iter().filter_map(|&m| m).collect();
    let locked_max_donors: Vec<usize> = unit_locked_mc
        .iter()
        .map(|&opt_mc| {
            let Some(mc_idx) = opt_mc else {
                return 7;
            };
            let half_start = (mc_idx / 8) * 8;
            let mut max_d = 0usize;
            let mut cursor = mc_idx;
            while cursor > half_start {
                let prev = cursor - 1;
                if locked_mc_set.contains(&prev) {
                    break;
                }
                max_d += 1;
                cursor = prev;
            }
            max_d
        })
        .collect();

    // Helper mapping every `CpldIr` signal ID to its current `SignalSource`
    let build_sig_sources = |units_ref: &[PackedUnit],
                             u_mc: &[Option<usize>],
                             in_pads: &BTreeMap<String, String>,
                             undriven_map: &BTreeMap<usize, String>|
     -> Vec<Option<SignalSource>> {
        let mut map = vec![None; ir.signals.len()];
        for (in_name, sig_id) in &ir.inputs {
            if let Some(p) = in_pads.get(in_name) {
                map[*sig_id] = Some(SignalSource::Pad(p.clone()));
            }
        }
        for u in units_ref {
            if let Some(oidx) = u.output_idx {
                if let Some(fb_sig) = ir.outputs[oidx].bidir_feedback_sig {
                    let pad = if let Some(mc_idx) = u_mc[u.id] {
                        db.macrocells[mc_idx].pad.clone()
                    } else {
                        undriven_map[&u.id].clone()
                    };
                    map[fb_sig] = Some(SignalSource::Pad(pad));
                }
            }
            if let Some(fb_sig) = u.fb_signal {
                if let Some(mc_idx) = u_mc[u.id] {
                    map[fb_sig] = Some(SignalSource::MacrocellFb(mc_idx));
                }
            }
        }
        map
    };

    // 3 & 4. Adaptive Scarcity Placement + SA (retries with max PT1 foldback scavenging if needed)
    let base_pad_used_for_io = pad_used_for_io.clone();
    let base_undriven_bidir_pad = undriven_bidir_pad.clone();
    let base_input_pads = input_pads.clone();

    let mut final_unit_mc: Vec<Option<usize>> = vec![None; units.len()];
    let mut final_input_pads: BTreeMap<String, String> = BTreeMap::new();
    let mut final_undriven_bidir_pad: BTreeMap<usize, String> = BTreeMap::new();
    let mut placed_ok = false;

    for force_max_scarcity in [false, true] {
        pad_used_for_io = base_pad_used_for_io.clone();
        undriven_bidir_pad = base_undriven_bidir_pad.clone();
        input_pads = base_input_pads.clone();
        crate::pack::plan_neighbor_foldbacks(
            &mut units,
            &unit_locked_mc,
            &locked_max_donors,
            n_mcs,
            force_max_scarcity,
            options.optimize_speed,
        );

        let mut mc_owner: Vec<Option<usize>> = vec![None; n_mcs]; // Some(unit_id) or Some(usize::MAX) for cascade donor
        let mut unit_mc: Vec<Option<usize>> = vec![None; units.len()];
        let mut block_free_mcs = vec![16usize; db.blocks.len()];
        let mut block_flb_demand = vec![0usize; db.blocks.len()];
        let mut block_flb_supply = vec![0usize; db.blocks.len()];
        let mut init_err: Option<String> = None;

        // Place locked units + their cascade donors first
        for u in &units {
            if let Some(oidx) = u.output_idx {
                if matches!(u.oe, OeSource::Disabled) && u.primary_reg_idx.is_none() {
                    if !undriven_bidir_pad.contains_key(&u.id) {
                        // Unconstrained undriven inout: pick any free bonded macrocell pad
                        let Some(free_pad) = db
                            .macrocells
                            .iter()
                            .map(|m| m.pad.clone())
                            .find(|p| bonded_pads.contains(p) && !pad_used_for_io.contains(p))
                        else {
                            init_err = Some(format!(
                                "not enough free I/O pins in {package} for '{}'",
                                ir.outputs[oidx].name
                            ));
                            break;
                        };
                        pad_used_for_io.insert(free_pad.clone());
                        undriven_bidir_pad.insert(u.id, free_pad);
                    }
                    continue;
                }
            }
            if let Some(mc_idx) = unit_locked_mc[u.id] {
                let donors = u.required_cascade_donors();
                if mc_idx % 8 < donors {
                    init_err = Some(format!(
                        "unit '{}' locked to MC{} requires {} upstream cascade macrocells, exceeding 8-MC half-block boundary",
                        u.label,
                        mc_idx + 1,
                        donors
                    ));
                    break;
                }
                for d in 0..=donors {
                    let slot = mc_idx - d;
                    if mc_owner[slot].is_some() {
                        init_err = Some(format!(
                            "macrocell conflict at MC{} while placing locked unit '{}' and its cascade chain",
                            slot + 1,
                            u.label
                        ));
                        break;
                    }
                    mc_owner[slot] = Some(if d == 0 { u.id } else { usize::MAX });
                }
                if init_err.is_some() {
                    break;
                }
                unit_mc[u.id] = Some(mc_idx);
                let b_idx = db.macrocells[mc_idx].block_idx;
                block_free_mcs[b_idx] = block_free_mcs[b_idx].saturating_sub(donors + 1);
                block_flb_demand[b_idx] += u.borrowed_flbs;
                if u.can_donate_pt1() {
                    block_flb_supply[b_idx] += 1;
                }
            }
        }
        if let Some(e) = init_err {
            if !force_max_scarcity {
                continue;
            }
            return Err(e);
        }

        // Place unlocked units (widest cascade chains first, outputs onto free bonded non-JTAG pads first)
        let mut unlocked_ids: Vec<usize> = units
            .iter()
            .filter(|u| {
                unit_mc[u.id].is_none()
                    && !(u.output_idx.is_some()
                        && matches!(u.oe, OeSource::Disabled)
                        && u.primary_reg_idx.is_none())
            })
            .map(|u| u.id)
            .collect();
        unlocked_ids.sort_by_key(|&uid| {
            let u = &units[uid];
            (
                std::cmp::Reverse(u.output_idx.is_some()),
                std::cmp::Reverse(u.required_cascade_donors()),
                std::cmp::Reverse(u.borrowed_flbs),
                std::cmp::Reverse(u.cone.total_pterms()),
            )
        });

        let can_place_unit_at = |u: &PackedUnit,
                                 mc_idx: usize,
                                 mc_own: &[Option<usize>],
                                 io_pads: &BTreeSet<String>,
                                 ignore_uid: Option<usize>|
         -> bool {
            let donors = u.required_cascade_donors();
            if mc_idx % 8 < donors {
                return false;
            }
            if u.output_idx.is_some() {
                let pad = &db.macrocells[mc_idx].pad;
                if !bonded_pads.contains(pad) || io_pads.contains(pad) {
                    return false;
                }
            }
            for d in 0..=donors {
                let slot = mc_idx - d;
                if let Some(occ) = mc_own[slot] {
                    if Some(occ) != ignore_uid {
                        return false;
                    }
                }
            }
            true
        };

        let mut place_err: Option<String> = None;
        for uid in unlocked_ids {
            let u = &units[uid];
            let donors = u.required_cascade_donors();
            let width = donors + 1;
            let u_mask = u.uim_signal_mask();

            // Precompute current per-block signal mask for affinity clustering
            let mut block_sig_masks = vec![VarMask::ZERO; db.blocks.len()];
            for other in &units {
                if let Some(m_idx) = unit_mc[other.id] {
                    let b_idx = db.macrocells[m_idx].block_idx;
                    block_sig_masks[b_idx] |= other.uim_signal_mask();
                    if let Some(fb) = other.fb_signal {
                        block_sig_masks[b_idx].set(fb, true);
                    }
                }
            }

            // Compute contiguous free run length and boundary distance inside each 8-MC half-block
            let half_block_fit = |mc_idx: usize| -> (usize, usize) {
                let h_start = (mc_idx / 8) * 8;
                let h_end = h_start + 8;
                let mut lo = mc_idx - donors;
                while lo > h_start && mc_owner[lo - 1].is_none() {
                    lo -= 1;
                }
                let mut hi = mc_idx;
                while hi + 1 < h_end && mc_owner[hi + 1].is_none() {
                    hi += 1;
                }
                let run_len = hi - lo + 1;
                // Distance from either end of the free run (`0` = flush against wall, avoids splitting free spans!)
                let gap_left = (mc_idx - donors) - lo;
                let gap_right = hi - mc_idx;
                (run_len, gap_left.min(gap_right))
            };

            let mut candidate_mcs: Vec<usize> = (0..n_mcs)
                .filter(|&mc_idx| can_place_unit_at(u, mc_idx, &mc_owner, &pad_used_for_io, None))
                .collect();
            candidate_mcs.sort_by_key(|&mc_idx| {
                let pad = &db.macrocells[mc_idx].pad;
                // For buried units: prefer unbonded MCs (0), then JTAG-reserved MCs (1, already unavailable for user I/O),
                // then regular bonded MCs (2) so user pins remain free for unconstrained inputs!
                let pad_tier = if u.output_idx.is_none() {
                    if !bonded_pads.contains(pad) {
                        0usize
                    } else if options.jtag_enabled && db.is_jtag_pad(pad) {
                        1usize
                    } else {
                        2usize
                    }
                } else {
                    0usize
                };
                let (run_len, wall_gap) = half_block_fit(mc_idx);
                let b_idx = db.macrocells[mc_idx].block_idx;
                let rem_free = block_free_mcs[b_idx].saturating_sub(width);
                let new_dem = block_flb_demand[b_idx] + u.borrowed_flbs;
                let new_sup = block_flb_supply[b_idx] + usize::from(u.can_donate_pt1());
                let flb_crowded = rem_free < new_dem.saturating_sub(new_sup);
                let fills_flb_need =
                    u.can_donate_pt1() && block_flb_demand[b_idx] > block_flb_supply[b_idx];
                let shared = (block_sig_masks[b_idx] & u_mask).count_ones() as usize;
                (
                    flb_crowded,
                    !fills_flb_need,
                    wall_gap > 0, // strongly avoid splitting contiguous free spans in the middle!
                    pad_tier,
                    run_len.saturating_sub(width), // best-fit contiguous half-block bin packing
                    std::cmp::Reverse(shared),     // signal locality with block
                    mc_idx,
                )
            });

            let Some(mc_idx) = candidate_mcs.into_iter().next() else {
                place_err = Some(format!(
                    "design does not fit in {:?} ({package}): could not place '{}' (needs {} + 1 macrocells)",
                    db.family,
                    u.label,
                    u.required_cascade_donors()
                ));
                break;
            };
            if u.output_idx.is_some() {
                pad_used_for_io.insert(db.macrocells[mc_idx].pad.clone());
            }
            for d in 0..=donors {
                mc_owner[mc_idx - d] = Some(uid);
            }
            unit_mc[uid] = Some(mc_idx);
            let b_idx = db.macrocells[mc_idx].block_idx;
            block_free_mcs[b_idx] = block_free_mcs[b_idx].saturating_sub(width);
            block_flb_demand[b_idx] += u.borrowed_flbs;
            if u.can_donate_pt1() {
                block_flb_supply[b_idx] += 1;
            }
        }
        if let Some(e) = place_err {
            if !force_max_scarcity {
                continue;
            }
            return Err(e);
        }

    // Identify global-candidate unconstrained input signal roles (clock -> C1/C2/CLK3, clear -> R, OE -> E1)
    let mut clk_input_sigs = BTreeSet::new();
    let mut clr_input_sigs = BTreeSet::new();
    let mut oe_input_sigs = BTreeSet::new();
    for u in &units {
        if let Some(ClockSource::CandidateGlobal { sig_id, .. }) = u.clk {
            clk_input_sigs.insert(sig_id);
        }
        if let ClearSource::CandidateGlobal { sig_id, .. } = u.ar {
            clr_input_sigs.insert(sig_id);
        }
        if let OeSource::CandidateGlobal { sig_id, .. } = u.oe {
            oe_input_sigs.insert(sig_id);
        }
        if let Some(ref co) = u.copacked_reg {
            if let ClockSource::CandidateGlobal { sig_id, .. } = co.clk {
                clk_input_sigs.insert(sig_id);
            }
            if let ClearSource::CandidateGlobal { sig_id, .. } = co.ar {
                clr_input_sigs.insert(sig_id);
            }
        }
    }

    // Place remaining unconstrained primary inputs onto free bonded pads (matching clocks/clears/OEs to dedicated global pads first!)
    let mut unconstrained_inputs: Vec<(String, usize)> = ir
        .inputs
        .iter()
        .filter(|(in_name, _)| !input_pads.contains_key(in_name))
        .cloned()
        .collect();
    unconstrained_inputs.sort_by_key(|(_, s)| {
        let role_prio = if clk_input_sigs.contains(s) {
            0usize
        } else if clr_input_sigs.contains(s) {
            1usize
        } else if oe_input_sigs.contains(s) {
            2usize
        } else {
            3usize
        };
        (role_prio, *s)
    });

    let mut movable_inputs: Vec<String> = Vec::new();
    for (in_name, sig_id) in unconstrained_inputs {
        movable_inputs.push(in_name.clone());
        let mut candidates: Vec<String> = dedicated_pads
            .iter()
            .filter(|p| !pad_used_for_io.contains(*p))
            .cloned()
            .chain(
                db.macrocells
                    .iter()
                    .map(|m| m.pad.clone())
                    .filter(|p| bonded_pads.contains(p) && !pad_used_for_io.contains(p)),
            )
            .collect();
        candidates.sort_by_key(|p| {
            let global_bonus = if clk_input_sigs.contains(&sig_id)
                && (p == "C1" || p == "C2" || clk3_pad.as_deref() == Some(p.as_str()))
            {
                0usize
            } else if clr_input_sigs.contains(&sig_id) && p == "R" {
                0usize
            } else if oe_input_sigs.contains(&sig_id) && p == "E1" {
                0usize
            } else {
                1usize
            };
            let src = SignalSource::Pad(p.clone());
            let reach: u32 = db
                .blocks
                .iter()
                .map(|b| b.source_uim_mask.get(&src).copied().unwrap_or(0).count_ones())
                .sum();
            (global_bonus, std::cmp::Reverse(reach))
        });
        let Some(chosen) = candidates.into_iter().next() else {
            return Err(format!(
                "not enough free pins in {package} to place input '{in_name}'"
            ));
        };
        pad_used_for_io.insert(chosen.clone());
        input_pads.insert(in_name, chosen);
    }

    // Evaluate placement QoR: `(unrouted_uim_signals, active_blocks * 16 + total_uim_switches * 2 + cross_block_fb)`
    let evaluate_placement = |u_mc: &[Option<usize>],
                              in_pads: &BTreeMap<String, String>|
     -> (usize, usize, Vec<Result<BTreeMap<usize, SignalSource>, Vec<SignalSource>>>) {
        let sig_srcs = build_sig_sources(&units, u_mc, in_pads, &undriven_bidir_pad);
        let mut block_req: Vec<BTreeSet<SignalSource>> = vec![BTreeSet::new(); db.blocks.len()];
        let mut block_active = vec![false; db.blocks.len()];
        let mut blk_flb_dem = vec![0usize; db.blocks.len()];
        let mut blk_flb_sup = vec![0usize; db.blocks.len()];
        let mut cross_block_fb = 0usize;
        for u in &units {
            let Some(mc_idx) = u_mc[u.id] else {
                continue;
            };
            let b_idx = db.macrocells[mc_idx].block_idx;
            block_active[b_idx] = true;
            blk_flb_dem[b_idx] += u.borrowed_flbs;
            if u.can_donate_pt1() {
                blk_flb_sup[b_idx] += 1;
            }
            let uses_fast_pad = u
                .fast_input_pad
                .as_ref()
                .map(|in_name| in_pads.get(in_name) == Some(&db.macrocells[mc_idx].pad))
                .unwrap_or(false)
                && u.primary_reg_idx.is_some()
                && u.copacked_reg.is_none();
            let mut m = u.uim_signal_mask_with_fast_pad(uses_fast_pad);
            while let Some(s) = m.pop_first() {
                if let Some(ref src) = sig_srcs[s] {
                    if let SignalSource::MacrocellFb(prod_mc) = src {
                        if db.macrocells[*prod_mc].block_idx != b_idx {
                            cross_block_fb += 1;
                        }
                    }
                    block_req[b_idx].insert(src.clone());
                }
            }
        }
        let active_blocks = block_active.into_iter().filter(|&a| a).count();
        let mut unrouted = 0usize;
        for b_idx in 0..db.blocks.len() {
            if blk_flb_dem[b_idx] > blk_flb_sup[b_idx] {
                unrouted += (blk_flb_dem[b_idx] - blk_flb_sup[b_idx]) * 4;
            }
        }
        let mut uim_used = 0usize;
        let mut results = Vec::with_capacity(db.blocks.len());
        for (b_idx, req_set) in block_req.into_iter().enumerate() {
            let req_vec: Vec<SignalSource> = req_set.into_iter().collect();
            match route_block_uim(&db.blocks[b_idx], &req_vec) {
                Ok(routed) => {
                    uim_used += routed.len();
                    results.push(Ok(routed));
                }
                Err(witness) => {
                    unrouted += witness.len().max(1);
                    results.push(Err(witness));
                }
            }
        }
        (unrouted, active_blocks * 16 + uim_used * 2 + cross_block_fb, results)
    };

    // 4. Joint Placement + Sparse-UIM Simulated Annealing Optimizer
    // Minimizes UIM routing conflicts to 0 AND minimizes total UIM switches, active blocks, and cross-block feedback!
    let movable_units: Vec<usize> = units
        .iter()
        .filter(|u| unit_mc[u.id].is_some() && unit_locked_mc[u.id].is_none())
        .map(|u| u.id)
        .collect();

    let (mut best_unrouted, mut best_uim_used, _) = evaluate_placement(&unit_mc, &input_pads);
    let mut best_unit_mc = unit_mc.clone();
    let mut best_input_pads = input_pads.clone();
    let mut best_pad_used_for_io = pad_used_for_io.clone();

    if (!movable_units.is_empty() || !movable_inputs.is_empty())
        && (best_unrouted > 0 || db.blocks.len() > 1)
    {
        let mut rng = Rng64(0x5150_2408_BEEF_CAFE);
        let mut cur_unrouted = best_unrouted;
        let mut cur_uim = best_uim_used;
        let mut temp = 48.0f64;
        let max_iters = 24_000;
        let all_bonded: Vec<String> = bonded_pads.iter().cloned().collect();

        for step in 0..max_iters {
            if step % 250 == 0 {
                temp = (temp * 0.90).max(0.15);
            }
            // Multi-reheat schedule to escape local minima across block partitions
            if step == 8_000 || step == 16_000 {
                temp = 18.0;
            }

            let do_unit_move = !movable_units.is_empty()
                && (movable_inputs.is_empty() || rng.next_usize(4) != 0);

            if do_unit_move {
                let uid = movable_units[rng.next_usize(movable_units.len())];
                let u = &units[uid];
                let old_mc = unit_mc[uid].unwrap();
                let donors = u.required_cascade_donors();
                let target_mc = rng.next_usize(n_mcs);
                if target_mc == old_mc || target_mc % 8 < donors {
                    continue;
                }

                // Case A: target_mc (and its upstream cascade window) is free
                let mut temp_io = pad_used_for_io.clone();
                if u.output_idx.is_some() {
                    temp_io.remove(&db.macrocells[old_mc].pad);
                }

                if can_place_unit_at(u, target_mc, &mc_owner, &temp_io, Some(uid)) {
                    for d in 0..=donors {
                        mc_owner[old_mc - d] = None;
                    }
                    for d in 0..=donors {
                        mc_owner[target_mc - d] = Some(uid);
                    }
                    unit_mc[uid] = Some(target_mc);

                    let (new_unr, new_uim, _) = evaluate_placement(&unit_mc, &input_pads);
                    let old_cost = (cur_unrouted * 2000 + cur_uim) as f64;
                    let new_cost = (new_unr * 2000 + new_uim) as f64;
                    let accept = new_cost <= old_cost
                        || ((old_cost - new_cost) / temp.max(0.2)).exp()
                            > ((rng.next_usize(1000) as f64) / 1000.0);

                    if accept {
                        cur_unrouted = new_unr;
                        cur_uim = new_uim;
                        if u.output_idx.is_some() {
                            pad_used_for_io.remove(&db.macrocells[old_mc].pad);
                            pad_used_for_io.insert(db.macrocells[target_mc].pad.clone());
                        }
                        if (new_unr, new_uim) < (best_unrouted, best_uim_used) {
                            best_unrouted = new_unr;
                            best_uim_used = new_uim;
                            best_unit_mc = unit_mc.clone();
                            best_input_pads = input_pads.clone();
                            best_pad_used_for_io = pad_used_for_io.clone();
                        }
                    } else {
                        for d in 0..=donors {
                            mc_owner[target_mc - d] = None;
                        }
                        for d in 0..=donors {
                            mc_owner[old_mc - d] = Some(uid);
                        }
                        unit_mc[uid] = Some(old_mc);
                    }
                } else if let Some(other_uid) = mc_owner[target_mc] {
                    // Case B: Equal-width swap (works for 0-donor AND multi-MC cascade chains, and compatible pad visibility!)
                    if other_uid != usize::MAX
                        && other_uid != uid
                        && unit_mc[other_uid] == Some(target_mc)
                        && unit_locked_mc[other_uid].is_none()
                        && units[other_uid].required_cascade_donors() == donors
                        && (old_mc + 1 <= target_mc - donors || target_mc + 1 <= old_mc - donors)
                    {
                        let other = &units[other_uid];
                        let old_pad = &db.macrocells[old_mc].pad;
                        let target_pad = &db.macrocells[target_mc].pad;
                        let mut io_without_both = pad_used_for_io.clone();
                        if u.output_idx.is_some() {
                            io_without_both.remove(old_pad);
                        }
                        if other.output_idx.is_some() {
                            io_without_both.remove(target_pad);
                        }
                        let u_ok = u.output_idx.is_none()
                            || (bonded_pads.contains(target_pad) && !io_without_both.contains(target_pad));
                        let other_ok = other.output_idx.is_none()
                            || (bonded_pads.contains(old_pad) && !io_without_both.contains(old_pad));

                        if u_ok && other_ok {
                            for d in 0..=donors {
                                mc_owner[old_mc - d] = Some(other_uid);
                                mc_owner[target_mc - d] = Some(uid);
                            }
                            unit_mc[uid] = Some(target_mc);
                            unit_mc[other_uid] = Some(old_mc);

                            let (new_unr, new_uim, _) = evaluate_placement(&unit_mc, &input_pads);
                            let old_cost = (cur_unrouted * 2000 + cur_uim) as f64;
                            let new_cost = (new_unr * 2000 + new_uim) as f64;
                            let accept = new_cost <= old_cost
                                || ((old_cost - new_cost) / temp.max(0.2)).exp()
                                    > ((rng.next_usize(1000) as f64) / 1000.0);

                            if accept {
                                cur_unrouted = new_unr;
                                cur_uim = new_uim;
                                if u.output_idx.is_some() {
                                    io_without_both.insert(target_pad.clone());
                                }
                                if other.output_idx.is_some() {
                                    io_without_both.insert(old_pad.clone());
                                }
                                pad_used_for_io = io_without_both;
                                if (new_unr, new_uim) < (best_unrouted, best_uim_used) {
                                    best_unrouted = new_unr;
                                    best_uim_used = new_uim;
                                    best_unit_mc = unit_mc.clone();
                                    best_input_pads = input_pads.clone();
                                    best_pad_used_for_io = pad_used_for_io.clone();
                                }
                            } else {
                                for d in 0..=donors {
                                    mc_owner[old_mc - d] = Some(uid);
                                    mc_owner[target_mc - d] = Some(other_uid);
                                }
                                unit_mc[uid] = Some(old_mc);
                                unit_mc[other_uid] = Some(target_mc);
                            }
                        }
                    } else if donors > 0
                        && u.output_idx.is_none()
                        && (old_mc < target_mc - donors || target_mc < old_mc - donors)
                    {
                        // Case C: Asymmetric swap of 1 buried cascade chain `[target_mc - donors ..= target_mc]`
                        // with `<= donors + 1` unlocked single-MC buried units occupying that window!
                        let mut victims: Vec<(usize, usize)> = Vec::new();
                        let mut window_valid = true;
                        for d in 0..=donors {
                            let slot = target_mc - d;
                            if let Some(occ) = mc_owner[slot] {
                                if occ == usize::MAX
                                    || unit_locked_mc[occ].is_some()
                                    || units[occ].required_cascade_donors() != 0
                                    || units[occ].output_idx.is_some()
                                {
                                    window_valid = false;
                                    break;
                                }
                                victims.push((occ, slot));
                            }
                        }
                        if window_valid && !victims.is_empty() {
                            for d in 0..=donors {
                                mc_owner[old_mc - d] = None;
                                mc_owner[target_mc - d] = Some(uid);
                            }
                            unit_mc[uid] = Some(target_mc);
                            for (idx, &(v_uid, _)) in victims.iter().enumerate() {
                                let dst_slot = old_mc - idx;
                                mc_owner[dst_slot] = Some(v_uid);
                                unit_mc[v_uid] = Some(dst_slot);
                            }

                            let (new_unr, new_uim, _) = evaluate_placement(&unit_mc, &input_pads);
                            let old_cost = (cur_unrouted * 2000 + cur_uim) as f64;
                            let new_cost = (new_unr * 2000 + new_uim) as f64;
                            let accept = new_cost <= old_cost
                                || ((old_cost - new_cost) / temp.max(0.2)).exp()
                                    > ((rng.next_usize(1000) as f64) / 1000.0);

                            if accept {
                                cur_unrouted = new_unr;
                                cur_uim = new_uim;
                                if (new_unr, new_uim) < (best_unrouted, best_uim_used) {
                                    best_unrouted = new_unr;
                                    best_uim_used = new_uim;
                                    best_unit_mc = unit_mc.clone();
                                    best_input_pads = input_pads.clone();
                                    best_pad_used_for_io = pad_used_for_io.clone();
                                }
                            } else {
                                for d in 0..=donors {
                                    mc_owner[old_mc - d] = Some(uid);
                                    mc_owner[target_mc - d] = None;
                                }
                                unit_mc[uid] = Some(old_mc);
                                for &(v_uid, orig_slot) in &victims {
                                    mc_owner[orig_slot] = Some(v_uid);
                                    unit_mc[v_uid] = Some(orig_slot);
                                }
                            }
                        }
                    }
                }
            } else {
                // Move an unconstrained input to an unused bonded pad OR swap two unconstrained inputs
                let idx_a = rng.next_usize(movable_inputs.len());
                let in_name = movable_inputs[idx_a].clone();
                let old_pad = input_pads[&in_name].clone();

                if movable_inputs.len() >= 2 && rng.next_usize(3) == 0 {
                    let idx_b = rng.next_usize(movable_inputs.len());
                    if idx_a == idx_b {
                        continue;
                    }
                    let other_in = movable_inputs[idx_b].clone();
                    let other_pad = input_pads[&other_in].clone();
                    input_pads.insert(in_name.clone(), other_pad.clone());
                    input_pads.insert(other_in.clone(), old_pad.clone());

                    let (new_unr, new_uim, _) = evaluate_placement(&unit_mc, &input_pads);
                    let old_cost = (cur_unrouted * 2000 + cur_uim) as f64;
                    let new_cost = (new_unr * 2000 + new_uim) as f64;
                    let accept = new_cost <= old_cost
                        || ((old_cost - new_cost) / temp.max(0.2)).exp()
                            > ((rng.next_usize(1000) as f64) / 1000.0);

                    if accept {
                        cur_unrouted = new_unr;
                        cur_uim = new_uim;
                        if (new_unr, new_uim) < (best_unrouted, best_uim_used) {
                            best_unrouted = new_unr;
                            best_uim_used = new_uim;
                            best_unit_mc = unit_mc.clone();
                            best_input_pads = input_pads.clone();
                            best_pad_used_for_io = pad_used_for_io.clone();
                        }
                    } else {
                        input_pads.insert(in_name, old_pad);
                        input_pads.insert(other_in, other_pad);
                    }
                } else {
                    let cand_pad = all_bonded[rng.next_usize(all_bonded.len())].clone();
                    if cand_pad == old_pad || (options.jtag_enabled && db.is_jtag_pad(&cand_pad)) {
                        continue;
                    }
                    if !pad_used_for_io.contains(&cand_pad) {
                        pad_used_for_io.remove(&old_pad);
                        pad_used_for_io.insert(cand_pad.clone());
                        input_pads.insert(in_name.clone(), cand_pad.clone());

                        let (new_unr, new_uim, _) = evaluate_placement(&unit_mc, &input_pads);
                        let old_cost = (cur_unrouted * 2000 + cur_uim) as f64;
                        let new_cost = (new_unr * 2000 + new_uim) as f64;
                        let accept = new_cost <= old_cost
                            || ((old_cost - new_cost) / temp.max(0.2)).exp()
                                > ((rng.next_usize(1000) as f64) / 1000.0);

                        if accept {
                            cur_unrouted = new_unr;
                            cur_uim = new_uim;
                            if (new_unr, new_uim) < (best_unrouted, best_uim_used) {
                                best_unrouted = new_unr;
                                best_uim_used = new_uim;
                                best_unit_mc = unit_mc.clone();
                                best_input_pads = input_pads.clone();
                                best_pad_used_for_io = pad_used_for_io.clone();
                            }
                        } else {
                            pad_used_for_io.remove(&cand_pad);
                            pad_used_for_io.insert(old_pad.clone());
                            input_pads.insert(in_name, old_pad);
                        }
                    }
                }
            }
        }
    }

        final_unit_mc = best_unit_mc;
        final_input_pads = best_input_pads;
        final_undriven_bidir_pad = undriven_bidir_pad.clone();
        let _ = best_pad_used_for_io;
        if best_unrouted == 0 {
            placed_ok = true;
            break;
        }
    }

    if !placed_ok {
        return Err(format!(
            "design does not fit in {:?} ({package}): could not satisfy UIM routing and neighbor PT1 foldback constraints",
            db.family
        ));
    }

    let unit_mc = final_unit_mc;
    let input_pads = final_input_pads;
    let undriven_bidir_pad = final_undriven_bidir_pad;

    // 5. Final Global Net Promotion (GCLK1..3, GCLR, GOE1..6) based on actual placed sources
    let sig_sources = build_sig_sources(&units, &unit_mc, &input_pads, &undriven_bidir_pad);

    // GCLR: available if source is `Pad("R")` (matching pre-packed guaranteed_gclr first)
    let mut gclr_active: Option<(usize, bool)> = guaranteed_gclr.filter(|&(sig_id, _)| {
        sig_sources[sig_id] == Some(SignalSource::Pad("R".to_string()))
    });
    if gclr_active.is_none() {
        for u in &units {
            if let ClearSource::CandidateGlobal { sig_id, inverted, .. } = u.ar {
                if sig_sources[sig_id] == Some(SignalSource::Pad("R".to_string())) {
                    gclr_active = Some((sig_id, inverted));
                    break;
                }
            }
            if let Some(ref co) = u.copacked_reg {
                if let ClearSource::CandidateGlobal { sig_id, inverted, .. } = co.ar {
                    if sig_sources[sig_id] == Some(SignalSource::Pad("R".to_string())) {
                        gclr_active = Some((sig_id, inverted));
                        break;
                    }
                }
            }
        }
    }

    // GCLK1..3: up to 3 `(SignalSource::Pad(p), inverted)` where `p_PAD` is in GCLK mux values,
    // assigned in exact `(ce_count, total_count)` priority order matching `guaranteed_gclks`.
    let mut gclk_assigned: [Option<(usize, SignalSource, bool)>; 3] = [None, None, None];
    let mut gclk_order: Vec<(usize, bool)> = Vec::new();
    for u in &units {
        if let Some(ClockSource::CandidateGlobal { sig_id, inverted, .. }) = u.clk {
            gclk_order.push((sig_id, inverted));
        }
        if let Some(ref co) = u.copacked_reg {
            if let ClockSource::CandidateGlobal { sig_id, inverted, .. } = co.clk {
                gclk_order.push((sig_id, inverted));
            }
        }
    }
    gclk_order.sort_by(|a, b| {
        let pa = clk_pair_priority.get(a).copied().unwrap_or((0, 0));
        let pb = clk_pair_priority.get(b).copied().unwrap_or((0, 0));
        pb.cmp(&pa).then_with(|| a.cmp(b))
    });
    gclk_order.dedup();
    for (sig_id, inverted) in gclk_order {
        let Some(ref src) = sig_sources[sig_id] else {
            continue;
        };
        let net_name = src.to_db_net_name();
        for i in 0..3 {
            if gclk_assigned[i].is_none() {
                if let Some(ref mux) = db.gclk[i].mux {
                    if mux.values.contains_key(&net_name) {
                        gclk_assigned[i] = Some((sig_id, src.clone(), inverted));
                        break;
                    }
                }
            }
        }
    }

    // GOE1..6: match `(sig_id, inverted)` whose placed `SignalSource` appears in `db.goe[i].mux`
    let mut goe_assigned: [Option<(usize, SignalSource, bool)>; 6] =
        [None, None, None, None, None, None];
    for u in &units {
        if let OeSource::CandidateGlobal { sig_id, inverted, .. } = u.oe {
            if goe_assigned.iter().any(|slot| {
                slot.as_ref().map(|(s, _, inv)| (*s, *inv)) == Some((sig_id, inverted))
            }) {
                continue;
            }
            if let Some(ref src) = sig_sources[sig_id] {
                let net_name = src.to_db_net_name();
                for i in 0..6 {
                    if goe_assigned[i].is_none() {
                        if let Some(ref mux) = db.goe[i].mux {
                            if mux.values.contains_key(&net_name) {
                                goe_assigned[i] = Some((sig_id, src.clone(), inverted));
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    let find_gclk = |sig_id: usize, inverted: bool| -> Option<usize> {
        gclk_assigned.iter().position(|slot| {
            slot.as_ref().map(|(s, _, inv)| (*s, *inv)) == Some((sig_id, inverted))
        })
    };
    let find_goe = |sig_id: usize, inverted: bool| -> Option<usize> {
        goe_assigned.iter().position(|slot| {
            slot.as_ref().map(|(s, _, inv)| (*s, *inv)) == Some((sig_id, inverted))
        })
    };
    let is_gclr = |sig_id: usize, inverted: bool| -> bool {
        gclr_active == Some((sig_id, inverted))
    };

    // Recompute exact per-block UIM signal requirements (excluding signals promoted to GCLK/GCLR/GOE!)
    let mut exact_block_reqs: Vec<BTreeSet<SignalSource>> = vec![BTreeSet::new(); db.blocks.len()];
    let add_cube_vars = |c: Cube, set: &mut BTreeSet<SignalSource>| -> Result<(), String> {
        let mut m = c.used_vars_mask();
        while let Some(v) = m.pop_first() {
            let src = sig_sources[v]
                .as_ref()
                .ok_or_else(|| format!("unplaced internal signal '{}'", ir.signals[v].name))?;
            set.insert(src.clone());
        }
        Ok(())
    };

    for u in &units {
        let Some(mc_idx) = unit_mc[u.id] else {
            continue;
        };
        let b_idx = db.macrocells[mc_idx].block_idx;
        let req = &mut exact_block_reqs[b_idx];

        let uses_fast_pad = u
            .fast_input_pad
            .as_ref()
            .map(|in_name| input_pads.get(in_name) == Some(&db.macrocells[mc_idx].pad))
            .unwrap_or(false)
            && u.primary_reg_idx.is_some()
            && u.copacked_reg.is_none();

        if !uses_fast_pad {
            for &c in &u.cone.sum_cubes {
                add_cube_vars(c, req)?;
            }
            if let Some(xc) = u.cone.xor_pt2_cube {
                add_cube_vars(xc, req)?;
            }
        }
        if let Some(ce) = u.ce_cube {
            add_cube_vars(ce, req)?;
        }
        if let Some(ap) = u.ap_cube {
            add_cube_vars(ap, req)?;
        }
        match &u.clk {
            Some(ClockSource::CandidateGlobal {
                sig_id,
                inverted,
                fallback_cube,
                ..
            }) => {
                if find_gclk(*sig_id, *inverted).is_none() {
                    add_cube_vars(*fallback_cube, req)?;
                }
            }
            Some(ClockSource::ProductTerm(c)) => add_cube_vars(*c, req)?,
            None => {}
        }
        match &u.ar {
            ClearSource::CandidateGlobal {
                sig_id,
                inverted,
                fallback_cube,
                ..
            } => {
                if !is_gclr(*sig_id, *inverted) {
                    add_cube_vars(*fallback_cube, req)?;
                }
            }
            ClearSource::ProductTerm(c) => add_cube_vars(*c, req)?,
            ClearSource::None => {}
        }
        match &u.oe {
            OeSource::CandidateGlobal {
                sig_id,
                inverted,
                fallback_cube,
                ..
            } => {
                if find_goe(*sig_id, *inverted).is_none() {
                    add_cube_vars(*fallback_cube, req)?;
                }
            }
            OeSource::ProductTerm(c) => add_cube_vars(*c, req)?,
            OeSource::Disabled | OeSource::AlwaysOn => {}
        }
        if let Some(ref co) = u.copacked_reg {
            add_cube_vars(co.d_pt2_cube, req)?;
            if let Some(ce) = co.ce_cube {
                add_cube_vars(ce, req)?;
            }
            match &co.clk {
                ClockSource::CandidateGlobal {
                    sig_id,
                    inverted,
                    fallback_cube,
                    ..
                } => {
                    if find_gclk(*sig_id, *inverted).is_none() {
                        add_cube_vars(*fallback_cube, req)?;
                    }
                }
                ClockSource::ProductTerm(c) => add_cube_vars(*c, req)?,
            }
            match &co.ar {
                ClearSource::CandidateGlobal {
                    sig_id,
                    inverted,
                    fallback_cube,
                    ..
                } => {
                    if !is_gclr(*sig_id, *inverted) {
                        add_cube_vars(*fallback_cube, req)?;
                    }
                }
                ClearSource::ProductTerm(c) => add_cube_vars(*c, req)?,
                ClearSource::None => {}
            }
        }
    }

    // Route all blocks through sparse UIM multiplexers
    let mut block_uim_routes: Vec<BTreeMap<usize, SignalSource>> = Vec::with_capacity(db.blocks.len());
    let mut block_src_to_slot: Vec<BTreeMap<SignalSource, usize>> = Vec::with_capacity(db.blocks.len());
    for (b_idx, req_set) in exact_block_reqs.into_iter().enumerate() {
        let req_vec: Vec<SignalSource> = req_set.into_iter().collect();
        let routed = route_block_uim(&db.blocks[b_idx], &req_vec).map_err(|witness| {
            let names: Vec<String> = witness.iter().map(|s| s.to_db_net_name()).collect();
            format!(
                "UIM routing failed in Logic Block {} (Hall-violating signal conflict among {} signals: {})",
                db.blocks[b_idx].name,
                names.len(),
                names.join(", ")
            )
        })?;
        let rev: BTreeMap<SignalSource, usize> = routed
            .iter()
            .map(|(&slot, src)| (src.clone(), slot))
            .collect();
        block_uim_routes.push(routed);
        block_src_to_slot.push(rev);
    }

    // 6. Encode complete hardware fuse image
    let mut fuses = db.init_fuse_buffer();

    // Global device config options
    db.config.options["arming_switch"].encode(&mut fuses, "armed")?;
    db.config.options["jtag_pin_func"].encode(
        &mut fuses,
        if options.jtag_enabled { "jtag" } else { "user" },
    )?;
    db.config.options["termination"].encode(
        &mut fuses,
        if options.pin_keeper {
            "bus_keeper"
        } else {
            "high_z"
        },
    )?;
    db.config.options["read_protection"].encode(
        &mut fuses,
        if options.security { "on" } else { "off" },
    )?;
    if let Some(rh) = db.config.options.get("reset_hysteresis") {
        rh.encode(
            &mut fuses,
            if options.power_reset_hysteresis {
                "large"
            } else {
                "small"
            },
        )?;
    }
    db.config.options["pd1_pin_func"].encode(&mut fuses, "user")?;
    db.config.options["pd2_pin_func"].encode(&mut fuses, "user")?;

    if let Some(ues) = options.ues_ascii {
        for (byte_idx, &ch) in ues.iter().enumerate() {
            if let Some(ufield) = db.user_bytes.get(byte_idx) {
                for bit in 0..8 {
                    if let Some(&f_idx) = ufield.fuses.get(bit) {
                        // MSB-first per prjbureau user byte values (`bit0 = 128 .. bit7 = 1`)
                        fuses[f_idx] = ((ch >> (7 - bit)) & 1) as u8;
                    }
                }
            }
        }
    }

    // Global nets
    if let Some((_, inv)) = gclr_active {
        db.gclr
            .invert
            .encode(&mut fuses, if inv { "on" } else { "off" })?;
    }
    for (i, slot) in gclk_assigned.iter().enumerate() {
        if let Some((_, src, inv)) = slot {
            db.gclk[i]
                .invert
                .encode(&mut fuses, if *inv { "on" } else { "off" })?;
            if let Some(ref mux) = db.gclk[i].mux {
                mux.encode(&mut fuses, &src.to_db_net_name())?;
            }
        }
    }
    for (i, slot) in goe_assigned.iter().enumerate() {
        if let Some((_, src, inv)) = slot {
            db.goe[i]
                .invert
                .encode(&mut fuses, if *inv { "on" } else { "off" })?;
            if let Some(ref mux) = db.goe[i].mux {
                mux.encode(&mut fuses, &src.to_db_net_name())?;
            }
        }
    }

    // UIM switch muxes
    for (b_idx, routed) in block_uim_routes.iter().enumerate() {
        let block = &db.blocks[b_idx];
        for (&local_slot, src) in routed {
            let sw_idx = block.switches[local_slot];
            db.switches[sw_idx]
                .mux
                .encode(&mut fuses, &src.to_db_net_name())?;
        }
    }

    // Product term encoder helper (supports both UIM literals and intra-block Foldback NAND columns)
    let encode_pt_ext = |f_buf: &mut [u8],
                         mc_idx: usize,
                         pt_slot: usize,
                         ec_opt: Option<EncCube>|
     -> Result<bool, String> {
        let mc = &db.macrocells[mc_idx];
        let block = &db.blocks[mc.block_idx];
        let (start, end) = mc.pterm_ranges[pt_slot];
        let Some(ec) = ec_opt else {
            f_buf[start..end].fill(0);
            return Ok(false);
        };
        let cube = ec.cube;
        if cube.is_contradiction() {
            f_buf[start..end].fill(0);
            return Ok(false);
        }
        f_buf[start..end].fill(1);
        let src_to_slot = &block_src_to_slot[mc.block_idx];

        let mut fm = ec.flb_mask;
        while fm != 0 {
            let local_mc = fm.trailing_zeros() as usize;
            fm &= fm - 1;
            f_buf[start + block.flb_col[local_mc]] = 0;
        }
        let mut pm = cube.pos;
        while let Some(v) = pm.pop_first() {
            let src = sig_sources[v].as_ref().unwrap();
            let slot = src_to_slot[src];
            f_buf[start + block.uim_pos_col[slot]] = 0;
        }
        let mut nm = cube.neg;
        while let Some(v) = nm.pop_first() {
            let src = sig_sources[v].as_ref().unwrap();
            let slot = src_to_slot[src];
            f_buf[start + block.uim_neg_col[slot]] = 0;
        }
        Ok(true)
    };

    let encode_pt = |f_buf: &mut [u8],
                     mc_idx: usize,
                     pt_slot: usize,
                     cube_opt: Option<Cube>|
     -> Result<bool, String> {
        encode_pt_ext(
            f_buf,
            mc_idx,
            pt_slot,
            cube_opt.map(|cube| EncCube { cube, flb_mask: 0 }),
        )
    };

    let set_mc_opt = |f_buf: &mut [u8], mc_idx: usize, opt_name: &str, val: &str| -> Result<(), String> {
        db.macrocells[mc_idx].options[opt_name]
            .encode(f_buf, val)
            .map_err(|e| format!("MC{} {opt_name}: {e}", mc_idx + 1))
    };

    // Sub-pass 6a: Pre-allocate borrowed neighbor PT1 Foldback NAND slots per Logic Block
    let mut avail_hosts: Vec<Vec<usize>> = vec![Vec::new(); db.blocks.len()];
    for h in &units {
        if h.can_donate_pt1() {
            if let Some(h_mc) = unit_mc[h.id] {
                avail_hosts[db.macrocells[h_mc].block_idx].push(h_mc);
            }
        }
    }
    let mut borrowed_pt1_on_mc: Vec<Option<Cube>> = vec![None; n_mcs];
    let mut pre_enc_sum: Vec<Vec<EncCube>> = vec![Vec::new(); units.len()];
    for u in &units {
        let Some(mc_idx) = unit_mc[u.id] else {
            continue;
        };
        let b_idx = db.macrocells[mc_idx].block_idx;
        let mut enc_sum: Vec<EncCube> = u
            .cone
            .sum_cubes
            .iter()
            .map(|&cube| EncCube { cube, flb_mask: 0 })
            .collect();
        for _ in 0..u.borrowed_flbs {
            let Some((grp, prefix, flb_c, prev_flb)) = find_best_foldback_group(&enc_sum, 2) else {
                break;
            };
            let Some(host_mc) = avail_hosts[b_idx].pop() else {
                return Err(format!(
                    "insufficient PT1 foldback donors in Block {}",
                    db.blocks[b_idx].name
                ));
            };
            borrowed_pt1_on_mc[host_mc] = Some(flb_c);
            let mut next_sum = Vec::with_capacity(enc_sum.len() - grp.len() + 1);
            for (idx, item) in enc_sum.into_iter().enumerate() {
                if !grp.contains(&idx) {
                    next_sum.push(item);
                }
            }
            next_sum.push(EncCube {
                cube: prefix,
                flb_mask: prev_flb | (1u16 << db.macrocells[host_mc].local_idx),
            });
            enc_sum = next_sum;
        }
        pre_enc_sum[u.id] = enc_sum;
    }

    let mut used_macrocells = 0usize;
    let mut used_product_terms = 0usize;
    let mut used_foldbacks = 0usize;
    let mut max_cascade_hops = 0usize;
    let mut uses_global_clock = false;
    let mut uses_array_clock = false;
    let mut uses_pterm_ce = false;
    let mut uses_pterm_oe = false;
    let mut uses_pterm_async = false;
    let mut has_array_reg_data = false;
    let mut any_slow_slew_output = false;
    let mut output_pads: BTreeMap<String, String> = BTreeMap::new();
    let mut register_mcs: BTreeMap<usize, usize> = BTreeMap::new();
    let mut block_used_mcs = vec![0usize; db.blocks.len()];
    let mut block_foldbacks = vec![0usize; db.blocks.len()];
    let mut block_cascades = vec![0usize; db.blocks.len()];

    for u in &units {
        if let Some(oidx) = u.output_idx {
            if matches!(u.oe, OeSource::Disabled) && u.primary_reg_idx.is_none() {
                output_pads.insert(ir.outputs[oidx].name.clone(), undriven_bidir_pad[&u.id].clone());
                continue;
            }
        }
        let mc_idx = unit_mc[u.id].unwrap();
        let b_idx = db.macrocells[mc_idx].block_idx;
        used_macrocells += 1;
        block_used_mcs[b_idx] += 1;

        if let Some(oidx) = u.output_idx {
            output_pads.insert(
                ir.outputs[oidx].name.clone(),
                db.macrocells[mc_idx].pad.clone(),
            );
            if !u.fast_slew {
                any_slow_slew_output = true;
            }
        }
        if let Some(ridx) = u.primary_reg_idx {
            register_mcs.insert(ridx, mc_idx);
        }
        if let Some(ref co) = u.copacked_reg {
            register_mcs.insert(co.reg_idx, mc_idx);
        }

        // Determine per-PT special assignments on the primary macrocell
        let mut pt_assigned: [Option<Cube>; 5] = [None; 5];
        let mut pt_is_sum = [true; 5];

        // PT1: borrowed neighbor Foldback NAND if scheduled on this macrocell, otherwise sum (self-FLB checked below)
        if let Some(b_flb) = borrowed_pt1_on_mc[mc_idx] {
            pt_is_sum[0] = false;
            pt_assigned[0] = Some(b_flb);
            set_mc_opt(&mut fuses, mc_idx, "pt1_mux", "flb")?;
            used_foldbacks += 1;
            block_foldbacks[b_idx] += 1;
        } else {
            set_mc_opt(&mut fuses, mc_idx, "pt1_mux", "sum")?;
        }

        // PT2: hardware XOR, co-packed PT2 fast D-FF, or sum
        if let Some(ref co) = u.copacked_reg {
            pt_is_sum[1] = false;
            pt_assigned[1] = Some(co.d_pt2_cube);
            set_mc_opt(&mut fuses, mc_idx, "pt2_mux", "xor")?;
        } else if let Some(xc) = u.cone.xor_pt2_cube {
            pt_is_sum[1] = false;
            pt_assigned[1] = Some(xc);
            set_mc_opt(&mut fuses, mc_idx, "pt2_mux", "xor")?;
        } else {
            set_mc_opt(&mut fuses, mc_idx, "pt2_mux", "sum")?;
        }

        // PT3 / GCLR
        let eff_ar = if let Some(ref co) = u.copacked_reg {
            &co.ar
        } else {
            &u.ar
        };
        match eff_ar {
            ClearSource::None => {
                set_mc_opt(&mut fuses, mc_idx, "pt3_mux", "sum")?;
                set_mc_opt(&mut fuses, mc_idx, "gclr_mux", "GND")?;
            }
            ClearSource::CandidateGlobal {
                sig_id,
                inverted,
                fallback_cube,
                ..
            } => {
                if is_gclr(*sig_id, *inverted) {
                    set_mc_opt(&mut fuses, mc_idx, "pt3_mux", "sum")?;
                    set_mc_opt(&mut fuses, mc_idx, "gclr_mux", "GCLR")?;
                } else {
                    uses_pterm_async = true;
                    pt_is_sum[2] = false;
                    pt_assigned[2] = Some(*fallback_cube);
                    set_mc_opt(&mut fuses, mc_idx, "pt3_mux", "ar")?;
                    set_mc_opt(&mut fuses, mc_idx, "gclr_mux", "GND")?;
                }
            }
            ClearSource::ProductTerm(c) => {
                uses_pterm_async = true;
                pt_is_sum[2] = false;
                pt_assigned[2] = Some(*c);
                set_mc_opt(&mut fuses, mc_idx, "pt3_mux", "ar")?;
                set_mc_opt(&mut fuses, mc_idx, "gclr_mux", "GND")?;
            }
        }

        // PT4 / GCLK / CE
        let eff_clk = if let Some(ref co) = u.copacked_reg {
            Some(&co.clk)
        } else {
            u.clk.as_ref()
        };
        match eff_clk {
            None => {
                set_mc_opt(&mut fuses, mc_idx, "pt4_mux", "sum")?;
                set_mc_opt(&mut fuses, mc_idx, "pt4_func", "clk")?;
                set_mc_opt(&mut fuses, mc_idx, "gclk_mux", "GCLK2")?;
            }
            Some(ClockSource::CandidateGlobal {
                sig_id,
                inverted,
                fallback_cube,
                ..
            }) => {
                if let Some(g_idx) = find_gclk(*sig_id, *inverted) {
                    uses_global_clock = true;
                    set_mc_opt(&mut fuses, mc_idx, "gclk_mux", &format!("GCLK{}", g_idx + 1))?;
                    set_mc_opt(&mut fuses, mc_idx, "pt4_func", "ce")?;
                    let eff_ce = u
                        .copacked_reg
                        .as_ref()
                        .and_then(|co| co.ce_cube)
                        .or(u.ce_cube);
                    if let Some(ce_c) = eff_ce {
                        uses_pterm_ce = true;
                        pt_is_sum[3] = false;
                        pt_assigned[3] = Some(ce_c);
                        set_mc_opt(&mut fuses, mc_idx, "pt4_mux", "clk_ce")?;
                    } else {
                        set_mc_opt(&mut fuses, mc_idx, "pt4_mux", "sum")?;
                    }
                } else if u.ce_cube.is_some()
                    || u.copacked_reg.as_ref().and_then(|co| co.ce_cube).is_some()
                {
                    return Err(format!(
                        "register on MC{} requires a GCLK network to use PT4 for CE",
                        mc_idx + 1
                    ));
                } else {
                    uses_array_clock = true;
                    pt_is_sum[3] = false;
                    pt_assigned[3] = Some(*fallback_cube);
                    set_mc_opt(&mut fuses, mc_idx, "pt4_mux", "clk_ce")?;
                    set_mc_opt(&mut fuses, mc_idx, "pt4_func", "clk")?;
                }
            }
            Some(ClockSource::ProductTerm(c)) => {
                uses_array_clock = true;
                pt_is_sum[3] = false;
                pt_assigned[3] = Some(*c);
                set_mc_opt(&mut fuses, mc_idx, "pt4_mux", "clk_ce")?;
                set_mc_opt(&mut fuses, mc_idx, "pt4_func", "clk")?;
            }
        }

        // PT5 / AS / OE
        let mut oe_uses_pt5 = false;
        match &u.oe {
            OeSource::Disabled => {
                set_mc_opt(&mut fuses, mc_idx, "oe_mux", "GND")?;
            }
            OeSource::AlwaysOn => {
                set_mc_opt(&mut fuses, mc_idx, "oe_mux", "VCC_pt5")?;
            }
            OeSource::CandidateGlobal {
                sig_id,
                inverted,
                fallback_cube,
                ..
            } => {
                if let Some(goe_idx) = find_goe(*sig_id, *inverted) {
                    set_mc_opt(&mut fuses, mc_idx, "oe_mux", &format!("GOE{}", goe_idx + 1))?;
                } else {
                    oe_uses_pt5 = true;
                    pt_is_sum[4] = false;
                    pt_assigned[4] = Some(*fallback_cube);
                    set_mc_opt(&mut fuses, mc_idx, "oe_mux", "VCC_pt5")?;
                }
            }
            OeSource::ProductTerm(c) => {
                oe_uses_pt5 = true;
                pt_is_sum[4] = false;
                pt_assigned[4] = Some(*c);
                set_mc_opt(&mut fuses, mc_idx, "oe_mux", "VCC_pt5")?;
            }
        }

        if oe_uses_pt5 {
            uses_pterm_oe = true;
            set_mc_opt(&mut fuses, mc_idx, "pt5_mux", "as_oe")?;
            set_mc_opt(&mut fuses, mc_idx, "pt5_func", "oe")?;
        } else if let Some(ap_c) = u.ap_cube {
            uses_pterm_async = true;
            pt_is_sum[4] = false;
            pt_assigned[4] = Some(ap_c);
            set_mc_opt(&mut fuses, mc_idx, "pt5_mux", "as_oe")?;
            set_mc_opt(&mut fuses, mc_idx, "pt5_func", "as")?;
        } else {
            // Note: footnote [3] in logic.rst requires `pt5_func = "as"` when `oe_mux = "VCC_pt5"` and `pt5_mux = "sum"`!
            set_mc_opt(&mut fuses, mc_idx, "pt5_mux", "sum")?;
            set_mc_opt(&mut fuses, mc_idx, "pt5_func", "as")?;
        }

        //XOR / T-FF / Polarity / Storage / D / O / FB muxes
        // Shared fuses:
        //   xor_a_mux ("sum"=0) <-> cas_mux ("GND"=0)
        //   xor_invert ("on"=0, "off"=1) <-> reset ("GND"=0, "VCC"=1)
        //   o_mux ("sync"=0, "comb"=1) <-> dfast_mux ("pad"=0, "pt2"=1)
        set_mc_opt(&mut fuses, mc_idx, "cas_mux", "GND")?;
        set_mc_opt(&mut fuses, mc_idx, "xor_a_mux", "sum")?;
        set_mc_opt(
            &mut fuses,
            mc_idx,
            "xor_b_mux",
            if u.cone.use_tff { "ff_qn" } else { "VCC_pt12" },
        )?;
        if u.cone.xor_invert_on {
            set_mc_opt(&mut fuses, mc_idx, "xor_invert", "on")?;
            set_mc_opt(&mut fuses, mc_idx, "reset", "GND")?;
        } else {
            set_mc_opt(&mut fuses, mc_idx, "xor_invert", "off")?;
            set_mc_opt(&mut fuses, mc_idx, "reset", "VCC")?;
        }

        let uses_fast_pad = u
            .fast_input_pad
            .as_ref()
            .map(|in_name| input_pads.get(in_name) == Some(&db.macrocells[mc_idx].pad))
            .unwrap_or(false)
            && u.primary_reg_idx.is_some()
            && u.copacked_reg.is_none();

        if u.copacked_reg.is_some() {
            has_array_reg_data = true;
            // Logic Doubling: IO.A = xt (comb), FF.D = PT2 (fast), MC.FB = ffq (sync)
            set_mc_opt(&mut fuses, mc_idx, "storage", "dff")?;
            set_mc_opt(&mut fuses, mc_idx, "o_mux", "comb")?;
            set_mc_opt(&mut fuses, mc_idx, "dfast_mux", "pt2")?;
            set_mc_opt(&mut fuses, mc_idx, "d_mux", "fast")?;
            set_mc_opt(&mut fuses, mc_idx, "fb_mux", "sync")?;
        } else if let Some(sk) = u.storage {
            if u.primary_reg_idx.is_some() && !uses_fast_pad {
                has_array_reg_data = true;
            }
            set_mc_opt(
                &mut fuses,
                mc_idx,
                "storage",
                if sk == StorageKind::Latch {
                    "latch"
                } else {
                    "dff"
                },
            )?;
            set_mc_opt(&mut fuses, mc_idx, "o_mux", "sync")?;
            set_mc_opt(&mut fuses, mc_idx, "dfast_mux", "pad")?;
            set_mc_opt(
                &mut fuses,
                mc_idx,
                "d_mux",
                if uses_fast_pad { "fast" } else { "comb" },
            )?;
            set_mc_opt(&mut fuses, mc_idx, "fb_mux", "sync")?;
        } else {
            set_mc_opt(&mut fuses, mc_idx, "storage", "latch")?;
            set_mc_opt(&mut fuses, mc_idx, "o_mux", "comb")?;
            set_mc_opt(&mut fuses, mc_idx, "dfast_mux", "pt2")?;
            set_mc_opt(&mut fuses, mc_idx, "d_mux", "comb")?;
            set_mc_opt(&mut fuses, mc_idx, "fb_mux", "comb")?;
        }

        set_mc_opt(
            &mut fuses,
            mc_idx,
            "output_driver",
            if u.open_drain || options.open_drain_default {
                "open_drain"
            } else {
                "push_pull"
            },
        )?;
        set_mc_opt(
            &mut fuses,
            mc_idx,
            "slew_rate",
            if u.fast_slew { "fast" } else { "slow" },
        )?;
        set_mc_opt(
            &mut fuses,
            mc_idx,
            "low_power",
            if options.low_power { "on" } else { "off" },
        )?;

        // Distribute `pre_enc_sum` (with self-PT1 Foldback NAND compression when >= 3 cubes share a common prefix!)
        let mut enc_sum: Vec<EncCube> = if uses_fast_pad {
            Vec::new()
        } else {
            pre_enc_sum[u.id].clone()
        };

        let avail_sum_slots = pt_is_sum.iter().filter(|&&b| b).count();
        if !u.prefer_cascade_over_foldback && enc_sum.len() > avail_sum_slots && pt_is_sum[0] {
            if let Some((grp, prefix, flb_pt1_cube, prev_flb)) = find_best_foldback_group(&enc_sum, 3) {
                // Only use self-PT1 foldback if saving `grp.len() - 1` cubes reduces PT/cascade cost more than losing PT1 (`1` slot)
                if grp.len() >= 3 {
                    pt_is_sum[0] = false;
                    pt_assigned[0] = Some(flb_pt1_cube);
                    set_mc_opt(&mut fuses, mc_idx, "pt1_mux", "flb")?;
                    used_foldbacks += 1;
                    block_foldbacks[b_idx] += 1;

                    let local_idx = db.macrocells[mc_idx].local_idx;
                    let mut next_sum = Vec::with_capacity(enc_sum.len() - grp.len() + 1);
                    for (idx, item) in enc_sum.into_iter().enumerate() {
                        if !grp.contains(&idx) {
                            next_sum.push(item);
                        }
                    }
                    next_sum.push(EncCube {
                        cube: prefix,
                        flb_mask: prev_flb | (1u16 << local_idx),
                    });
                    enc_sum = next_sum;
                }
            }
        }

        let mut pt_assigned_ext: [Option<EncCube>; 5] =
            pt_assigned.map(|opt| opt.map(|cube| EncCube { cube, flb_mask: 0 }));
        let mut sum_iter = enc_sum.into_iter();

        let mut any_pt_active = false;
        for slot in 0..5 {
            if pt_is_sum[slot] {
                if let Some(ec) = sum_iter.next() {
                    pt_assigned_ext[slot] = Some(ec);
                }
            }
            if encode_pt_ext(&mut fuses, mc_idx, slot, pt_assigned_ext[slot])? {
                any_pt_active = true;
                used_product_terms += 1;
            }
        }
        set_mc_opt(
            &mut fuses,
            mc_idx,
            "pt_power",
            if any_pt_active { "on" } else { "off" },
        )?;

        // Remaining sum cubes spill into upstream cascade donor macrocells (`mc_idx - 1`, `mc_idx - 2`, ...)
        let mut remaining_cubes: Vec<EncCube> = sum_iter.collect();
        if !remaining_cubes.is_empty() {
            let mut donor_idx = 0usize;
            while !remaining_cubes.is_empty() {
                if donor_idx >= mc_idx || (mc_idx / 8) != ((mc_idx - 1 - donor_idx) / 8) {
                    return Err(format!(
                        "cascade spill on MC{} ('{}') crossed 8-MC half-block boundary (donor index {donor_idx})",
                        mc_idx + 1,
                        u.label
                    ));
                }
                let donor_mc = mc_idx - 1 - donor_idx;
                donor_idx += 1;
                used_macrocells += 1;
                block_used_mcs[b_idx] += 1;
                block_cascades[b_idx] += 1;

                // Cascade donor can ALSO simultaneously donate PT1 as a Foldback NAND (`pt1_mux = flb, xor_invert = on`)!
                let mut donor_pt1_flb: Option<Cube> = None;
                if !u.prefer_cascade_over_foldback && remaining_cubes.len() > 5 {
                    if let Some((grp, prefix, flb_c, prev_flb)) = find_best_foldback_group(&remaining_cubes, 3) {
                        if grp.len() >= 3 {
                            donor_pt1_flb = Some(flb_c);
                            used_foldbacks += 1;
                            block_foldbacks[b_idx] += 1;
                            let local_idx = db.macrocells[donor_mc].local_idx;
                            let mut next_rem = Vec::with_capacity(remaining_cubes.len() - grp.len() + 1);
                            for (idx, item) in remaining_cubes.into_iter().enumerate() {
                                if !grp.contains(&idx) {
                                    next_rem.push(item);
                                }
                            }
                            next_rem.push(EncCube {
                                cube: prefix,
                                flb_mask: prev_flb | (1u16 << local_idx),
                            });
                            remaining_cubes = next_rem;
                        }
                    }
                }

                set_mc_opt(
                    &mut fuses,
                    donor_mc,
                    "pt1_mux",
                    if donor_pt1_flb.is_some() { "flb" } else { "sum" },
                )?;
                set_mc_opt(&mut fuses, donor_mc, "pt2_mux", "sum")?;
                set_mc_opt(&mut fuses, donor_mc, "pt3_mux", "sum")?;
                set_mc_opt(&mut fuses, donor_mc, "gclr_mux", "GND")?;
                set_mc_opt(&mut fuses, donor_mc, "pt4_mux", "sum")?;
                set_mc_opt(&mut fuses, donor_mc, "pt4_func", "clk")?;
                set_mc_opt(&mut fuses, donor_mc, "pt5_mux", "sum")?;
                set_mc_opt(&mut fuses, donor_mc, "pt5_func", "as")?;
                set_mc_opt(&mut fuses, donor_mc, "oe_mux", "GND")?;
                set_mc_opt(&mut fuses, donor_mc, "cas_mux", "sum")?;
                set_mc_opt(&mut fuses, donor_mc, "xor_a_mux", "VCC_pt2")?;
                set_mc_opt(&mut fuses, donor_mc, "xor_b_mux", "VCC_pt12")?;
                set_mc_opt(&mut fuses, donor_mc, "xor_invert", "on")?;
                set_mc_opt(&mut fuses, donor_mc, "reset", "GND")?;
                set_mc_opt(
                    &mut fuses,
                    donor_mc,
                    "low_power",
                    if options.low_power { "on" } else { "off" },
                )?;
                set_mc_opt(&mut fuses, donor_mc, "pt_power", "on")?;

                let take_count = if donor_pt1_flb.is_some() { 4 } else { 5 };
                let drain_n = remaining_cubes.len().min(take_count);
                let chunk: Vec<EncCube> = remaining_cubes.drain(..drain_n).collect();

                if let Some(flb_c) = donor_pt1_flb {
                    if encode_pt(&mut fuses, donor_mc, 0, Some(flb_c))? {
                        used_product_terms += 1;
                    }
                    for slot in 1..5 {
                        if encode_pt_ext(&mut fuses, donor_mc, slot, chunk.get(slot - 1).copied())? {
                            used_product_terms += 1;
                        }
                    }
                } else {
                    for slot in 0..5 {
                        if encode_pt_ext(&mut fuses, donor_mc, slot, chunk.get(slot).copied())? {
                            used_product_terms += 1;
                        }
                    }
                }
            }
            max_cascade_hops = max_cascade_hops.max(donor_idx);
        }
    }

    // Build human-readable pin summary & block statistics
    let mut pin_summary = Vec::new();
    for (in_name, pad) in &input_pads {
        let pin = pkg_map.get(pad).copied().unwrap_or(0);
        pin_summary.push(format!("IN   {in_name:<16} -> Pin {pin:<3} ({pad})"));
    }
    for u in &units {
        if let Some(oidx) = u.output_idx {
            let out_name = &ir.outputs[oidx].name;
            let pad = &output_pads[out_name];
            let pin = pkg_map.get(pad).copied().unwrap_or(0);
            let kind = if ir.outputs[oidx].bidir_feedback_sig.is_some() {
                "IO  "
            } else if u.primary_reg_idx.is_some() {
                "REG "
            } else {
                "OUT "
            };
            let mc_note = unit_mc[u.id]
                .map(|m| format!(", MC{}", m + 1))
                .unwrap_or_default();
            pin_summary.push(format!(
                "{kind} {out_name:<16} -> Pin {pin:<3} ({pad}{mc_note})"
            ));
        } else if let Some(mc_idx) = unit_mc[u.id] {
            pin_summary.push(format!("BUR  {:<16} -> MC{}", u.label, mc_idx + 1));
        }
        if let Some(ref co) = u.copacked_reg {
            let mc_idx = unit_mc[u.id].unwrap();
            pin_summary.push(format!(
                "BUR+ {:<16} -> MC{} (co-packed PT2 FF)",
                ir.signals[co.sig_id].name,
                mc_idx + 1
            ));
        }
    }

    let block_stats = db
        .blocks
        .iter()
        .enumerate()
        .map(|(b_idx, b)| BlockStat {
            block_name: b.name.clone(),
            used_mcs: block_used_mcs[b_idx],
            used_uim: block_uim_routes[b_idx].len(),
            used_foldbacks: block_foldbacks[b_idx],
            used_cascades: block_cascades[b_idx],
        })
        .collect();

    // Compute exact topological combinational logic depth across intermediate IrNodes
    let node_by_sig: BTreeMap<usize, usize> = ir
        .nodes
        .iter()
        .enumerate()
        .map(|(idx, n)| (n.signal, idx))
        .collect();
    fn eval_sig_depth(
        sig: usize,
        node_by_sig: &BTreeMap<usize, usize>,
        nodes: &[IrNode],
        memo: &mut BTreeMap<usize, usize>,
        visiting: &mut BTreeSet<usize>,
    ) -> usize {
        if let Some(&d) = memo.get(&sig) {
            return d;
        }
        let Some(&n_idx) = node_by_sig.get(&sig) else {
            return 0;
        };
        if !visiting.insert(sig) {
            return 1;
        }
        let mut max_in = 0usize;
        let mut m = nodes[n_idx].expr.used_vars_mask();
        while let Some(v) = m.pop_first() {
            max_in = max_in.max(eval_sig_depth(v, node_by_sig, nodes, memo, visiting));
        }
        visiting.remove(&sig);
        let d = 1 + max_in;
        memo.insert(sig, d);
        d
    }
    let mut depth_memo = BTreeMap::new();
    let mut depth_visit = BTreeSet::new();
    let merged_out_indices: BTreeSet<usize> = units
        .iter()
        .filter(|u| u.primary_reg_idx.is_none() && u.copacked_reg.is_none() && u.fb_signal.is_some())
        .filter_map(|u| u.output_idx)
        .collect();
    let mut max_comb_levels = 1usize;
    for reg in &ir.registers {
        let mut m = reg.data.used_vars_mask();
        if let Some(ref ce) = reg.ce {
            m |= ce.used_vars_mask();
        }
        let mut max_in = 0usize;
        while let Some(v) = m.pop_first() {
            max_in = max_in.max(eval_sig_depth(
                v,
                &node_by_sig,
                &ir.nodes,
                &mut depth_memo,
                &mut depth_visit,
            ));
        }
        max_comb_levels = max_comb_levels.max(1 + max_in);
    }
    for (out_idx, out) in ir.outputs.iter().enumerate() {
        if out.direct_reg.is_some() || out.oe.as_ref().map(|s| s.is_zero()).unwrap_or(false) {
            continue;
        }
        if merged_out_indices.contains(&out_idx)
            && out.data.cubes.len() == 1
            && out.data.cubes[0].literal_count() == 1
            && out.data.cubes[0].neg.is_empty()
        {
            let s = out.data.cubes[0].pos.first_var().unwrap();
            let d = eval_sig_depth(s, &node_by_sig, &ir.nodes, &mut depth_memo, &mut depth_visit)
                .max(1);
            max_comb_levels = max_comb_levels.max(d);
            continue;
        }
        let mut m = out.data.used_vars_mask();
        let mut max_in = 0usize;
        while let Some(v) = m.pop_first() {
            max_in = max_in.max(eval_sig_depth(
                v,
                &node_by_sig,
                &ir.nodes,
                &mut depth_memo,
                &mut depth_visit,
            ));
        }
        max_comb_levels = max_comb_levels.max(1 + max_in);
    }
    let has_comb_paths = ir
        .outputs
        .iter()
        .any(|o| o.direct_reg.is_none() && !o.oe.as_ref().map(|s| s.is_zero()).unwrap_or(false));

    let fit_res = FitResult {
        fuses,
        input_pads,
        output_pads,
        register_mcs,
        used_macrocells,
        used_product_terms,
        used_foldbacks,
        max_cascade_hops,
        max_comb_levels,
        has_comb_paths,
        uses_global_clock,
        uses_array_clock,
        uses_pterm_ce,
        uses_pterm_oe,
        uses_pterm_async,
        has_array_reg_data,
        any_slow_slew_output,
        block_stats,
        pin_summary,
    };

    // Mandatory built-in round-trip fuse decoding & functional equivalence verification against pre-legalization IR!
    crate::verify::equiv::verify_fitted_bitstream(db, &orig_ir, &fit_res, &fit_res.fuses, options)?;

    Ok(fit_res)
}
