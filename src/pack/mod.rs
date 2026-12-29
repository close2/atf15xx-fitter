//! Macrocell packer: maps optimized `CpldIr` outputs, buried nodes, and registers into
//! legal ATF15xx macrocell configurations (including cascade chains and dual-resource
//! "Logic Doubling" where a combinational output pin co-hosts a buried 1-PT flip-flop).

use crate::ir::{CpldIr, Cube, Sop, StorageKind, VarMask};
use crate::opt::{ConeRealization, synthesize_comb_cone, synthesize_reg_cone};

#[derive(Debug, Clone)]
pub enum ClockSource {
    /// Global clock candidate (`input_signal_id`, `inverted`), falls back to PT4 cube if not promoted.
    CandidateGlobal {
        sig_id: usize,
        inverted: bool,
        fallback_cube: Cube,
        guaranteed: bool,
    },
    /// Product-term clock on `PT4` (`pt4_mux = "clk_ce", pt4_func = "clk"`).
    ProductTerm(Cube),
}

#[derive(Debug, Clone)]
pub enum ClearSource {
    None,
    /// Global clear candidate (`input_signal_id`, `inverted`), falls back to PT3 cube if not promoted.
    CandidateGlobal {
        sig_id: usize,
        inverted: bool,
        fallback_cube: Cube,
        guaranteed: bool,
    },
    /// Product-term async reset on `PT3`.
    ProductTerm(Cube),
}

#[derive(Debug, Clone)]
pub enum OeSource {
    /// Always disabled (`oe_mux = "GND"`): buried macrocell or input-only pad.
    Disabled,
    /// Always enabled (`oe_mux = "VCC_pt5", pt5_func = "as"`).
    AlwaysOn,
    /// Single-literal OE eligible for `GOE1..6` (`sig_id`, `inverted`), falls back to `PT5`.
    CandidateGlobal {
        sig_id: usize,
        inverted: bool,
        fallback_cube: Cube,
        guaranteed: bool,
    },
    /// Product-term OE on `PT5` (`oe_mux = "VCC_pt5", pt5_mux = "as_oe", pt5_func = "oe"`).
    ProductTerm(Cube),
}

/// Secondary buried 1-PT D-FF co-packed onto a combinational output macrocell ("Logic Doubling").
#[derive(Debug, Clone)]
pub struct CoPackedRegister {
    pub reg_idx: usize,
    pub sig_id: usize,
    /// Single active-high product term placed in `PT2` (`d_mux = "fast", dfast_mux = "pt2"`).
    pub d_pt2_cube: Cube,
    pub clk: ClockSource,
    pub ce_cube: Option<Cube>,
    pub ar: ClearSource,
}

/// A logical unit placed onto one primary macrocell (plus `cascade_donors` upstream neighbors in the same 8-MC half-block).
#[derive(Debug, Clone)]
pub struct PackedUnit {
    pub id: usize,
    pub label: String,
    /// If driving an output/bidir pin, the index in `CpldIr::outputs`.
    pub output_idx: Option<usize>,
    /// If producing an internal feedback signal on `MC.FB`, its `CpldIr` signal ID.
    pub fb_signal: Option<usize>,
    /// Primary register index in `CpldIr::registers` (if `o_mux = "sync"` or buried register).
    pub primary_reg_idx: Option<usize>,
    /// Optional co-packed buried register ("Logic Doubling": `IO.A = xt`, `FF.D = pt2`, `MC.FB = ffq`).
    pub copacked_reg: Option<CoPackedRegister>,
    pub cone: ConeRealization,
    pub storage: Option<StorageKind>,
    pub fast_input_pad: Option<String>,
    pub clk: Option<ClockSource>,
    pub ce_cube: Option<Cube>,
    pub ar: ClearSource,
    pub ap_cube: Option<Cube>,
    pub oe: OeSource,
    pub open_drain: bool,
    pub fast_slew: bool,
}

