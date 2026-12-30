//! Macrocell packer: maps optimized `CpldIr` outputs, buried nodes, and registers into
//! legal ATF15xx macrocell configurations (including cascade chains and dual-resource
//! "Logic Doubling" where a combinational output pin co-hosts a buried 1-PT flip-flop).

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{CpldIr, Cube, SignalKind, Sop, StorageKind, VarMask};
use crate::opt::{ConeRealization, synthesize_comb_cone, try_and_sop, try_complement_sop, try_synthesize_reg_cone};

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
    /// Number of external neighbor `PT1` Foldback NAND slots borrowed inside the same Logic Block
    /// to compress `cone.sum_cubes` and save cascade donor macrocells.
    pub borrowed_flbs: usize,
    /// When true (speed mode), prefer fast parallel cascade donors over slower Foldback NANDs.
    pub prefer_cascade_over_foldback: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct EncCube {
    pub cube: Cube,
    pub flb_mask: u16,
}

/// Find the largest group of `>= min_group_len` cubes of form `Prefix & l_1 | ... | Prefix & l_k`
/// sharing the same `flb_mask` that can be factored via De Morgan Foldback NAND `PT1 -> MC.FLB`.
pub fn find_best_foldback_group(
    cubes: &[EncCube],
    min_group_len: usize,
) -> Option<(Vec<usize>, Cube, Cube, u16)> {
    let mut best: Option<(Vec<usize>, Cube, Cube, u16)> = None;
    for ec in cubes {
        let mut vars = ec.cube.used_vars_mask();
        while let Some(v) = vars.pop_first() {
            let bit = VarMask::bit(v);
            let prefix = Cube {
                pos: ec.cube.pos & !bit,
                neg: ec.cube.neg & !bit,
            };
            let flb_m = ec.flb_mask;
            let p_used = prefix.used_vars_mask();

            let mut group_indices = Vec::new();
            let mut neg_lits_cube = Cube::tautology();
            let mut seen_vars = VarMask::ZERO;

            for (j, cand) in cubes.iter().enumerate() {
                if cand.flb_mask != flb_m {
                    continue;
                }
                if (cand.cube.pos & prefix.pos) != prefix.pos
                    || (cand.cube.neg & prefix.neg) != prefix.neg
                {
                    continue;
                }
                let extra = cand.cube.used_vars_mask() & !p_used;
                if extra.count_ones() != 1 || !(seen_vars & extra).is_empty() {
                    continue;
                }
                let ev = extra.first_var().unwrap();
                let pol = !(cand.cube.pos & extra).is_empty();
                seen_vars |= extra;
                neg_lits_cube = neg_lits_cube.with_lit(ev, !pol);
                group_indices.push(j);
            }

            if group_indices.len() >= min_group_len && !neg_lits_cube.is_contradiction() {
                if best
                    .as_ref()
                    .map(|b| group_indices.len() > b.0.len())
                    .unwrap_or(true)
                {
                    best = Some((group_indices, prefix, neg_lits_cube, flb_m));
                }
            }
        }
        if best.as_ref().map(|b| b.0.len() >= 6).unwrap_or(false) {
            break;
        }
    }
    best
}

/// Returns `(required_cascade_donors, actual_borrowed_used)` given `n_borrowed` external
/// neighbor `PT1` Foldbacks (`min_group_len = 2`, 0 local sum slots lost) plus optional
/// self-`PT1` Foldback (`min_group_len = 3`, 1 local sum slot used).
pub fn simulate_foldback_donors(
    sum_cubes: &[Cube],
    local_slots: usize,
    n_borrowed: usize,
) -> (usize, usize) {
    simulate_foldback_donors_ext(sum_cubes, local_slots, n_borrowed, true)
}