impl PackedUnit {
    /// Conservative lower bound on available local sum product terms (assuming PT3/PT4/PT5 take fallback PTs if needed,
    /// unless guaranteed free). `pnr` also knows exact Global promotion status.
    pub fn guaranteed_local_sum_slots(&self) -> usize {
        let mut slots = 5usize;
        // PT2 reserved if hardware XOR or co-packed PT2 register is present
        if self.cone.xor_pt2_cube.is_some() || self.copacked_reg.is_some() {
            slots -= 1;
        }
        // PT3 reserved only if AR is NOT guaranteed to use dedicated GCLR
        let needs_pt3_for_ar = |ar: &ClearSource| -> bool {
            match ar {
                ClearSource::None => false,
                ClearSource::CandidateGlobal { guaranteed, .. } => !*guaranteed,
                ClearSource::ProductTerm(_) => true,
            }
        };
        let has_pt3_ar = needs_pt3_for_ar(&self.ar)
            || self
                .copacked_reg
                .as_ref()
                .map(|r| needs_pt3_for_ar(&r.ar))
                .unwrap_or(false);
        if has_pt3_ar {
            slots -= 1;
        }
        // PT4 reserved only if CE is present or CLK is NOT guaranteed to use GCLK1..3
        let needs_pt4_for_clk = |clk: &ClockSource| -> bool {
            match clk {
                ClockSource::CandidateGlobal { guaranteed, .. } => !*guaranteed,
                ClockSource::ProductTerm(_) => true,
            }
        };
        let uses_pt4 = self.ce_cube.is_some()
            || self.clk.as_ref().map(needs_pt4_for_clk).unwrap_or(false)
            || self
                .copacked_reg
                .as_ref()
                .map(|co| co.ce_cube.is_some() || needs_pt4_for_clk(&co.clk))
                .unwrap_or(false);
        if uses_pt4 {
            slots -= 1;
        }
        // PT5 reserved if AP is present or OE may need PT5
        let uses_pt5 = self.ap_cube.is_some()
            || matches!(
                self.oe,
                OeSource::CandidateGlobal { .. } | OeSource::ProductTerm(_)
            );
        if uses_pt5 {
            slots -= 1;
        }
        slots
    }

    pub fn required_cascade_donors(&self) -> usize {
        if self.fast_input_pad.is_some() && self.primary_reg_idx.is_some() && self.copacked_reg.is_none() {
            return 0;
        }
        let n_sum = self.cone.sum_cubes.len();
        let local = self.guaranteed_local_sum_slots();
        if n_sum <= local {
            return 0;
        }
        // Account for self-PT1 Foldback NAND prefix compression when estimating cascade donors
        if local >= 2 {
            let max_grp = max_common_prefix_group(&self.cone.sum_cubes);
            if max_grp >= 3 {
                let compressed = n_sum - max_grp + 1;
                let rem_local = local - 1; // PT1 used for foldback
                if compressed <= rem_local {
                    return 0;
                }
                return (compressed - rem_local).div_ceil(5);
            }
        }
        (n_sum - local).div_ceil(5)
    }

    /// Mask of all `CpldIr` signal IDs read through the UIM by this unit (including control fallbacks).
    pub fn uim_signal_mask(&self) -> VarMask {
        let mut mask = if self.fast_input_pad.is_some() && self.primary_reg_idx.is_some() {
            VarMask::ZERO
        } else {
            self.cone.used_vars_mask()
        };
        if let Some(c) = self.ce_cube {
            mask |= c.used_vars_mask();
        }
        if let Some(c) = self.ap_cube {
            mask |= c.used_vars_mask();
        }
        match &self.clk {
            Some(ClockSource::CandidateGlobal {
                fallback_cube,
                guaranteed,
                ..
            }) => {
                if !*guaranteed {
                    mask |= fallback_cube.used_vars_mask();
                }
            }
            Some(ClockSource::ProductTerm(fallback_cube)) => {
                mask |= fallback_cube.used_vars_mask();
            }
            None => {}
        }
        match &self.ar {
            ClearSource::CandidateGlobal {
                fallback_cube,
                guaranteed,
                ..
            } => {
                if !*guaranteed {
                    mask |= fallback_cube.used_vars_mask();
                }
            }
            ClearSource::ProductTerm(fallback_cube) => {
                mask |= fallback_cube.used_vars_mask();
            }
            ClearSource::None => {}
        }
        match &self.oe {
            OeSource::CandidateGlobal { fallback_cube, .. }
            | OeSource::ProductTerm(fallback_cube) => {
                mask |= fallback_cube.used_vars_mask();
            }
            OeSource::Disabled | OeSource::AlwaysOn => {}
        }
        if let Some(ref co) = self.copacked_reg {
            mask |= co.d_pt2_cube.used_vars_mask();
            if let Some(ce) = co.ce_cube {
                mask |= ce.used_vars_mask();
            }
            match &co.clk {
                ClockSource::CandidateGlobal {
                    fallback_cube,
                    guaranteed,
                    ..
                } => {
                    if !*guaranteed {
                        mask |= fallback_cube.used_vars_mask();
                    }
                }
                ClockSource::ProductTerm(fallback_cube) => {
                    mask |= fallback_cube.used_vars_mask();
                }
            }
            match &co.ar {
                ClearSource::CandidateGlobal {
                    fallback_cube,
                    guaranteed,
                    ..
                } => {
                    if !*guaranteed {
                        mask |= fallback_cube.used_vars_mask();
                    }
                }
                ClearSource::ProductTerm(fallback_cube) => {
                    mask |= fallback_cube.used_vars_mask();
                }
                ClearSource::None => {}
            }
        }
        mask
    }
}

fn max_common_prefix_group(cubes: &[Cube]) -> usize {
    let mut best = 0usize;
    for c in cubes {
        let mut vars = c.used_vars_mask();
        while let Some(v) = vars.pop_first() {
            let bit = VarMask::bit(v);
            let prefix = Cube {
                pos: c.pos & !bit,
                neg: c.neg & !bit,
            };
            let p_used = prefix.used_vars_mask();
            let mut seen = VarMask::ZERO;
            let mut cnt = 0usize;
            for cand in cubes {
                if (cand.pos & prefix.pos) != prefix.pos || (cand.neg & prefix.neg) != prefix.neg {
                    continue;
                }
                let extra = cand.used_vars_mask() & !p_used;
                if extra.count_ones() == 1 && (seen & extra).is_empty() {
                    seen |= extra;
                    cnt += 1;
                }
            }
            best = best.max(cnt);
        }
    }
    best
}

fn single_input_literal(ir: &CpldIr, cube: Cube) -> Option<(usize, bool)> {
    if cube.literal_count() != 1 {
        return None;
    }
    let mask = cube.used_vars_mask();
    let sig_id = mask.first_var()?;
    let pol = !(cube.pos & mask).is_empty();
    let _ = ir;
    Some((sig_id, pol))
}

fn classify_clock(
    ir: &CpldIr,
    sop: &Sop,
    guaranteed_gclks: &std::collections::BTreeSet<usize>,
) -> Result<ClockSource, String> {
    if sop.cubes.is_empty() {
        return Err("register has constant-0 clock".to_string());
    }
    if sop.cubes.len() > 1 {
        return Err("internal error: multi-cube clock should have been factored in opt".to_string());
    }
    let c = sop.cubes[0];
    if let Some((sig_id, pol)) = single_input_literal(ir, c) {
        if ir.signals[sig_id].kind == crate::ir::SignalKind::InputPad {
            return Ok(ClockSource::CandidateGlobal {
                sig_id,
                inverted: !pol,
                fallback_cube: c,
                guaranteed: guaranteed_gclks.contains(&sig_id),
            });
        }
    }
    Ok(ClockSource::ProductTerm(c))
}

fn classify_clear(
    ir: &CpldIr,
    sop_opt: &Option<Sop>,
    guaranteed_gclr: Option<usize>,
) -> Result<ClearSource, String> {
    let Some(sop) = sop_opt else {
        return Ok(ClearSource::None);
    };
    if sop.is_zero() {
        return Ok(ClearSource::None);
    }
    if sop.cubes.len() > 1 {
        return Err("internal error: multi-cube AR should have been factored in opt".to_string());
    }
    let c = sop.cubes[0];
    if let Some((sig_id, pol)) = single_input_literal(ir, c) {
        if ir.signals[sig_id].kind == crate::ir::SignalKind::InputPad {
            return Ok(ClearSource::CandidateGlobal {
                sig_id,
                inverted: !pol,
                fallback_cube: c,
                guaranteed: guaranteed_gclr == Some(sig_id),
            });
        }
    }
    Ok(ClearSource::ProductTerm(c))
}