/// Extended donor simulator allowing self-`PT1` Foldback NAND compression to be disabled in speed mode.
pub fn simulate_foldback_donors_ext(
    sum_cubes: &[Cube],
    local_slots: usize,
    n_borrowed: usize,
    allow_self_flb: bool,
) -> (usize, usize) {
    let cap_b = n_borrowed.min(12);
    let mut enc_sum: Vec<EncCube> = sum_cubes
        .iter()
        .map(|&cube| EncCube { cube, flb_mask: 0 })
        .collect();
    let mut actual_borrowed = 0usize;
    for b in 0..cap_b {
        if enc_sum.len() <= local_slots {
            break;
        }
        if let Some((grp, prefix, _flb_c, prev_flb)) = find_best_foldback_group(&enc_sum, 2) {
            let mut next_sum = Vec::with_capacity(enc_sum.len() - grp.len() + 1);
            for (idx, item) in enc_sum.into_iter().enumerate() {
                if !grp.contains(&idx) {
                    next_sum.push(item);
                }
            }
            next_sum.push(EncCube {
                cube: prefix,
                flb_mask: prev_flb | (1u16 << b),
            });
            enc_sum = next_sum;
            actual_borrowed += 1;
        } else {
            break;
        }
    }
    if enc_sum.len() <= local_slots {
        return (0, actual_borrowed);
    }
    if allow_self_flb && local_slots >= 2 {
        if let Some((grp, ..)) = find_best_foldback_group(&enc_sum, 3) {
            let compressed = enc_sum.len() - grp.len() + 1;
            let rem_local = local_slots - 1;
            let d = if compressed <= rem_local {
                0
            } else {
                (compressed - rem_local).div_ceil(5)
            };
            return (d, actual_borrowed);
        }
    }
    ((enc_sum.len() - local_slots).div_ceil(5), actual_borrowed)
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

    pub fn is_placed_on_mc(&self) -> bool {
        !(self.output_idx.is_some()
            && matches!(self.oe, OeSource::Disabled)
            && self.primary_reg_idx.is_none())
    }

    pub fn can_donate_pt1(&self) -> bool {
        if !self.is_placed_on_mc()
            || self.borrowed_flbs > 0
            || (self.fast_input_pad.is_some()
                && self.primary_reg_idx.is_some()
                && self.copacked_reg.is_none())
        {
            return false;
        }
        self.cone.sum_cubes.len() + 1 <= self.guaranteed_local_sum_slots()
    }

    pub fn donors_with_borrowed(&self, n_borrowed: usize) -> (usize, usize) {
        if self.fast_input_pad.is_some()
            && self.primary_reg_idx.is_some()
            && self.copacked_reg.is_none()
        {
            return (0, 0);
        }
        simulate_foldback_donors_ext(
            &self.cone.sum_cubes,
            self.guaranteed_local_sum_slots(),
            n_borrowed,
            !self.prefer_cascade_over_foldback,
        )
    }

    pub fn required_cascade_donors(&self) -> usize {
        self.donors_with_borrowed(self.borrowed_flbs).0
    }

    /// Mask of all `CpldIr` signal IDs read through the UIM by this unit (including control fallbacks).
    pub fn uim_signal_mask(&self) -> VarMask {
        self.uim_signal_mask_with_fast_pad(false)
    }

    /// Mask of all `CpldIr` signal IDs read through the UIM by this unit; when `fast_pad_active`
    /// is true, omits `self.cone` variables before OR-ing in control terms.
    pub fn uim_signal_mask_with_fast_pad(&self, fast_pad_active: bool) -> VarMask {
        let mut mask = if fast_pad_active {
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

/// Scarcity-aware assignment of neighbor `PT1 -> MC.FLB` Foldback NAND borrowing across
/// macrocells to satisfy locked half-block cascade boundaries and reduce macrocell demand.
pub fn plan_neighbor_foldbacks(
    units: &mut [PackedUnit],
    unit_locked_mc: &[Option<usize>],
    locked_max_donors: &[usize],
    max_macrocells: usize,
    force_max_scarcity: bool,
    optimize_speed: bool,
) {
    for u in units.iter_mut() {
        u.borrowed_flbs = 0;
        u.prefer_cascade_over_foldback = false;
    }
    let mut cur_total_mcs: usize = units
        .iter()
        .filter(|u| u.is_placed_on_mc())
        .map(|u| 1 + u.required_cascade_donors())
        .sum();

    // Speed cascade promotion: replace slower 3.5 ns self-PT1 Foldback NANDs with fast 1.0 ns
    // parallel cascade donors (up to 3 hops) when spare macrocells fit within device capacity.
    if optimize_speed && !force_max_scarcity {
        let mut order: Vec<usize> = (0..units.len())
            .filter(|&uid| units[uid].is_placed_on_mc())
            .collect();
        order.sort_by_key(|&uid| std::cmp::Reverse(units[uid].cone.sum_cubes.len()));
        for uid in order {
            let d_cur = units[uid].required_cascade_donors();
            let d_fast = simulate_foldback_donors_ext(
                &units[uid].cone.sum_cubes,
                units[uid].guaranteed_local_sum_slots(),
                0,
                false,
            )
            .0;
            let cap = if unit_locked_mc[uid].is_some() {
                locked_max_donors[uid]
            } else {
                7
            };
            let extra = d_fast.saturating_sub(d_cur);
            if d_fast <= cap && d_fast <= 3 && cur_total_mcs + extra <= max_macrocells {
                units[uid].prefer_cascade_over_foldback = true;
                cur_total_mcs += extra;
            }
        }
    }

    let supply = units.iter().filter(|u| u.can_donate_pt1()).count();
    if supply == 0 {
        return;
    }
    let mut used_supply = 0usize;

    // Phase 1: Satisfy locked units whose cascade donors exceed upstream half-block headroom.
    for uid in 0..units.len() {
        if unit_locked_mc[uid].is_none() {
            continue;
        }
        let cap = locked_max_donors[uid];
        if units[uid].required_cascade_donors() > cap && units[uid].prefer_cascade_over_foldback {
            let old_d = units[uid].required_cascade_donors();
            units[uid].prefer_cascade_over_foldback = false;
            let new_d = units[uid].required_cascade_donors();
            cur_total_mcs -= old_d.saturating_sub(new_d);
        }
        while units[uid].required_cascade_donors() > cap {
            let old_d = units[uid].required_cascade_donors();
            let old_b = units[uid].borrowed_flbs;
            let mut chosen: Option<(usize, usize, usize)> = None;
            for target_b in (old_b + 1)..=6 {
                let (d_new, actual_b) = units[uid].donors_with_borrowed(target_b);
                if actual_b > old_b
                    && d_new < old_d
                    && used_supply + (actual_b - old_b) <= supply
                    && actual_b + 1 + d_new <= 15
                {
                    chosen = Some((d_new, actual_b, actual_b - old_b));
                    break;
                }
            }
            let Some((d_new, actual_b, delta_b)) = chosen else {
                break;
            };
            used_supply += delta_b;
            cur_total_mcs -= old_d - d_new;
            units[uid].borrowed_flbs = actual_b;
        }
    }

    // Phase 2: Adaptive scarcity & opportunistic macrocell reduction.
    loop {
        if optimize_speed && !force_max_scarcity && cur_total_mcs <= max_macrocells {
            break;
        }
        let scarce = force_max_scarcity || cur_total_mcs > max_macrocells;
        let supply_cap = if scarce { supply } else { (supply * 3) / 4 };
        let max_b_per_unit = if scarce { 6 } else { 4 };
        let max_b_per_saved_mc = if scarce { 5 } else { 3 };

        let mut best: Option<((usize, std::cmp::Reverse<usize>, usize), usize, usize, usize, usize)> =
            None;
        for uid in 0..units.len() {
            if !units[uid].is_placed_on_mc() {
                continue;
            }
            let cur_d = units[uid].required_cascade_donors();
            if cur_d == 0 {
                continue;
            }
            let cur_b = units[uid].borrowed_flbs;
            for target_b in (cur_b + 1)..=max_b_per_unit {
                let (d_new, actual_b) = units[uid].donors_with_borrowed(target_b);
                if d_new >= cur_d || actual_b <= cur_b {
                    continue;
                }
                let delta_b = actual_b - cur_b;
                if used_supply + delta_b > supply_cap || actual_b + 1 + d_new > 15 {
                    continue;
                }
                let saved_mcs = cur_d - d_new;
                if delta_b > max_b_per_saved_mc * saved_mcs {
                    continue;
                }
                let key = ((delta_b * 16) / saved_mcs, std::cmp::Reverse(cur_d), uid);
                if best.as_ref().map(|b| key < b.0).unwrap_or(true) {
                    best = Some((key, uid, actual_b, delta_b, saved_mcs));
                }
            }
        }

        let Some((_, best_uid, best_actual_b, delta_b, saved_mcs)) = best else {
            break;
        };
        used_supply += delta_b;
        cur_total_mcs -= saved_mcs;
        units[best_uid].borrowed_flbs = best_actual_b;
    }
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
    guaranteed_gclks: &BTreeSet<(usize, bool)>,
) -> Result<ClockSource, String> {
    if sop.cubes.is_empty() {
        return Err("register has constant-0 clock".to_string());
    }
    if sop.cubes.len() > 1 {
        return Err("internal error: multi-cube clock should have been factored in opt".to_string());
    }
    let c = sop.cubes[0];
    if let Some((sig_id, pol)) = single_input_literal(ir, c) {
        let inverted = !pol;
        if ir.signals[sig_id].kind == SignalKind::InputPad
            && guaranteed_gclks.contains(&(sig_id, inverted))
        {
            return Ok(ClockSource::CandidateGlobal {
                sig_id,
                inverted,
                fallback_cube: c,
                guaranteed: true,
            });
        }
    }
    Ok(ClockSource::ProductTerm(c))
}

fn classify_clear(
    ir: &CpldIr,
    sop_opt: &Option<Sop>,
    guaranteed_gclr: Option<(usize, bool)>,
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
        let inverted = !pol;
        if ir.signals[sig_id].kind == SignalKind::InputPad
            && guaranteed_gclr == Some((sig_id, inverted))
        {
            return Ok(ClearSource::CandidateGlobal {
                sig_id,
                inverted,
                fallback_cube: c,
                guaranteed: true,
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
    guaranteed_gclks: &BTreeSet<(usize, bool)>,
    guaranteed_gclr: Option<(usize, bool)>,
    power_up_reset: Option<bool>,
    respect_mc_constraints: bool,
) -> Result<Vec<PackedUnit>, String> {
    let mut units: Vec<PackedUnit> = Vec::new();
    let mut claimed_regs = vec![false; ir.registers.len()];
    let mut claimed_nodes = vec![false; ir.nodes.len()];
    let node_by_sig: BTreeMap<usize, usize> = ir
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.signal, i))
        .collect();

    // 1. Pack external outputs (combinational or direct registered outputs)
    for (out_idx, out) in ir.outputs.iter().enumerate() {
        let oe = classify_oe(ir, &out.oe)?;

        // Purely undriven inout port (`oe == Disabled`) needs no macrocell logic at all—just pad assignment!
        if matches!(oe, OeSource::Disabled) {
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
                borrowed_flbs: 0,
                prefer_cascade_over_foldback: false,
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
                let ce_is_zero = reg.ce.as_ref().map(|s| s.is_zero()).unwrap_or(false);
                if ce_is_zero && reg.kind == StorageKind::Latch {
                    return Err("transparent latch with constant-0 enable is not supported".to_string());
                }
                let mut ce_cube = if ce_is_zero {
                    None
                } else {
                    reg.ce.as_ref().and_then(|s| s.cubes.first().copied())
                };
                let mut data_sop = if ce_is_zero {
                    match reg.kind {
                        StorageKind::Tff => Sop::zero(),
                        StorageKind::Dff => Sop::var(reg.signal, true),
                        StorageKind::Latch => unreachable!(),
                    }
                } else {
                    reg.data.clone()
                };
                // PT4 cannot be both product-term CLK and CE simultaneously
                if matches!(clk, ClockSource::ProductTerm(_)) && ce_cube.is_some() {
                    let ce_s = reg.ce.as_ref().unwrap();
                    if reg.kind == StorageKind::Latch {
                        return Err(format!(
                            "transparent latch '{}' cannot combine CE with a non-GCLK gate enable without feedback",
                            ir.signals[reg.signal].name
                        ));
                    }
                    let q = Sop::var(reg.signal, true);
                    data_sop = match reg.kind {
                        StorageKind::Tff => try_and_sop(ce_s, &data_sop)?,
                        StorageKind::Dff => crate::opt::try_or_sop(
                            &try_and_sop(ce_s, &data_sop)?,
                            &try_and_sop(&try_complement_sop(ce_s)?, &q)?,
                        )?,
                        StorageKind::Latch => unreachable!(),
                    };
                    ce_cube = None;
                    clk = classify_clock(ir, &reg.clk, guaranteed_gclks)?;
                }
                let cone = try_synthesize_reg_cone(
                    reg.kind,
                    reg.signal,
                    &data_sop,
                    reg.init.or(power_up_reset),
                )?;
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
                    borrowed_flbs: 0,
                    prefer_cascade_over_foldback: false,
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
            borrowed_flbs: 0,
            prefer_cascade_over_foldback: false,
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
            borrowed_flbs: 0,
            prefer_cascade_over_foldback: false,
        });
    }

    // 3. Pack remaining (buried) registers
    let mut buried_reg_unit_indices: Vec<usize> = Vec::new();
    for (reg_idx, reg) in ir.registers.iter().enumerate() {
        if claimed_regs[reg_idx] {
            continue;
        }
        let clk = classify_clock(ir, &reg.clk, guaranteed_gclks)?;
        let ce_is_zero = reg.ce.as_ref().map(|s| s.is_zero()).unwrap_or(false);
        if ce_is_zero && reg.kind == StorageKind::Latch {
            return Err("transparent latch with constant-0 enable is not supported".to_string());
        }
        let mut ce_cube = if ce_is_zero {
            None
        } else {
            reg.ce.as_ref().and_then(|s| s.cubes.first().copied())
        };
        let mut data_sop = if ce_is_zero {
            match reg.kind {
                StorageKind::Tff => Sop::zero(),
                StorageKind::Dff => Sop::var(reg.signal, true),
                StorageKind::Latch => unreachable!(),
            }
        } else {
            reg.data.clone()
        };
        let mut fast_in = if ce_is_zero {
            None
        } else {
            reg.fast_input_pad.clone()
        };
        if matches!(clk, ClockSource::ProductTerm(_)) && ce_cube.is_some() {
            let ce_s = reg.ce.as_ref().unwrap();
            if reg.kind == StorageKind::Latch {
                return Err(format!(
                    "transparent latch '{}' cannot combine CE with a non-GCLK gate enable without feedback",
                    ir.signals[reg.signal].name
                ));
            }
            let q = Sop::var(reg.signal, true);
            data_sop = match reg.kind {
                StorageKind::Tff => try_and_sop(ce_s, &data_sop)?,
                StorageKind::Dff => crate::opt::try_or_sop(
                    &try_and_sop(ce_s, &data_sop)?,
                    &try_and_sop(&try_complement_sop(ce_s)?, &q)?,
                )?,
                StorageKind::Latch => unreachable!(),
            };
            ce_cube = None;
            fast_in = None;
        }
        let cone = try_synthesize_reg_cone(
            reg.kind,
            reg.signal,
            &data_sop,
            reg.init.or(power_up_reset),
        )?;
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
            borrowed_flbs: 0,
            prefer_cascade_over_foldback: false,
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
            // power-up init compatible with host `xor_invert = "on"` (`reset = "GND"` -> 0),
            // and CE only when using a guaranteed GCLK network.
            if reg.kind != StorageKind::Dff || reg.ap.is_some() {
                continue;
            }
            if reg.init.or(power_up_reset) == Some(true) {
                continue;
            }
            if respect_mc_constraints
                && ir.mc_constraints.contains_key(&ir.signals[reg.signal].name)
            {
                continue;
            }
            if reg.ce.as_ref().map(|s| s.is_zero()).unwrap_or(false) {
                continue;
            }
            let co_clk = units[b_uid].clk.clone().unwrap();
            let co_ce = reg.ce.as_ref().and_then(|s| s.cubes.first().copied());
            if reg.ce.is_some()
                && !matches!(co_clk, ClockSource::CandidateGlobal { guaranteed: true, .. })
            {
                continue;
            }
            if reg.ce.as_ref().map(|s| s.cubes.len() > 1).unwrap_or(false) {
                continue;
            }
            let min_d = crate::opt::minimize_sop(&reg.data);
            if min_d.cubes.len() != 1 {
                continue;
            }
            let d_cube = min_d.cubes[0];
            let co_ar = units[b_uid].ar.clone();
            let sig_id = reg.signal;

            let needs_pt3_for_ar = match &co_ar {
                ClearSource::None => false,
                ClearSource::CandidateGlobal { guaranteed, .. } => !*guaranteed,
                ClearSource::ProductTerm(_) => true,
            };
            let needs_pt4_for_clk = co_ce.is_some()
                || match &co_clk {
                    ClockSource::CandidateGlobal { guaranteed, .. } => !*guaranteed,
                    ClockSource::ProductTerm(_) => true,
                };

            // Find a combinational output unit with `xor_invert_on == true`, no `xor_pt2_cube`,
            // no `fb_signal`, no `copacked_reg`, and room in its local sum slots after reserving PT2/PT3/PT4
            for host in &mut units {
                if host.output_idx.is_none()
                    || host.primary_reg_idx.is_some()
                    || host.copacked_reg.is_some()
                    || host.fb_signal.is_some()
                    || host.borrowed_flbs > 0
                    || matches!(host.oe, OeSource::Disabled)
                {
                    continue;
                }
                if !host.cone.xor_invert_on || host.cone.xor_pt2_cube.is_some() {
                    continue;
                }
                // Check how many local sum slots remain on host after co-packing (matching `guaranteed_local_sum_slots()`)
                let mut avail_slots = 4usize; // PT1, PT3, PT4, PT5 (PT2 used by d_pt2_cube)
                if needs_pt3_for_ar {
                    avail_slots -= 1; // PT3
                }
                if needs_pt4_for_clk {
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