fn classify_oe(ir: &CpldIr, sop_opt: &Option<Sop>) -> Result<OeSource, String> {
    let Some(sop) = sop_opt else {
        return Ok(OeSource::AlwaysOn);
    };
    if sop.is_zero() {
        return Ok(OeSource::Disabled);
    }
    if sop.is_one() {
        return Ok(OeSource::AlwaysOn);
    }
    if sop.cubes.len() > 1 {
        return Err("internal error: multi-cube OE should have been factored in opt".to_string());
    }
    let c = sop.cubes[0];
    if let Some((sig_id, pol)) = single_input_literal(ir, c) {
        return Ok(OeSource::CandidateGlobal {
            sig_id,
            inverted: !pol,
            fallback_cube: c,
            guaranteed: false,
        });
    }
    Ok(OeSource::ProductTerm(c))
}

/// Pack `CpldIr` into `PackedUnit`s, automatically applying dual-packing ("Logic Doubling")
/// whenever buried 1-PT registers can co-inhabit combinational output macrocells to fit within
/// `max_macrocells` (or when `enable_logic_doubling` reduces macrocell pressure).
pub fn pack_design(
    ir: &CpldIr,
    max_macrocells: usize,
    guaranteed_gclks: &std::collections::BTreeSet<usize>,
    guaranteed_gclr: Option<usize>,
) -> Result<Vec<PackedUnit>, String> {
    let mut units: Vec<PackedUnit> = Vec::new();
    let mut claimed_regs = vec![false; ir.registers.len()];
    let mut claimed_nodes = vec![false; ir.nodes.len()];
    let node_by_sig: std::collections::BTreeMap<usize, usize> = ir
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.signal, i))
        .collect();

    // 1. Pack external outputs (combinational or direct registered outputs)
    for (out_idx, out) in ir.outputs.iter().enumerate() {
        let oe = classify_oe(ir, &out.oe)?;

        // Purely undriven inout port (`oe == Disabled`) needs no macrocell logic at all—just pad assignment!
        if matches!(oe, OeSource::Disabled) && out.direct_reg.is_none() {
            let uid = units.len();
            units.push(PackedUnit {
                id: uid,
                label: out.name.clone(),
                output_idx: Some(out_idx),
                fb_signal: None,
                primary_reg_idx: None,
                copacked_reg: None,
                cone: ConeRealization {
                    sum_cubes: Vec::new(),
                    xor_pt2_cube: None,
                    use_tff: false,
                    xor_invert_on: true,
                },
                storage: None,
                fast_input_pad: None,
                clk: None,
                ce_cube: None,
                ar: ClearSource::None,
                ap_cube: None,
                oe: OeSource::Disabled,
                open_drain: out.open_drain,
                fast_slew: out.fast_slew,
            });
            continue;
        }

        if let Some(reg_idx) = out.direct_reg {
            let reg = &ir.registers[reg_idx];
            // Check PT5 conflict: a single macrocell cannot use PT5 for BOTH async preset (`ap`)
            // and a product-term output enable (`oe`) simultaneously unless one is split off.
            let pt5_conflict = reg.ap.is_some()
                && matches!(
                    oe,
                    OeSource::ProductTerm(_) | OeSource::CandidateGlobal { .. }
                );
            if !claimed_regs[reg_idx] && !pt5_conflict {
                claimed_regs[reg_idx] = true;
                let mut clk = classify_clock(ir, &reg.clk, guaranteed_gclks)?;
                let mut ce_cube = reg.ce.as_ref().and_then(|s| s.cubes.first().copied());
                let mut data_sop = reg.data.clone();
                // PT4 cannot be both product-term CLK and CE simultaneously
                if matches!(clk, ClockSource::ProductTerm(_)) && ce_cube.is_some() {
                    let ce_s = reg.ce.as_ref().unwrap();
                    let q = Sop::var(reg.signal, true);
                    data_sop = match reg.kind {
                        StorageKind::Tff => crate::opt::and_sop(ce_s, &data_sop),
                        _ => crate::opt::or_sop(
                            &crate::opt::and_sop(ce_s, &data_sop),
                            &crate::opt::and_sop(&crate::opt::complement_sop(ce_s), &q),
                        ),
                    };
                    ce_cube = None;
                    clk = classify_clock(ir, &reg.clk, guaranteed_gclks)?;
                }
                let cone = synthesize_reg_cone(reg.kind, reg.signal, &data_sop);
                let ar = classify_clear(ir, &reg.ar, guaranteed_gclr)?;
                let ap_cube = reg.ap.as_ref().and_then(|s| s.cubes.first().copied());
                let uid = units.len();
                units.push(PackedUnit {
                    id: uid,
                    label: out.name.clone(),
                    output_idx: Some(out_idx),
                    fb_signal: Some(reg.signal),
                    primary_reg_idx: Some(reg_idx),
                    copacked_reg: None,
                    cone,
                    storage: Some(reg.kind),
                    fast_input_pad: None, // Output pin drives ffq, so pad cannot simultaneously be fast input
                    clk: Some(clk),
                    ce_cube,
                    ar,
                    ap_cube,
                    oe,
                    open_drain: out.open_drain,
                    fast_slew: out.fast_slew,
                });
                continue;
            }
        }

        // Combinational output macrocell: if `out.data` is directly an unclaimed `CombNode` (`fb_mux = comb`),
        // merge that `CombNode` onto this output macrocell so `IO.A = xt` AND `MC.FB = xt` share ONE macrocell!
        let mut merged_fb_sig = None;
        let mut eff_out_sop = &out.data;
        if out.data.cubes.len() == 1 && out.data.cubes[0].literal_count() == 1 && out.data.cubes[0].neg.is_empty() {
            let sig_id = out.data.cubes[0].pos.first_var().unwrap();
            if let Some(&n_idx) = node_by_sig.get(&sig_id) {
                if !claimed_nodes[n_idx] {
                    claimed_nodes[n_idx] = true;
                    merged_fb_sig = Some(sig_id);
                    eff_out_sop = &ir.nodes[n_idx].expr;
                }
            }
        }

        let cone = synthesize_comb_cone(eff_out_sop);
        let uid = units.len();
        units.push(PackedUnit {
            id: uid,
            label: out.name.clone(),
            output_idx: Some(out_idx),
            fb_signal: merged_fb_sig,
            primary_reg_idx: None,
            copacked_reg: None,
            cone,
            storage: None,
            fast_input_pad: None,
            clk: None,
            ce_cube: None,
            ar: ClearSource::None,
            ap_cube: None,
            oe,
            open_drain: out.open_drain,
            fast_slew: out.fast_slew,
        });
    }

    // 2. Pack remaining unclaimed intermediate buried combinational nodes
    for (n_idx, node) in ir.nodes.iter().enumerate() {
        if claimed_nodes[n_idx] {
            continue;
        }
        let cone = synthesize_comb_cone(&node.expr);
        let uid = units.len();
        units.push(PackedUnit {
            id: uid,
            label: ir.signals[node.signal].name.clone(),
            output_idx: None,
            fb_signal: Some(node.signal),
            primary_reg_idx: None,
            copacked_reg: None,
            cone,
            storage: None,
            fast_input_pad: None,
            clk: None,
            ce_cube: None,
            ar: ClearSource::None,
            ap_cube: None,
            oe: OeSource::Disabled,
            open_drain: false,
            fast_slew: true,
        });
    }

    // 3. Pack remaining (buried) registers
    let mut buried_reg_unit_indices: Vec<usize> = Vec::new();
    for (reg_idx, reg) in ir.registers.iter().enumerate() {
        if claimed_regs[reg_idx] {
            continue;
        }
        let clk = classify_clock(ir, &reg.clk, guaranteed_gclks)?;
        let mut ce_cube = reg.ce.as_ref().and_then(|s| s.cubes.first().copied());
        let mut data_sop = reg.data.clone();
        let mut fast_in = reg.fast_input_pad.clone();
        if matches!(clk, ClockSource::ProductTerm(_)) && ce_cube.is_some() {
            let ce_s = reg.ce.as_ref().unwrap();
            let q = Sop::var(reg.signal, true);
            data_sop = match reg.kind {
                StorageKind::Tff => crate::opt::and_sop(ce_s, &data_sop),
                _ => crate::opt::or_sop(
                    &crate::opt::and_sop(ce_s, &data_sop),
                    &crate::opt::and_sop(&crate::opt::complement_sop(ce_s), &q),
                ),
            };
            ce_cube = None;
            fast_in = None;
        }
        let cone = synthesize_reg_cone(reg.kind, reg.signal, &data_sop);
        let ar = classify_clear(ir, &reg.ar, guaranteed_gclr)?;
        let ap_cube = reg.ap.as_ref().and_then(|s| s.cubes.first().copied());
        let uid = units.len();
        buried_reg_unit_indices.push(uid);
        units.push(PackedUnit {
            id: uid,
            label: ir.signals[reg.signal].name.clone(),
            output_idx: None,
            fb_signal: Some(reg.signal),
            primary_reg_idx: Some(reg_idx),
            copacked_reg: None,
            cone,
            storage: Some(reg.kind),
            fast_input_pad: fast_in,
            clk: Some(clk),
            ce_cube,
            ar,
            ap_cube,
            oe: OeSource::Disabled,
            open_drain: false,
            fast_slew: true,
        });
    }

    // 4. Logic Doubling: co-pack eligible 1-PT buried D-FFs onto active-high combinational output macrocells
    // to minimize total macrocell count!
    let _ = max_macrocells;
    {
        let mut to_remove: Vec<usize> = Vec::new();
        for &b_uid in &buried_reg_unit_indices {
            let b_reg_idx = units[b_uid].primary_reg_idx.unwrap();
            let reg = &ir.registers[b_reg_idx];
            // Eligible for PT2 fast-D co-packing: edge-triggered D-FF, no AP, active-high 1-cube D,
            // and at most 1-cube CE (when using a candidate global clock)
            if reg.kind != StorageKind::Dff || reg.ap.is_some() {
                continue;
            }
            let co_clk = units[b_uid].clk.clone().unwrap();
            let co_ce = units[b_uid].ce_cube;
            if co_ce.is_some() && matches!(co_clk, ClockSource::ProductTerm(_)) {
                continue;
            }
            let min_d = crate::opt::minimize_sop(&reg.data);
            if min_d.cubes.len() != 1 {
                continue;
            }
            let d_cube = min_d.cubes[0];
            let co_ar = units[b_uid].ar.clone();
            let sig_id = reg.signal;

            // Find a combinational output unit with `xor_invert_on == true`, no `xor_pt2_cube`,
            // no `fb_signal`, no `copacked_reg`, and room in its local sum slots after reserving PT2/PT3/PT4
            for host in &mut units {
                if host.output_idx.is_none()
                    || host.primary_reg_idx.is_some()
                    || host.copacked_reg.is_some()
                    || host.fb_signal.is_some()
                    || matches!(host.oe, OeSource::Disabled)
                {
                    continue;
                }
                if !host.cone.xor_invert_on || host.cone.xor_pt2_cube.is_some() {
                    continue;
                }
                // Check how many local sum slots remain on host after co-packing
                let mut avail_slots = 4usize; // PT1, PT3, PT4, PT5 (PT2 used by d_pt2_cube)
                if !matches!(co_ar, ClearSource::None) {
                    avail_slots -= 1; // PT3
                }
                if matches!(co_clk, ClockSource::ProductTerm(_)) || co_ce.is_some() {
                    avail_slots -= 1; // PT4
                }
                if matches!(
                    host.oe,
                    OeSource::ProductTerm(_) | OeSource::CandidateGlobal { .. }
                ) {
                    avail_slots -= 1; // PT5
                }
                if host.cone.sum_cubes.len() <= avail_slots {
                    host.copacked_reg = Some(CoPackedRegister {
                        reg_idx: b_reg_idx,
                        sig_id,
                        d_pt2_cube: d_cube,
                        clk: co_clk,
                        ce_cube: co_ce,
                        ar: co_ar,
                    });
                    host.fb_signal = Some(sig_id);
                    to_remove.push(b_uid);
                    break;
                }
            }
        }

        if !to_remove.is_empty() {
            to_remove.sort_unstable();
            for &rem_idx in to_remove.iter().rev() {
                units.remove(rem_idx);
            }
            for (new_id, u) in units.iter_mut().enumerate() {
                u.id = new_id;
            }
        }
    }

    Ok(units)
}
