//! Bit-parallel Boolean SOP minimizer (ESPRESSO-style expand/irredundant + unate tautology)
//! and ATF15xx-specific macrocell synthesis (polarity, 4-way D/T register encoding, PT2-XOR).

use std::collections::BTreeMap;

use crate::ir::{CpldIr, Cube, IrNode, IrRegister, MAX_SIGNALS, SignalKind, Sop, StorageKind, VarMask};

const MAX_SOP_WORK_BUDGET: usize = 32_768;
pub(crate) const MAX_SOP_CUBE_CAP: usize = 4_096;
const MAX_TAUTOLOGY_BUDGET: usize = 16_384;

/// Logical OR of two SOP covers with single-cube containment cleanup.
pub fn or_sop(a: &Sop, b: &Sop) -> Sop {
    let mut cubes = Vec::with_capacity(a.cubes.len().saturating_add(b.cubes.len()));
    cubes.extend_from_slice(&a.cubes);
    cubes.extend_from_slice(&b.cubes);
    Sop {
        cubes: absorb_cubes(cubes),
    }
}

/// Bounded logical OR of two SOP covers enforcing `MAX_SOP_CUBE_CAP`.
pub fn try_or_sop(a: &Sop, b: &Sop) -> Result<Sop, String> {
    if a.cubes.len() > MAX_SOP_CUBE_CAP {
        return Err(format!(
            "SOP disjunction exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
            a.cubes.len()
        ));
    }
    if b.cubes.len() > MAX_SOP_CUBE_CAP {
        return Err(format!(
            "SOP disjunction exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
            b.cubes.len()
        ));
    }
    let res = or_sop(a, b);
    if res.cubes.len() > MAX_SOP_CUBE_CAP {
        return Err(format!(
            "SOP disjunction exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
            res.cubes.len()
        ));
    }
    Ok(res)
}

/// Bounded logical AND of two SOP covers via pairwise cube intersection + containment cleanup.
pub fn try_and_sop(a: &Sop, b: &Sop) -> Result<Sop, String> {
    if a.is_zero() || b.is_zero() {
        return Ok(Sop::zero());
    }
    if a.is_one() {
        return Ok(b.clone());
    }
    if b.is_one() {
        return Ok(a.clone());
    }
    let prod_cap = a
        .cubes
        .len()
        .checked_mul(b.cubes.len())
        .ok_or_else(|| "SOP conjunction size overflow".to_string())?;
    if prod_cap > MAX_SOP_WORK_BUDGET {
        return Err(format!(
            "SOP conjunction exceeded work budget ({} * {} > {MAX_SOP_WORK_BUDGET})",
            a.cubes.len(),
            b.cubes.len()
        ));
    }
    let mut cubes = Vec::with_capacity(prod_cap.min(MAX_SOP_CUBE_CAP * 2));
    for ca in &a.cubes {
        for cb in &b.cubes {
            if let Some(prod) = ca.intersect(cb) {
                cubes.push(prod);
                if cubes.len() > MAX_SOP_CUBE_CAP * 4 {
                    cubes = absorb_cubes(cubes);
                    if cubes.len() > MAX_SOP_CUBE_CAP {
                        return Err(format!(
                            "SOP conjunction exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                            cubes.len()
                        ));
                    }
                }
            }
        }
    }
    let absorbed = absorb_cubes(cubes);
    if absorbed.len() > MAX_SOP_CUBE_CAP {
        return Err(format!(
            "SOP conjunction exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
            absorbed.len()
        ));
    }
    if absorbed.len() > 24 {
        Ok(minimize_sop(&Sop { cubes: absorbed }))
    } else {
        Ok(Sop { cubes: absorbed })
    }
}

/// Logical AND of two SOP covers via pairwise cube intersection + containment cleanup.
pub fn and_sop(a: &Sop, b: &Sop) -> Sop {
    try_and_sop(a, b).expect("and_sop exceeded cube/work budget")
}

/// Bounded logical XOR of two SOP covers (`A ^ B = (A & ~B) | (~A & B)`).
pub fn try_xor_sop(a: &Sop, b: &Sop) -> Result<Sop, String> {
    let na = try_complement_sop(a)?;
    let nb = try_complement_sop(b)?;
    let t1 = try_and_sop(a, &nb)?;
    let t2 = try_and_sop(&na, b)?;
    Ok(minimize_sop(&try_or_sop(&t1, &t2)?))
}

/// Logical XOR of two SOP covers (`A ^ B = (A & ~B) | (~A & B)`).
pub fn xor_sop(a: &Sop, b: &Sop) -> Sop {
    try_xor_sop(a, b).expect("xor_sop exceeded cube/work budget")
}

/// Cofactor of `cubes` with respect to `cond` (`F |_{cond = 1}`).
pub fn cofactor_cubes(cubes: &[Cube], cond: Cube) -> Vec<Cube> {
    let mut out = Vec::with_capacity(cubes.len());
    for c in cubes {
        if !(c.pos & cond.neg).is_empty() || !(c.neg & cond.pos).is_empty() {
            continue;
        }
        let stripped = Cube {
            pos: c.pos & !cond.pos,
            neg: c.neg & !cond.neg,
        };
        if stripped.is_tautology() {
            return vec![Cube::tautology()];
        }
        out.push(stripped);
    }
    out
}

/// Exact unate-recursive Shannon tautology test (`F == 1` for all assignments),
/// conservatively returning `false` if the recursion work budget is exhausted.
pub fn is_tautology(cubes: &[Cube]) -> bool {
    let mut budget = MAX_TAUTOLOGY_BUDGET;
    is_tautology_bounded(cubes, &mut budget)
}

fn is_tautology_bounded(cubes: &[Cube], budget: &mut usize) -> bool {
    if *budget == 0 {
        return false;
    }
    *budget -= 1;
    if cubes.is_empty() {
        return false;
    }
    let mut all_pos = VarMask::ZERO;
    let mut all_neg = VarMask::ZERO;
    for c in cubes {
        if c.is_contradiction() {
            continue;
        }
        if c.is_tautology() {
            return true;
        }
        all_pos |= c.pos;
        all_neg |= c.neg;
    }
    if all_pos.is_empty() && all_neg.is_empty() {
        return false;
    }

    // Unate fast-reject: if no variable appears in both polarities and no cube is empty,
    // assigning 0 to every pos-only variable and 1 to every neg-only variable falsifies all cubes.
    let binate = all_pos & all_neg;
    if binate.is_empty() {
        return false;
    }

    // Unit-cube propagation: if any cube has a single literal `l`, F == 1 iff F|_{~l} == 1.
    for c in cubes {
        if c.literal_count() == 1 {
            let opp = Cube {
                pos: c.neg,
                neg: c.pos,
            };
            let reduced = cofactor_cubes(cubes, opp);
            return is_tautology_bounded(&reduced, budget);
        }
    }

    // Pick the most frequent binate variable for balanced Shannon splitting
    let split_var = pick_best_binate_var(cubes, binate);
    let pos_cond = Cube::tautology().with_lit(split_var, true);
    let neg_cond = Cube::tautology().with_lit(split_var, false);

    let f_pos = cofactor_cubes(cubes, pos_cond);
    if !is_tautology_bounded(&f_pos, budget) {
        return false;
    }
    let f_neg = cofactor_cubes(cubes, neg_cond);
    is_tautology_bounded(&f_neg, budget)
}

fn pick_best_binate_var(cubes: &[Cube], mut mask: VarMask) -> usize {
    let mut best_var = mask.first_var().unwrap_or(0);
    let mut best_score = 0usize;
    while let Some(v) = mask.pop_first() {
        let bit = VarMask::bit(v);
        let mut p_cnt = 0usize;
        let mut n_cnt = 0usize;
        for c in cubes {
            if !(c.pos & bit).is_empty() {
                p_cnt += 1;
            } else if !(c.neg & bit).is_empty() {
                n_cnt += 1;
            }
        }
        // Prefer balanced high-frequency variables
        let score = (p_cnt + n_cnt) * 16 + p_cnt.min(n_cnt) * 32;
        if score > best_score {
            best_score = score;
            best_var = v;
        }
    }
    best_var
}

/// Bounded unate-recursive Shannon complementation (`~F` as a minimized/absorbed SOP).
pub fn try_complement_sop(sop: &Sop) -> Result<Sop, String> {
    let mut budget = MAX_SOP_WORK_BUDGET;
    Ok(Sop {
        cubes: complement_cubes_bounded(&sop.cubes, &mut budget)?,
    })
}

/// Unate-recursive Shannon complementation (`~F` as a minimized/absorbed SOP).
pub fn complement_sop(sop: &Sop) -> Sop {
    try_complement_sop(sop).expect("complement_sop exceeded cube/work budget")
}

fn complement_cubes_bounded(cubes: &[Cube], budget: &mut usize) -> Result<Vec<Cube>, String> {
    if *budget == 0 {
        return Err("SOP complementation exceeded recursion/work budget".to_string());
    }
    *budget -= 1;
    let cleaned = absorb_cubes(cubes.to_vec());
    if cleaned.is_empty() {
        return Ok(vec![Cube::tautology()]);
    }
    if cleaned.iter().any(|c| c.is_tautology()) {
        return Ok(Vec::new());
    }
    if cleaned.len() == 1 {
        // De Morgan on single cube: ~(l1 & l2 & ...) = ~l1 | ~l2 | ...
        let c = cleaned[0];
        let mut out = Vec::with_capacity(c.literal_count() as usize);
        let mut pm = c.pos;
        while let Some(v) = pm.pop_first() {
            out.push(Cube::tautology().with_lit(v, false));
        }
        let mut nm = c.neg;
        while let Some(v) = nm.pop_first() {
            out.push(Cube::tautology().with_lit(v, true));
        }
        return Ok(out);
    }

    let mut all_pos = VarMask::ZERO;
    let mut all_neg = VarMask::ZERO;
    for c in &cleaned {
        all_pos |= c.pos;
        all_neg |= c.neg;
    }
    let binate = all_pos & all_neg;
    let split_var = if !binate.is_empty() {
        pick_best_binate_var(&cleaned, binate)
    } else {
        pick_best_binate_var(&cleaned, all_pos | all_neg)
    };

    let f_pos = cofactor_cubes(&cleaned, Cube::tautology().with_lit(split_var, true));
    let f_neg = cofactor_cubes(&cleaned, Cube::tautology().with_lit(split_var, false));

    let comp_pos = complement_cubes_bounded(&f_pos, budget)?;
    let comp_neg = complement_cubes_bounded(&f_neg, budget)?;

    if comp_pos.len().saturating_add(comp_neg.len()) > MAX_SOP_CUBE_CAP * 2 {
        return Err(format!(
            "SOP complementation exceeded cube limit ({} > {})",
            comp_pos.len().saturating_add(comp_neg.len()),
            MAX_SOP_CUBE_CAP * 2
        ));
    }

    let mut merged = Vec::with_capacity(comp_pos.len() + comp_neg.len());
    for c in comp_pos {
        merged.push(c.with_lit(split_var, true));
    }
    for c in comp_neg {
        merged.push(c.with_lit(split_var, false));
    }
    let out = absorb_and_merge_d1(merged);
    if out.len() > MAX_SOP_CUBE_CAP {
        return Err(format!(
            "SOP complementation exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
            out.len()
        ));
    }
    Ok(out)
}

/// Remove contradictions, duplicates, and cubes covered by smaller cubes (Single-Cube Containment).
pub fn absorb_cubes(mut cubes: Vec<Cube>) -> Vec<Cube> {
    cubes.retain(|c| !c.is_contradiction());
    if cubes.iter().any(|c| c.is_tautology()) {
        return vec![Cube::tautology()];
    }
    cubes.sort_by_key(|c| (c.literal_count(), c.pos, c.neg));
    cubes.dedup();

    let mut kept: Vec<Cube> = Vec::with_capacity(cubes.len());
    'outer: for c in cubes {
        for k in &kept {
            if k.covers(&c) {
                continue 'outer;
            }
        }
        kept.push(c);
    }
    kept
}

fn absorb_and_merge_d1(cubes: Vec<Cube>) -> Vec<Cube> {
    let mut cur = absorb_cubes(cubes);
    if cur.len() > 256 {
        return cur;
    }
    loop {
        if cur.len() > 256 {
            break;
        }
        let mut additions = Vec::new();
        for i in 0..cur.len() {
            for j in (i + 1)..cur.len() {
                if let Some(m) = cur[i].merge_distance_one(&cur[j]) {
                    additions.push(m);
                }
            }
        }
        if additions.is_empty() {
            break;
        }
        let prev_len = cur.len();
        let prev_lits: u32 = cur.iter().map(|c| c.literal_count()).sum();
        cur.extend(additions);
        cur = absorb_cubes(cur);
        let new_lits: u32 = cur.iter().map(|c| c.literal_count()).sum();
        if cur.len() == prev_len && new_lits == prev_lits {
            break;
        }
    }
    cur
}

/// ESPRESSO-style two-level SOP minimizer:
/// 1. Distance-1 merging & single-cube containment
/// 2. Exact Prime `EXPAND` via unate-recursive Shannon tautology tests
/// 3. Exact `IRREDUNDANT` cover pruning
pub fn minimize_sop(sop: &Sop) -> Sop {
    let mut cubes = absorb_and_merge_d1(sop.cubes.clone());
    if cubes.len() <= 1 || cubes.len() > 72 {
        return Sop { cubes };
    }

    let ref_cover = cubes.clone();

    // EXPAND: raise each cube to a prime implicant by greedily dropping literals
    cubes.sort_by_key(|c| c.literal_count());
    for i in 0..cubes.len() {
        let mut c = cubes[i];
        let mut vars = c.used_vars_mask();
        while let Some(v) = vars.pop_first() {
            let bit = VarMask::bit(v);
            let candidate = Cube {
                pos: c.pos & !bit,
                neg: c.neg & !bit,
            };
            if is_tautology(&cofactor_cubes(&ref_cover, candidate)) {
                c = candidate;
            }
        }
        cubes[i] = c;
    }

    cubes = absorb_cubes(cubes);
    if cubes.len() <= 1 {
        return Sop { cubes };
    }

    // IRREDUNDANT: remove any prime cube implied by the union of the remaining cubes
    cubes.sort_by(|a, b| b.literal_count().cmp(&a.literal_count()));
    let mut surviving: Vec<Cube> = cubes;
    let mut idx = 0;
    while idx < surviving.len() {
        let test_cube = surviving[idx];
        let mut others = Vec::with_capacity(surviving.len() - 1);
        for (j, &other) in surviving.iter().enumerate() {
            if j != idx {
                others.push(other);
            }
        }
        if is_tautology(&cofactor_cubes(&others, test_cube)) {
            surviving = others;
        } else {
            idx += 1;
        }
    }

    surviving.sort_by_key(|c| (c.literal_count(), c.pos, c.neg));
    Sop { cubes: surviving }
}

/// Hardware-mapped realization of a Boolean cone onto ATF15xx macrocell sum + XOR logic.
#[derive(Debug, Clone)]
pub struct ConeRealization {
    /// Cubes summed in the macrocell OR plane (+ upstream cascade if > local slots).
    pub sum_cubes: Vec<Cube>,
    /// Optional single cube routed onto `PT2` with `pt2_mux = "xor"` (`XT = sum ^ pt2`).
    pub xor_pt2_cube: Option<Cube>,
    /// True if `xor_b_mux = "ff_qn"` (T-FF mode: `XT = sum ^ Q` or `(~sum) ^ Q`).
    pub use_tff: bool,
    /// Value of `xor_invert` (`true` = `"on"`, `false` = `"off"`).
    pub xor_invert_on: bool,
}

impl ConeRealization {
    pub fn total_pterms(&self) -> usize {
        self.sum_cubes.len() + usize::from(self.xor_pt2_cube.is_some())
    }

    pub fn used_vars_mask(&self) -> VarMask {
        let mut m = self
            .sum_cubes
            .iter()
            .fold(VarMask::ZERO, |acc, c| acc | c.used_vars_mask());
        if let Some(c) = self.xor_pt2_cube {
            m |= c.used_vars_mask();
        }
        m
    }
}

/// Select the minimum-product-term hardware realization for a combinational function `target`,
/// optionally constraining `xor_invert_on` (required when a register has an explicit power-on init).
pub fn try_synthesize_comb_cone_filtered(
    target: &Sop,
    req_xor_invert_on: Option<bool>,
) -> Result<ConeRealization, String> {
    let min_pos = minimize_sop(target);

    // Baseline 1: Active-high (`xor_invert = on`: `XT = !(sum ^ 1) = sum`)
    let cand_pos = ConeRealization {
        sum_cubes: min_pos.cubes.clone(),
        xor_pt2_cube: None,
        use_tff: false,
        xor_invert_on: true,
    };

    if req_xor_invert_on == Some(true) {
        return Ok(cand_pos);
    }

    let is_better = |cand: &ConeRealization, cur: &ConeRealization| -> bool {
        let c_pt = cand.total_pterms();
        let b_pt = cur.total_pterms();
        if c_pt != b_pt {
            return c_pt < b_pt;
        }
        let c_vars = cand.used_vars_mask().count_ones();
        let b_vars = cur.used_vars_mask().count_ones();
        if c_vars != b_vars {
            return c_vars < b_vars;
        }
        cand.xor_invert_on && !cur.xor_invert_on
    };

    let min_neg_opt = match req_xor_invert_on {
        Some(false) => Some(minimize_sop(&try_complement_sop(&min_pos)?)),
        None => try_complement_sop(&min_pos).ok().map(|s| minimize_sop(&s)),
        Some(true) => unreachable!(),
    };

    let mut best = match &min_neg_opt {
        Some(min_neg) if req_xor_invert_on == Some(false) => ConeRealization {
            sum_cubes: min_neg.cubes.clone(),
            xor_pt2_cube: None,
            use_tff: false,
            xor_invert_on: false,
        },
        _ => cand_pos,
    };

    if let Some(ref min_neg) = min_neg_opt {
        if req_xor_invert_on.is_none() {
            // Baseline 2: Active-low (`xor_invert = off`: `XT = (sum ^ 1) = !sum`)
            let cand_neg = ConeRealization {
                sum_cubes: min_neg.cubes.clone(),
                xor_pt2_cube: None,
                use_tff: false,
                xor_invert_on: false,
            };
            if is_better(&cand_neg, &best) {
                best = cand_neg;
            }
        }

        // Candidate 3: Hardware PT2-XOR bi-decomposition (`XT = sum ^ pt2`, `xor_invert = off`, `pt2_mux = xor`)
        if best.total_pterms() >= 2 && best.used_vars_mask().count_ones() <= 16 {
            let mut candidate_pt2s: Vec<Cube> = Vec::new();
            let mut vm = best.used_vars_mask();
            while let Some(v) = vm.pop_first() {
                candidate_pt2s.push(Cube::tautology().with_lit(v, true));
                candidate_pt2s.push(Cube::tautology().with_lit(v, false));
            }
            for c in min_pos.cubes.iter().take(6) {
                candidate_pt2s.push(*c);
            }
            for c in min_neg.cubes.iter().take(6) {
                candidate_pt2s.push(*c);
            }
            candidate_pt2s.sort();
            candidate_pt2s.dedup();

            for m_cube in candidate_pt2s {
                if m_cube.is_tautology() {
                    continue;
                }
                let m_sop = Sop {
                    cubes: vec![m_cube],
                };
                if let Ok(rem) = try_xor_sop(&min_pos, &m_sop) {
                    let cand_xor = ConeRealization {
                        sum_cubes: rem.cubes,
                        xor_pt2_cube: Some(m_cube),
                        use_tff: false,
                        xor_invert_on: false,
                    };
                    if is_better(&cand_xor, &best) {
                        best = cand_xor;
                    }
                }
            }
        }
    }

    Ok(best)
}

/// Select the minimum-product-term hardware realization for a combinational function `target`,
/// optionally constraining `xor_invert_on`.
pub fn synthesize_comb_cone_filtered(
    target: &Sop,
    req_xor_invert_on: Option<bool>,
) -> ConeRealization {
    try_synthesize_comb_cone_filtered(target, req_xor_invert_on)
        .expect("synthesize_comb_cone_filtered exceeded cube/work budget")
}

/// Select the minimum-product-term hardware realization for a combinational function `target`.
pub fn synthesize_comb_cone(target: &Sop) -> ConeRealization {
    synthesize_comb_cone_filtered(target, None)
}

/// Select the minimum-product-term hardware realization for a sequential element
/// (`D`, `~D`, `T`, `~T`, or `D_sum ^ PT2`), honoring `required_init` (`xor_invert = "on"`
/// iff `reset = "GND"` / power-up `0`; `xor_invert = "off"` iff `reset = "VCC"` / power-up `1`).
pub fn try_synthesize_reg_cone(
    kind: StorageKind,
    reg_sig: usize,
    data: &Sop,
    required_init: Option<bool>,
) -> Result<ConeRealization, String> {
    let q_sop = Sop::var(reg_sig, true);
    // Normalize to effective next-state D(Q, X)
    let d_eff = match kind {
        StorageKind::Dff | StorageKind::Latch => minimize_sop(data),
        StorageKind::Tff => try_xor_sop(data, &q_sop)?,
    };

    let req_xor_invert_on = required_init.map(|init_val| !init_val);
    let mut best = try_synthesize_comb_cone_filtered(&d_eff, req_xor_invert_on)?;

    // Latches cannot use T-FF feedback (`ff_qn` through transparent latch oscillates!)
    if kind != StorageKind::Latch {
        if let Ok(t_pos) = try_xor_sop(&d_eff, &q_sop) {
            if req_xor_invert_on != Some(false) {
                // Test T-FF active-high (`xor_b_mux = ff_qn, xor_invert = on`: `XT = sum ^ Q == D_eff`)
                let cand_t_pos = ConeRealization {
                    sum_cubes: t_pos.cubes.clone(),
                    xor_pt2_cube: None,
                    use_tff: true,
                    xor_invert_on: true,
                };
                if cand_t_pos.total_pterms() < best.total_pterms()
                    || (cand_t_pos.total_pterms() == best.total_pterms()
                        && cand_t_pos.used_vars_mask().count_ones()
                            < best.used_vars_mask().count_ones())
                {
                    best = cand_t_pos;
                }
            }

            if req_xor_invert_on != Some(true) {
                // Test T-FF active-low (`xor_b_mux = ff_qn, xor_invert = off`: `XT = (~sum) ^ Q == D_eff`)
                if let Ok(raw_t_neg) = try_complement_sop(&t_pos) {
                    let t_neg = minimize_sop(&raw_t_neg);
                    let cand_t_neg = ConeRealization {
                        sum_cubes: t_neg.cubes,
                        xor_pt2_cube: None,
                        use_tff: true,
                        xor_invert_on: false,
                    };
                    if cand_t_neg.total_pterms() < best.total_pterms()
                        || (cand_t_neg.total_pterms() == best.total_pterms()
                            && cand_t_neg.used_vars_mask().count_ones()
                                < best.used_vars_mask().count_ones())
                    {
                        best = cand_t_neg;
                    }
                }
            }
        }
    }

    Ok(best)
}

/// Select the minimum-product-term hardware realization for a sequential element.
pub fn synthesize_reg_cone(
    kind: StorageKind,
    reg_sig: usize,
    data: &Sop,
    required_init: Option<bool>,
) -> ConeRealization {
    try_synthesize_reg_cone(kind, reg_sig, data, required_init)
        .expect("synthesize_reg_cone exceeded cube/work budget")
}

fn try_substitute_var_in_sop(
    sop: &Sop,
    var: usize,
    replacement: &Sop,
    neg_replacement: &Sop,
) -> Result<Sop, String> {
    let bit = VarMask::bit(var);
    if (sop.used_vars_mask() & bit).is_empty() {
        return Ok(sop.clone());
    }
    let mut cubes: Vec<Cube> = Vec::new();
    for c in &sop.cubes {
        if !(c.pos & bit).is_empty() {
            let rest = Sop {
                cubes: vec![Cube {
                    pos: c.pos & !bit,
                    neg: c.neg,
                }],
            };
            cubes.extend(try_and_sop(&rest, replacement)?.cubes);
        } else if !(c.neg & bit).is_empty() {
            let rest = Sop {
                cubes: vec![Cube {
                    pos: c.pos,
                    neg: c.neg & !bit,
                }],
            };
            cubes.extend(try_and_sop(&rest, neg_replacement)?.cubes);
        } else {
            cubes.push(*c);
        }
        if cubes.len() > MAX_SOP_CUBE_CAP * 4 {
            cubes = absorb_cubes(cubes);
            if cubes.len() > MAX_SOP_CUBE_CAP {
                return Err("SOP substitution exceeded cube limit".to_string());
            }
        }
    }
    cubes = absorb_cubes(cubes);
    if cubes.len() > MAX_SOP_CUBE_CAP {
        return Err("SOP substitution exceeded cube limit".to_string());
    }
    Ok(minimize_sop(&Sop { cubes }))
}

fn substitute_var_in_sop(sop: &Sop, var: usize, replacement: &Sop, neg_replacement: &Sop) -> Sop {
    try_substitute_var_in_sop(sop, var, replacement, neg_replacement)
        .expect("substitute_var_in_sop exceeded cube/work budget")
}

fn fold_zero_ce(reg: &mut IrRegister) -> Result<(), String> {
    if reg.ce.as_ref().map(|c| c.is_zero()).unwrap_or(false) {
        if reg.kind == StorageKind::Latch {
            return Err("transparent latch with constant-0 enable is not supported".to_string());
        }
        reg.data = match reg.kind {
            StorageKind::Tff => Sop::zero(),
            StorageKind::Dff => Sop::var(reg.signal, true),
            StorageKind::Latch => unreachable!(),
        };
        reg.ce = None;
        reg.fast_input_pad = None;
    }
    Ok(())
}

/// Optimize `CpldIr` in-place:
/// 1. Minimize all combinational, control, and sequential SOP cones.
/// 2. Collapse small intermediate `CombNode`s into consumers when doing so keeps consumers `<= 5` PTs
///    (eliminating buried macrocell feedback delay `tLAD` and saving macrocells + UIM switches).
/// 3. Legalize multi-cube `CE` / `AR` / `AP` / `OE` control cones into 1-cube forms (folding complex
///    `CE` into `D` or allocating auxiliary buried nodes for multi-cube `AR`/`AP`/`OE`).
pub fn optimize_ir(ir: &mut CpldIr) -> Result<(), String> {
    optimize_ir_with_init(ir, None)
}

pub fn optimize_ir_with_init(
    ir: &mut CpldIr,
    power_up_reset: Option<bool>,
) -> Result<(), String> {
    for node in &mut ir.nodes {
        node.expr = minimize_sop(&node.expr);
    }
    for reg in &mut ir.registers {
        reg.data = minimize_sop(&reg.data);
        reg.clk = minimize_sop(&reg.clk);
        if let Some(ref mut ce) = reg.ce {
            *ce = minimize_sop(ce);
            if ce.is_one() {
                reg.ce = None;
            }
        }
        fold_zero_ce(reg)?;
        if let Some(ref mut ar) = reg.ar {
            *ar = minimize_sop(ar);
            if ar.is_zero() {
                reg.ar = None;
            }
        }
        if let Some(ref mut ap) = reg.ap {
            *ap = minimize_sop(ap);
            if ap.is_zero() {
                reg.ap = None;
            }
        }
    }
    for out in &mut ir.outputs {
        out.data = minimize_sop(&out.data);
        if let Some(ref mut oe) = out.oe {
            *oe = minimize_sop(oe);
            if oe.is_one() {
                out.oe = None;
            }
        }
    }

    let comb_mc_cost = |sop: &Sop, base_slots: usize| -> usize {
        let real = synthesize_comb_cone(sop);
        let slots = base_slots.saturating_sub(usize::from(real.xor_pt2_cube.is_some()));
        let n = real.sum_cubes.len();
        if n <= slots {
            1
        } else {
            1 + (n - slots).div_ceil(5)
        }
    };
    let reg_mc_cost = |reg: &IrRegister, d_sop: &Sop, ce_opt: &Option<Sop>| -> Result<usize, String> {
        let (eff_d, has_pt_ce) = match ce_opt {
            None => (d_sop.clone(), false),
            Some(ce_s) if ce_s.is_zero() => (
                match reg.kind {
                    StorageKind::Tff => Sop::zero(),
                    StorageKind::Dff | StorageKind::Latch => Sop::var(reg.signal, true),
                },
                false,
            ),
            Some(ce_s) if ce_s.is_one() => (d_sop.clone(), false),
            Some(ce_s) if ce_s.cubes.len() <= 1 => (d_sop.clone(), true),
            Some(ce_s) => {
                let folded = match reg.kind {
                    StorageKind::Tff => minimize_sop(&try_and_sop(ce_s, d_sop)?),
                    StorageKind::Dff | StorageKind::Latch => {
                        let q = Sop::var(reg.signal, true);
                        let nce = try_complement_sop(ce_s)?;
                        minimize_sop(&try_or_sop(
                            &try_and_sop(ce_s, d_sop)?,
                            &try_and_sop(&nce, &q)?,
                        )?)
                    }
                };
                (folded, false)
            }
        };
        let real = try_synthesize_reg_cone(reg.kind, reg.signal, &eff_d, reg.init.or(power_up_reset))?;
        let mut slots = 5usize;
        if real.xor_pt2_cube.is_some() {
            slots = slots.saturating_sub(1);
        }
        if has_pt_ce || reg.clk.cubes.first().map(|c| c.literal_count() > 1).unwrap_or(false) {
            slots = slots.saturating_sub(1);
        }
        if reg.ap.is_some() {
            slots = slots.saturating_sub(1);
        }
        let n = real.sum_cubes.len();
        Ok(if n <= slots {
            1
        } else {
            1 + (n - slots).div_ceil(5)
        })
    };

    // Fixed-point ΔMC <= 0 node-collapsing + dead-node elimination!
    // Collapses any non-recursive intermediate `CombNode` whenever eliminating it keeps total
    // macrocell demand `<=` current macrocell demand (strictly reducing UIM fan-in and tLAD levels).
    loop {
        let mut changed = false;

        // 1. Common Subexpression Elimination (CSE) across IrNodes with identical (or complementary) SOP covers
        let mut canonical_nodes: BTreeMap<Vec<Cube>, (usize, bool)> = BTreeMap::new();
        let mut idx_cse = 0;
        while idx_cse < ir.nodes.len() {
            let sig = ir.nodes[idx_cse].signal;
            ir.nodes[idx_cse].expr = minimize_sop(&ir.nodes[idx_cse].expr);
            let cubes = ir.nodes[idx_cse].expr.cubes.clone();
            let neg_cubes_opt = try_complement_sop(&ir.nodes[idx_cse].expr)
                .ok()
                .map(|s| minimize_sop(&s).cubes);

            let replacement_opt = if let Some(&(canon_sig, pol)) = canonical_nodes.get(&cubes) {
                Some((canon_sig, pol))
            } else if let Some(ref neg_cubes) = neg_cubes_opt {
                canonical_nodes
                    .get(neg_cubes)
                    .map(|&(canon_sig, pol)| (canon_sig, !pol))
            } else {
                None
            };

            if let Some((canon_sig, pol)) = replacement_opt {
                let rep_pos = Sop::var(canon_sig, pol);
                let rep_neg = Sop::var(canon_sig, !pol);
                let bit = VarMask::bit(sig);
                let mut cse_ok = true;
                for (j, other) in ir.nodes.iter().enumerate() {
                    if j != idx_cse
                        && !(other.expr.used_vars_mask() & bit).is_empty()
                        && try_substitute_var_in_sop(&other.expr, sig, &rep_pos, &rep_neg).is_err()
                    {
                        cse_ok = false;
                        break;
                    }
                }
                if cse_ok {
                    for reg in &ir.registers {
                        if (!(reg.data.used_vars_mask() & bit).is_empty()
                            && try_substitute_var_in_sop(&reg.data, sig, &rep_pos, &rep_neg).is_err())
                            || (!(reg.clk.used_vars_mask() & bit).is_empty()
                                && try_substitute_var_in_sop(&reg.clk, sig, &rep_pos, &rep_neg).is_err())
                            || reg.ce.as_ref().map(|s| !(s.used_vars_mask() & bit).is_empty() && try_substitute_var_in_sop(s, sig, &rep_pos, &rep_neg).is_err()).unwrap_or(false)
                            || reg.ar.as_ref().map(|s| !(s.used_vars_mask() & bit).is_empty() && try_substitute_var_in_sop(s, sig, &rep_pos, &rep_neg).is_err()).unwrap_or(false)
                            || reg.ap.as_ref().map(|s| !(s.used_vars_mask() & bit).is_empty() && try_substitute_var_in_sop(s, sig, &rep_pos, &rep_neg).is_err()).unwrap_or(false)
                        {
                            cse_ok = false;
                            break;
                        }
                    }
                }
                if cse_ok {
                    for out in &ir.outputs {
                        if (out.direct_reg.is_none()
                            && !(out.data.used_vars_mask() & bit).is_empty()
                            && try_substitute_var_in_sop(&out.data, sig, &rep_pos, &rep_neg).is_err())
                            || out.oe.as_ref().map(|s| !(s.used_vars_mask() & bit).is_empty() && try_substitute_var_in_sop(s, sig, &rep_pos, &rep_neg).is_err()).unwrap_or(false)
                        {
                            cse_ok = false;
                            break;
                        }
                    }
                }
                if !cse_ok {
                    canonical_nodes.insert(cubes, (sig, true));
                    idx_cse += 1;
                    continue;
                }
                for (j, other) in ir.nodes.iter_mut().enumerate() {
                    if j != idx_cse && !(other.expr.used_vars_mask() & bit).is_empty() {
                        other.expr = substitute_var_in_sop(&other.expr, sig, &rep_pos, &rep_neg);
                    }
                }
                for reg in &mut ir.registers {
                    reg.data = substitute_var_in_sop(&reg.data, sig, &rep_pos, &rep_neg);
                    reg.clk = substitute_var_in_sop(&reg.clk, sig, &rep_pos, &rep_neg);
                    if let Some(ref mut ce) = reg.ce {
                        *ce = substitute_var_in_sop(ce, sig, &rep_pos, &rep_neg);
                    }
                    if let Some(ref mut ar) = reg.ar {
                        *ar = substitute_var_in_sop(ar, sig, &rep_pos, &rep_neg);
                    }
                    if let Some(ref mut ap) = reg.ap {
                        *ap = substitute_var_in_sop(ap, sig, &rep_pos, &rep_neg);
                    }
                }
                for out in &mut ir.outputs {
                    if out.direct_reg.is_none() {
                        out.data = substitute_var_in_sop(&out.data, sig, &rep_pos, &rep_neg);
                    }
                    if let Some(ref mut oe) = out.oe {
                        *oe = substitute_var_in_sop(oe, sig, &rep_pos, &rep_neg);
                    }
                }
                ir.nodes.remove(idx_cse);
                changed = true;
            } else {
                canonical_nodes.insert(cubes, (sig, true));
                idx_cse += 1;
            }
        }

        // 2. Sweep dead IrNodes not referenced by any other node, register, or output
        let mut live_mask = VarMask::ZERO;
        for n in &ir.nodes {
            live_mask |= n.expr.used_vars_mask();
        }
        for r in &ir.registers {
            live_mask |= r.data.used_vars_mask() | r.clk.used_vars_mask();
            if let Some(ref ce) = r.ce {
                live_mask |= ce.used_vars_mask();
            }
            if let Some(ref ar) = r.ar {
                live_mask |= ar.used_vars_mask();
            }
            if let Some(ref ap) = r.ap {
                live_mask |= ap.used_vars_mask();
            }
        }
        for o in &ir.outputs {
            live_mask |= o.data.used_vars_mask();
            if let Some(ref oe) = o.oe {
                live_mask |= oe.used_vars_mask();
            }
        }
        let before_len = ir.nodes.len();
        ir.nodes.retain(|n| live_mask.contains(n.signal));
        if ir.nodes.len() != before_len {
            changed = true;
        }

        // Recompute output-merged signals after CSE so renamed direct output nodes stay protected
        let output_direct_sigs: VarMask = ir
            .outputs
            .iter()
            .filter_map(|o| {
                if o.direct_reg.is_none()
                    && o.data.cubes.len() == 1
                    && o.data.cubes[0].literal_count() == 1
                    && o.data.cubes[0].neg.is_empty()
                {
                    Some(o.data.cubes[0].pos)
                } else {
                    None
                }
            })
            .fold(VarMask::ZERO, |a, b| a | b);

        let mut i = 0;
        while i < ir.nodes.len() {
            let sig = ir.nodes[i].signal;
            let bit = VarMask::bit(sig);
            // Do not collapse a node that is already merged 1:1 with a combinational output pin (`0` extra MC cost!)
            if !(output_direct_sigs & bit).is_empty() {
                i += 1;
                continue;
            }
            let expr = ir.nodes[i].expr.clone();
            if !(expr.used_vars_mask() & bit).is_empty() || expr.cubes.len() > 10 {
                i += 1;
                continue;
            }
            let Ok(neg_expr) = try_complement_sop(&expr) else {
                i += 1;
                continue;
            };
            if neg_expr.cubes.len() > 12 {
                i += 1;
                continue;
            }

            let mut mc_before = comb_mc_cost(&expr, 5);
            let mut mc_after = 0usize;
            let mut ok = true;

            for (j, other) in ir.nodes.iter().enumerate() {
                if j != i && !(other.expr.used_vars_mask() & bit).is_empty() {
                    mc_before += comb_mc_cost(&other.expr, 5);
                    let Ok(sub) = try_substitute_var_in_sop(&other.expr, sig, &expr, &neg_expr)
                    else {
                        ok = false;
                        break;
                    };
                    if sub.cubes.len() > 35 {
                        ok = false;
                        break;
                    }
                    mc_after += comb_mc_cost(&sub, 5);
                }
            }
            if ok {
                for reg in &ir.registers {
                    let touches_d = !(reg.data.used_vars_mask() & bit).is_empty();
                    let touches_ce = reg
                        .ce
                        .as_ref()
                        .map(|c| !(c.used_vars_mask() & bit).is_empty())
                        .unwrap_or(false);
                    if touches_d || touches_ce {
                        let Ok(b_cost) = reg_mc_cost(reg, &reg.data, &reg.ce) else {
                            ok = false;
                            break;
                        };
                        mc_before += b_cost;
                        let sub_d = if touches_d {
                            match try_substitute_var_in_sop(&reg.data, sig, &expr, &neg_expr) {
                                Ok(s) => s,
                                Err(_) => {
                                    ok = false;
                                    break;
                                }
                            }
                        } else {
                            reg.data.clone()
                        };
                        let sub_ce = match reg.ce.as_ref() {
                            Some(c) if touches_ce => {
                                match try_substitute_var_in_sop(c, sig, &expr, &neg_expr) {
                                    Ok(s) => Some(s),
                                    Err(_) => {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                            other => other.cloned(),
                        };
                        if sub_d.cubes.len() > 20 {
                            ok = false;
                            break;
                        }
                        let Ok(a_cost) = reg_mc_cost(reg, &sub_d, &sub_ce) else {
                            ok = false;
                            break;
                        };
                        mc_after += a_cost;
                    }
                    for ctrl in [&reg.clk]
                        .into_iter()
                        .chain(reg.ar.iter())
                        .chain(reg.ap.iter())
                    {
                        if !(ctrl.used_vars_mask() & bit).is_empty() {
                            let Ok(sub) = try_substitute_var_in_sop(ctrl, sig, &expr, &neg_expr)
                            else {
                                ok = false;
                                break;
                            };
                            if sub.cubes.len() > 1 {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        break;
                    }
                }
            }
            if ok {
                for out in &ir.outputs {
                    if out.direct_reg.is_none() && !(out.data.used_vars_mask() & bit).is_empty() {
                        let base_slots = if out.oe.is_some() { 4 } else { 5 };
                        mc_before += comb_mc_cost(&out.data, base_slots);
                        let Ok(sub) = try_substitute_var_in_sop(&out.data, sig, &expr, &neg_expr)
                        else {
                            ok = false;
                            break;
                        };
                        if sub.cubes.len() > 20 {
                            ok = false;
                            break;
                        }
                        mc_after += comb_mc_cost(&sub, base_slots);
                    }
                    if let Some(ref oe) = out.oe {
                        if !(oe.used_vars_mask() & bit).is_empty() {
                            let Ok(sub) = try_substitute_var_in_sop(oe, sig, &expr, &neg_expr)
                            else {
                                ok = false;
                                break;
                            };
                            if sub.cubes.len() > 1 {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        break;
                    }
                }
            }

            if ok && mc_after <= mc_before {
                for (j, other) in ir.nodes.iter_mut().enumerate() {
                    if j != i && !(other.expr.used_vars_mask() & bit).is_empty() {
                        other.expr = substitute_var_in_sop(&other.expr, sig, &expr, &neg_expr);
                    }
                }
                for reg in &mut ir.registers {
                    reg.data = substitute_var_in_sop(&reg.data, sig, &expr, &neg_expr);
                    reg.clk = substitute_var_in_sop(&reg.clk, sig, &expr, &neg_expr);
                    if let Some(ref mut ce) = reg.ce {
                        *ce = substitute_var_in_sop(ce, sig, &expr, &neg_expr);
                    }
                    if let Some(ref mut ar) = reg.ar {
                        *ar = substitute_var_in_sop(ar, sig, &expr, &neg_expr);
                    }
                    if let Some(ref mut ap) = reg.ap {
                        *ap = substitute_var_in_sop(ap, sig, &expr, &neg_expr);
                    }
                }
                for out in &mut ir.outputs {
                    if out.direct_reg.is_none() {
                        out.data = substitute_var_in_sop(&out.data, sig, &expr, &neg_expr);
                    }
                    if let Some(ref mut oe) = out.oe {
                        *oe = substitute_var_in_sop(oe, sig, &expr, &neg_expr);
                    }
                }
                ir.nodes.remove(i);
                changed = true;
            } else {
                i += 1;
            }
        }

        if !changed {
            break;
        }
    }

    // Collect dead CombNode signal IDs freed by CSE / node-collapsing so helper allocation reuses them
    // before growing toward MAX_SIGNALS.
    let mut live_ids = VarMask::ZERO;
    for n in &ir.nodes {
        live_ids.set(n.signal, true);
        live_ids |= n.expr.used_vars_mask();
    }
    for r in &ir.registers {
        live_ids.set(r.signal, true);
        live_ids |= r.data.used_vars_mask() | r.clk.used_vars_mask();
        if let Some(ref ce) = r.ce {
            live_ids |= ce.used_vars_mask();
        }
        if let Some(ref ar) = r.ar {
            live_ids |= ar.used_vars_mask();
        }
        if let Some(ref ap) = r.ap {
            live_ids |= ap.used_vars_mask();
        }
    }
    for o in &ir.outputs {
        live_ids |= o.data.used_vars_mask();
        if let Some(ref oe) = o.oe {
            live_ids |= oe.used_vars_mask();
        }
    }
    let mut free_comb_ids: Vec<usize> = ir
        .signals
        .iter()
        .filter(|s| s.kind == SignalKind::CombNode && !live_ids.contains(s.id))
        .map(|s| s.id)
        .rev()
        .collect();

    // Legalize multi-cube CE by folding into D/T; legalize multi-cube CLK/AR/AP/OE via shared helper CombNodes
    let mut helper_nodes: BTreeMap<Vec<Cube>, usize> = BTreeMap::new();
    let mut alloc_helper = |signals: &mut Vec<crate::ir::IrSignal>,
                            sig_map: &mut BTreeMap<String, usize>,
                            nodes: &mut Vec<IrNode>,
                            sop: &Sop,
                            prefix: &str|
     -> Result<Sop, String> {
        if let Some(&sig_id) = helper_nodes.get(&sop.cubes) {
            return Ok(Sop::var(sig_id, true));
        }
        let id = if let Some(reused) = free_comb_ids.pop() {
            let old_name = std::mem::take(&mut signals[reused].name);
            sig_map.remove(&old_name);
            let mut name = format!("${prefix}_{reused}");
            let mut k = 0usize;
            while sig_map.contains_key(&name) {
                name = format!("${prefix}_{reused}_{k}");
                k += 1;
            }
            signals[reused].name = name.clone();
            sig_map.insert(name, reused);
            reused
        } else {
            let new_id = signals.len();
            if new_id >= MAX_SIGNALS {
                return Err(format!("exceeded {MAX_SIGNALS} internal signal limit while factoring control terms"));
            }
            let mut name = format!("${prefix}_{new_id}");
            let mut k = 0usize;
            while sig_map.contains_key(&name) {
                name = format!("${prefix}_{new_id}_{k}");
                k += 1;
            }
            signals.push(crate::ir::IrSignal {
                id: new_id,
                name: name.clone(),
                kind: SignalKind::CombNode,
            });
            sig_map.insert(name, new_id);
            new_id
        };
        nodes.push(IrNode {
            signal: id,
            expr: sop.clone(),
        });
        helper_nodes.insert(sop.cubes.clone(), id);
        Ok(Sop::var(id, true))
    };

    for reg in &mut ir.registers {
        fold_zero_ce(reg)?;
        if let Some(ref ce) = reg.ce.clone() {
            if ce.is_one() {
                reg.ce = None;
            } else if ce.cubes.len() > 1 {
                // Legalize multi-cube CE: for Latch gate `clk' = clk & ce` (avoids unstable `D = Q`
                // transparent self-loop); for TFF `T' = CE & T`; for DFF `D' = (CE & D) | (~CE & Q)`.
                match reg.kind {
                    StorageKind::Latch => {
                        reg.clk = minimize_sop(&try_and_sop(&reg.clk, ce)?);
                    }
                    StorageKind::Tff => {
                        reg.data = minimize_sop(&try_and_sop(ce, &reg.data)?);
                    }
                    StorageKind::Dff => {
                        let q = Sop::var(reg.signal, true);
                        let nce = try_complement_sop(ce)?;
                        reg.data = minimize_sop(&try_or_sop(
                            &try_and_sop(ce, &reg.data)?,
                            &try_and_sop(&nce, &q)?,
                        )?);
                    }
                }
                reg.ce = None;
                reg.fast_input_pad = None;
            }
        }
        if reg.clk.cubes.len() > 1 {
            reg.clk = alloc_helper(
                &mut ir.signals,
                &mut ir.signal_by_name,
                &mut ir.nodes,
                &reg.clk,
                "clk",
            )?;
        }
        if let Some(ref ar) = reg.ar.clone() {
            if ar.is_zero() {
                reg.ar = None;
            } else if ar.cubes.len() > 1 {
                reg.ar = Some(alloc_helper(
                    &mut ir.signals,
                    &mut ir.signal_by_name,
                    &mut ir.nodes,
                    ar,
                    "ar",
                )?);
            }
        }
        if let Some(ref ap) = reg.ap.clone() {
            if ap.is_zero() {
                reg.ap = None;
            } else if ap.cubes.len() > 1 {
                reg.ap = Some(alloc_helper(
                    &mut ir.signals,
                    &mut ir.signal_by_name,
                    &mut ir.nodes,
                    ap,
                    "ap",
                )?);
            }
        }
    }

    for out in &mut ir.outputs {
        if let Some(ref oe) = out.oe.clone() {
            if oe.is_one() {
                out.oe = None;
            } else if oe.cubes.len() > 1 {
                out.oe = Some(alloc_helper(
                    &mut ir.signals,
                    &mut ir.signal_by_name,
                    &mut ir.nodes,
                    oe,
                    "oe",
                )?);
            }
        }
    }

    // Legalize wide cubes (>16 literals) and wide multi-cube SOPs (>22 variables) so no single
    // 16-MC Logic Block exceeds its physical 40-wire UIM fan-in limit.
    const MAX_CUBE_LITS: usize = 16;
    const MAX_SOP_VARS: usize = 22;
    const GROUP_TARGET_VARS: usize = 16;
    const MAX_SOP_CUBES: usize = 35;

    let mut wide_helper_sigs = VarMask::ZERO;
    let mut wide_prefixes: Vec<(Cube, usize)> = Vec::new();

    let factor_wide_cubes = |sop: &mut Sop,
                             wide_helper_sigs: &mut VarMask,
                             wide_prefixes: &mut Vec<(Cube, usize)>,
                             alloc: &mut dyn FnMut(&Sop, &str) -> Result<Sop, String>|
     -> Result<(), String> {
        let mut changed = false;
        for c in &mut sop.cubes {
            while (c.literal_count() as usize) > MAX_CUBE_LITS {
                // First reuse any previously allocated wide-AND prefix covered by `c`,
                // making reuse completely independent of signal ID ordering.
                let mut reused_any = false;
                for &(p_cube, p_id) in wide_prefixes.iter() {
                    if !c.pos.contains(p_id) && !c.neg.contains(p_id) && p_cube.covers(c) {
                        c.pos &= !p_cube.pos;
                        c.neg &= !p_cube.neg;
                        *c = c.with_lit(p_id, true);
                        changed = true;
                        reused_any = true;
                    }
                }
                if (c.literal_count() as usize) <= MAX_CUBE_LITS {
                    break;
                }
                if reused_any {
                    continue;
                }

                let mut lits: Vec<(usize, bool)> = Vec::with_capacity(c.literal_count() as usize);
                let mut pm = c.pos;
                while let Some(v) = pm.pop_first() {
                    lits.push((v, true));
                }
                let mut nm = c.neg;
                while let Some(v) = nm.pop_first() {
                    lits.push((v, false));
                }
                // Place existing wide-prefix helpers first, then lowest signal IDs, for canonical
                // ripple-block prefix chaining across wide datapaths (e.g. 64-bit counters).
                lits.sort_by_key(|&(v, _)| (!wide_helper_sigs.contains(v), v));

                let mut chunk = Cube::tautology();
                for &(v, pol) in lits.iter().take(MAX_CUBE_LITS) {
                    let bit = VarMask::bit(v);
                    c.pos &= !bit;
                    c.neg &= !bit;
                    chunk = chunk.with_lit(v, pol);
                }
                let h_sop = alloc(&Sop { cubes: vec![chunk] }, "wide_and")?;
                let h_id = h_sop.cubes[0].pos.first_var().unwrap();
                wide_helper_sigs.set(h_id, true);
                if !wide_prefixes.iter().any(|&(_, id)| id == h_id) {
                    wide_prefixes.push((chunk, h_id));
                }
                *c = c.with_lit(h_id, true);
                changed = true;
            }
        }
        if changed {
            *sop = minimize_sop(sop);
        }
        Ok(())
    };

    let partition_wide_sop =
        |sop: &mut Sop, alloc: &mut dyn FnMut(&Sop, &str) -> Result<Sop, String>|
         -> Result<(), String> {
            while (sop.used_vars_mask().count_ones() as usize) > MAX_SOP_VARS
                && sop.cubes.len() > 1
            {
                let (seed_idx, _) = sop
                    .cubes
                    .iter()
                    .enumerate()
                    .max_by_key(|&(idx, c)| (c.used_vars_mask().count_ones(), usize::MAX - idx))
                    .unwrap();
                let mut selected = vec![false; sop.cubes.len()];
                selected[seed_idx] = true;
                let mut group_vars = sop.cubes[seed_idx].used_vars_mask();
                let mut selected_count = 1usize;

                loop {
                    if selected_count >= 20 {
                        break;
                    }
                    let mut best: Option<(u32, usize)> = None;
                    for (j, c) in sop.cubes.iter().enumerate() {
                        if selected[j] {
                            continue;
                        }
                        let union_cnt = (group_vars | c.used_vars_mask()).count_ones();
                        if (union_cnt as usize) <= GROUP_TARGET_VARS {
                            match best {
                                None => best = Some((union_cnt, j)),
                                Some((bc, _)) if union_cnt < bc => best = Some((union_cnt, j)),
                                _ => {}
                            }
                        }
                    }
                    let Some((_, next_idx)) = best else {
                        break;
                    };
                    selected[next_idx] = true;
                    group_vars |= sop.cubes[next_idx].used_vars_mask();
                    selected_count += 1;
                }

                if group_vars.count_ones() <= 1 || selected_count >= sop.cubes.len() {
                    break;
                }

                let mut group_cubes = Vec::with_capacity(selected_count);
                let mut rem_cubes = Vec::with_capacity(sop.cubes.len() - selected_count + 1);
                for (j, &c) in sop.cubes.iter().enumerate() {
                    if selected[j] {
                        group_cubes.push(c);
                    } else {
                        rem_cubes.push(c);
                    }
                }
                let group_sop = minimize_sop(&Sop { cubes: group_cubes });
                let h_sop = alloc(&group_sop, "wide_or")?;
                rem_cubes.push(h_sop.cubes[0]);
                *sop = minimize_sop(&Sop { cubes: rem_cubes });
            }
            Ok(())
        };

    let split_oversized_sop =
        |sop: &mut Sop,
         req_xor_invert_on: Option<bool>,
         alloc: &mut dyn FnMut(&Sop, &str) -> Result<Sop, String>|
         -> Result<(), String> {
            let neg_opt = if req_xor_invert_on == Some(true) && sop.cubes.len() <= MAX_SOP_CUBES {
                return Ok(());
            } else if req_xor_invert_on.is_none() && sop.cubes.len() <= MAX_SOP_CUBES {
                return Ok(());
            } else {
                try_complement_sop(sop).ok().map(|s| minimize_sop(&s))
            };

            match req_xor_invert_on {
                Some(true) => {
                    // Positive polarity required (`xor_invert = "on"`, power-up 0):
                    // `invert_back` still produces 1 positive cube (`~h_id`) via `$wide_inv`!
                }
                Some(false) => {
                    // Negative polarity required (`xor_invert = "off"`, power-up 1):
                    // if `!sop` is already <= MAX_SOP_CUBES, nothing to split; otherwise wrap
                    // `sop` (after splitting `sop` if needed) in `$wide_inv` so `!sop = ~h_id` is 1 cube.
                    if let Some(ref neg) = neg_opt {
                        if neg.cubes.len() <= MAX_SOP_CUBES {
                            return Ok(());
                        }
                    }
                    let mut work = sop.clone();
                    while work.cubes.len() > MAX_SOP_CUBES {
                        let split_at = 20.min(work.cubes.len() - 1);
                        let group_cubes = work.cubes[..split_at].to_vec();
                        let mut rem_cubes = work.cubes[split_at..].to_vec();
                        let group_sop = minimize_sop(&Sop { cubes: group_cubes });
                        let h_sop = alloc(&group_sop, "wide_cas")?;
                        rem_cubes.push(h_sop.cubes[0]);
                        work = minimize_sop(&Sop { cubes: rem_cubes });
                    }
                    let h_sop = alloc(&work, "wide_inv")?;
                    let h_id = h_sop.cubes[0].pos.first_var().unwrap();
                    *sop = Sop::var(h_id, true);
                    return Ok(());
                }
                None => {
                    if let Some(ref neg) = neg_opt {
                        if neg.cubes.len() <= MAX_SOP_CUBES {
                            return Ok(());
                        }
                    }
                }
            }
            let (invert_back, mut work) = match neg_opt {
                Some(neg) if neg.cubes.len() < sop.cubes.len() => (true, neg),
                _ => (false, sop.clone()),
            };
            while work.cubes.len() > MAX_SOP_CUBES {
                let split_at = 20.min(work.cubes.len() - 1);
                let group_cubes = work.cubes[..split_at].to_vec();
                let mut rem_cubes = work.cubes[split_at..].to_vec();
                let group_sop = minimize_sop(&Sop { cubes: group_cubes });
                let h_sop = alloc(&group_sop, "wide_cas")?;
                rem_cubes.push(h_sop.cubes[0]);
                work = minimize_sop(&Sop { cubes: rem_cubes });
            }
            if invert_back {
                let h_sop = alloc(&work, "wide_inv")?;
                let h_id = h_sop.cubes[0].pos.first_var().unwrap();
                *sop = Sop::var(h_id, false);
            } else {
                *sop = work;
            }
            Ok(())
        };

    let orig_nodes_len = ir.nodes.len();
    for idx in 0..orig_nodes_len {
        let mut expr = ir.nodes[idx].expr.clone();
        let mut alloc = |s: &Sop, prefix: &str| {
            alloc_helper(
                &mut ir.signals,
                &mut ir.signal_by_name,
                &mut ir.nodes,
                s,
                prefix,
            )
        };
        factor_wide_cubes(&mut expr, &mut wide_helper_sigs, &mut wide_prefixes, &mut alloc)?;
        partition_wide_sop(&mut expr, &mut alloc)?;
        split_oversized_sop(&mut expr, None, &mut alloc)?;
        ir.nodes[idx].expr = expr;
    }

    for reg in &mut ir.registers {
        // Pre-convert wide DFF cones to TFF before wide-cone factoring so XOR-expanded counter/shift
        // expressions (e.g. Yosys `D = q[i] ^ (ce & q[0..i-1])`) collapse to compact T cones instead
        // of triggering unnecessary `$wide_or` helper splits.
        if reg.kind == StorageKind::Dff {
            let has_wide_cube = reg
                .data
                .cubes
                .iter()
                .any(|c| (c.literal_count() as usize) > MAX_CUBE_LITS);
            let has_wide_sop = (reg.data.used_vars_mask().count_ones() as usize) > MAX_SOP_VARS;
            if has_wide_cube || has_wide_sop {
                if let Ok(t_sop) = try_xor_sop(&reg.data, &Sop::var(reg.signal, true)) {
                    if t_sop.cubes.len() < reg.data.cubes.len() {
                        reg.kind = StorageKind::Tff;
                        reg.data = t_sop;
                        reg.fast_input_pad = None;
                    }
                }
            }
        }
        let mut alloc = |s: &Sop, prefix: &str| {
            alloc_helper(
                &mut ir.signals,
                &mut ir.signal_by_name,
                &mut ir.nodes,
                s,
                prefix,
            )
        };
        factor_wide_cubes(&mut reg.data, &mut wide_helper_sigs, &mut wide_prefixes, &mut alloc)?;
        partition_wide_sop(&mut reg.data, &mut alloc)?;
        let req_xor_inv = reg.init.or(power_up_reset).map(|init_val| !init_val);
        split_oversized_sop(&mut reg.data, req_xor_inv, &mut alloc)?;
        factor_wide_cubes(&mut reg.clk, &mut wide_helper_sigs, &mut wide_prefixes, &mut alloc)?;
        if let Some(ref mut ce) = reg.ce {
            factor_wide_cubes(ce, &mut wide_helper_sigs, &mut wide_prefixes, &mut alloc)?;
        }
        if let Some(ref mut ar) = reg.ar {
            factor_wide_cubes(ar, &mut wide_helper_sigs, &mut wide_prefixes, &mut alloc)?;
        }
        if let Some(ref mut ap) = reg.ap {
            factor_wide_cubes(ap, &mut wide_helper_sigs, &mut wide_prefixes, &mut alloc)?;
        }
    }

    for out in &mut ir.outputs {
        let mut alloc = |s: &Sop, prefix: &str| {
            alloc_helper(
                &mut ir.signals,
                &mut ir.signal_by_name,
                &mut ir.nodes,
                s,
                prefix,
            )
        };
        if out.direct_reg.is_none() {
            factor_wide_cubes(&mut out.data, &mut wide_helper_sigs, &mut wide_prefixes, &mut alloc)?;
            partition_wide_sop(&mut out.data, &mut alloc)?;
            split_oversized_sop(&mut out.data, None, &mut alloc)?;
        }
        if let Some(ref mut oe) = out.oe {
            factor_wide_cubes(oe, &mut wide_helper_sigs, &mut wide_prefixes, &mut alloc)?;
        }
    }

    Ok(())
}

/// Speed-optimization pass: iteratively flattens multi-level intermediate `CombNode`s along the
/// deepest critical paths into single-level SOPs (implemented with fast parallel cascades instead
/// of extra buried `t_lad + t_rd` macrocell hops) while keeping estimated macrocell usage within
/// `target_max_mcs` and respecting `locked_out_cube_caps`.
pub fn flatten_critical_paths_for_speed(
    ir: &mut CpldIr,
    target_max_mcs: usize,
    locked_out_cube_caps: &BTreeMap<usize, usize>,
) -> Result<(), String> {
    flatten_critical_paths_for_speed_with_init(ir, target_max_mcs, locked_out_cube_caps, None)
}

pub fn flatten_critical_paths_for_speed_with_init(
    ir: &mut CpldIr,
    target_max_mcs: usize,
    locked_out_cube_caps: &BTreeMap<usize, usize>,
    power_up_reset: Option<bool>,
) -> Result<(), String> {
    const MAX_SPEED_SUM_CUBES: usize = 25;
    const MAX_SPEED_VARS: usize = 22;
    const MAX_SPEED_CUBE_LITS: usize = 16;

    let comb_mc_cost_no_flb = |sop: &Sop, base_slots: usize| -> (usize, usize) {
        let real = synthesize_comb_cone(sop);
        let slots = base_slots.saturating_sub(usize::from(real.xor_pt2_cube.is_some()));
        let n = real.sum_cubes.len();
        let mcs = if n <= slots {
            1
        } else {
            1 + (n - slots).div_ceil(5)
        };
        (mcs, n)
    };

    let reg_mc_cost_no_flb =
        |reg: &IrRegister, d_sop: &Sop, ce_opt: &Option<Sop>| -> Result<(usize, usize), String> {
            let (eff_d, has_pt_ce) = match ce_opt {
                None => (d_sop.clone(), false),
                Some(ce_s) if ce_s.is_zero() => (
                    match reg.kind {
                        StorageKind::Tff => Sop::zero(),
                        StorageKind::Dff | StorageKind::Latch => Sop::var(reg.signal, true),
                    },
                    false,
                ),
                Some(ce_s) if ce_s.is_one() => (d_sop.clone(), false),
                Some(ce_s) if ce_s.cubes.len() <= 1 => (d_sop.clone(), true),
                Some(ce_s) => {
                    let folded = match reg.kind {
                        StorageKind::Tff => minimize_sop(&try_and_sop(ce_s, d_sop)?),
                        StorageKind::Dff | StorageKind::Latch => {
                            let q = Sop::var(reg.signal, true);
                            let nce = try_complement_sop(ce_s)?;
                            minimize_sop(&try_or_sop(
                                &try_and_sop(ce_s, d_sop)?,
                                &try_and_sop(&nce, &q)?,
                            )?)
                        }
                    };
                    (folded, false)
                }
            };
            let real = try_synthesize_reg_cone(
                reg.kind,
                reg.signal,
                &eff_d,
                reg.init.or(power_up_reset),
            )?;
            let mut slots = 5usize;
            if real.xor_pt2_cube.is_some() {
                slots = slots.saturating_sub(1);
            }
            if has_pt_ce
                || reg
                    .clk
                    .cubes
                    .first()
                    .map(|c| c.literal_count() > 1)
                    .unwrap_or(false)
            {
                slots = slots.saturating_sub(1);
            }
            if reg.ap.is_some() {
                slots = slots.saturating_sub(1);
            }
            let n = real.sum_cubes.len();
            let mcs = if n <= slots {
                1
            } else {
                1 + (n - slots).div_ceil(5)
            };
            Ok((mcs, n))
        };

    let estimate_mcs = |cur_ir: &CpldIr| -> Result<usize, String> {
        let mut node_by_sig = BTreeMap::new();
        for (idx, n) in cur_ir.nodes.iter().enumerate() {
            node_by_sig.insert(n.signal, idx);
        }
        let mut claimed_nodes = VarMask::ZERO;
        let mut total = 0usize;
        for out in &cur_ir.outputs {
            if out.direct_reg.is_some() || out.oe.as_ref().map(|s| s.is_zero()).unwrap_or(false) {
                continue;
            }
            let base_slots = if out.oe.is_some() { 4 } else { 5 };
            if out.data.cubes.len() == 1
                && out.data.cubes[0].literal_count() == 1
                && out.data.cubes[0].neg.is_empty()
            {
                let sig = out.data.cubes[0].pos.first_var().unwrap();
                if let Some(&n_idx) = node_by_sig.get(&sig) {
                    if !claimed_nodes.contains(sig) {
                        claimed_nodes.set(sig, true);
                        total += comb_mc_cost_no_flb(&cur_ir.nodes[n_idx].expr, base_slots).0;
                        continue;
                    }
                }
            }
            total += comb_mc_cost_no_flb(&out.data, base_slots).0;
        }
        for n in &cur_ir.nodes {
            if !claimed_nodes.contains(n.signal) {
                total += comb_mc_cost_no_flb(&n.expr, 5).0;
            }
        }
        for r in &cur_ir.registers {
            total += reg_mc_cost_no_flb(r, &r.data, &r.ce)?.0;
        }
        Ok(total)
    };

    loop {
        // Sweep dead intermediate nodes first
        let mut live_mask = VarMask::ZERO;
        for n in &ir.nodes {
            live_mask |= n.expr.used_vars_mask();
        }
        for r in &ir.registers {
            live_mask |= r.data.used_vars_mask() | r.clk.used_vars_mask();
            if let Some(ref ce) = r.ce {
                live_mask |= ce.used_vars_mask();
            }
            if let Some(ref ar) = r.ar {
                live_mask |= ar.used_vars_mask();
            }
            if let Some(ref ap) = r.ap {
                live_mask |= ap.used_vars_mask();
            }
        }
        for o in &ir.outputs {
            live_mask |= o.data.used_vars_mask();
            if let Some(ref oe) = o.oe {
                live_mask |= oe.used_vars_mask();
            }
        }
        ir.nodes.retain(|n| live_mask.contains(n.signal));
        if ir.nodes.is_empty() {
            break;
        }

        let cur_mcs = estimate_mcs(ir)?;
        let n_nodes = ir.nodes.len();
        let mut node_by_sig = BTreeMap::new();
        for (idx, n) in ir.nodes.iter().enumerate() {
            node_by_sig.insert(n.signal, idx);
        }

        // Compute arrival depth (>= 1) for each IrNode
        fn calc_arrival(
            idx: usize,
            nodes: &[IrNode],
            node_by_sig: &BTreeMap<usize, usize>,
            memo: &mut [Option<usize>],
            visiting: &mut [bool],
        ) -> usize {
            if let Some(d) = memo[idx] {
                return d;
            }
            if visiting[idx] {
                return 1;
            }
            visiting[idx] = true;
            let mut max_in = 0usize;
            let mut m = nodes[idx].expr.used_vars_mask();
            while let Some(v) = m.pop_first() {
                if let Some(&src_idx) = node_by_sig.get(&v) {
                    max_in = max_in.max(calc_arrival(src_idx, nodes, node_by_sig, memo, visiting));
                }
            }
            visiting[idx] = false;
            let d = 1 + max_in;
            memo[idx] = Some(d);
            d
        }

        let mut arr_memo = vec![None; n_nodes];
        let mut arr_visit = vec![false; n_nodes];
        let arrival_depth: Vec<usize> = (0..n_nodes)
            .map(|i| calc_arrival(i, &ir.nodes, &node_by_sig, &mut arr_memo, &mut arr_visit))
            .collect();

        // Track output-merge eligibility and direct consumer counts per IrNode
        let mut out_merge_count = vec![0usize; n_nodes];
        let mut other_ref_count = vec![0usize; n_nodes];
        let mut direct_sink = vec![false; n_nodes];
        for (j, other) in ir.nodes.iter().enumerate() {
            let mut m = other.expr.used_vars_mask();
            while let Some(v) = m.pop_first() {
                if let Some(&src_idx) = node_by_sig.get(&v) {
                    if src_idx != j {
                        other_ref_count[src_idx] += 1;
                    }
                }
            }
        }
        for r in &ir.registers {
            let mut m = r.data.used_vars_mask() | r.clk.used_vars_mask();
            if let Some(ref ce) = r.ce {
                m |= ce.used_vars_mask();
            }
            if let Some(ref ar) = r.ar {
                m |= ar.used_vars_mask();
            }
            if let Some(ref ap) = r.ap {
                m |= ap.used_vars_mask();
            }
            while let Some(v) = m.pop_first() {
                if let Some(&src_idx) = node_by_sig.get(&v) {
                    other_ref_count[src_idx] += 1;
                    direct_sink[src_idx] = true;
                }
            }
        }
        for o in &ir.outputs {
            if o.oe.as_ref().map(|s| s.is_zero()).unwrap_or(false) {
                continue;
            }
            if let Some(ref oe) = o.oe {
                let mut m = oe.used_vars_mask();
                while let Some(v) = m.pop_first() {
                    if let Some(&src_idx) = node_by_sig.get(&v) {
                        other_ref_count[src_idx] += 1;
                        direct_sink[src_idx] = true;
                    }
                }
            }
            if o.direct_reg.is_some() {
                continue;
            }
            if o.data.cubes.len() == 1
                && o.data.cubes[0].literal_count() == 1
                && o.data.cubes[0].neg.is_empty()
            {
                let sig = o.data.cubes[0].pos.first_var().unwrap();
                if let Some(&src_idx) = node_by_sig.get(&sig) {
                    out_merge_count[src_idx] += 1;
                    continue;
                }
            }
            let mut m = o.data.used_vars_mask();
            while let Some(v) = m.pop_first() {
                if let Some(&src_idx) = node_by_sig.get(&v) {
                    other_ref_count[src_idx] += 1;
                    direct_sink[src_idx] = true;
                }
            }
        }

        // Build downstream adjacency list for `sink_dist`
        let mut consumers: Vec<Vec<usize>> = vec![Vec::new(); n_nodes];
        for (j, other) in ir.nodes.iter().enumerate() {
            let mut m = other.expr.used_vars_mask();
            while let Some(v) = m.pop_first() {
                if let Some(&src_idx) = node_by_sig.get(&v) {
                    if src_idx != j {
                        consumers[src_idx].push(j);
                    }
                }
            }
        }

        fn calc_sink(
            idx: usize,
            out_merge_count: &[usize],
            other_ref_count: &[usize],
            direct_sink: &[bool],
            consumers: &[Vec<usize>],
            memo: &mut [Option<usize>],
            visiting: &mut [bool],
        ) -> usize {
            if let Some(d) = memo[idx] {
                return d;
            }
            if visiting[idx] {
                return 1;
            }
            if out_merge_count[idx] == 1 && other_ref_count[idx] == 0 {
                memo[idx] = Some(0);
                return 0;
            }
            visiting[idx] = true;
            let mut best = if direct_sink[idx] || out_merge_count[idx] >= 2 {
                1usize
            } else {
                0usize
            };
            for &dst in &consumers[idx] {
                best = best.max(
                    1 + calc_sink(
                        dst,
                        out_merge_count,
                        other_ref_count,
                        direct_sink,
                        consumers,
                        memo,
                        visiting,
                    ),
                );
            }
            visiting[idx] = false;
            memo[idx] = Some(best);
            best
        }

        let mut sink_memo = vec![None; n_nodes];
        let mut sink_visit = vec![false; n_nodes];
        let sink_dist: Vec<usize> = (0..n_nodes)
            .map(|i| {
                calc_sink(
                    i,
                    &out_merge_count,
                    &other_ref_count,
                    &direct_sink,
                    &consumers,
                    &mut sink_memo,
                    &mut sink_visit,
                )
            })
            .collect();

        let total_levels: Vec<usize> = (0..n_nodes)
            .map(|i| arrival_depth[i] + sink_dist[i])
            .collect();
        let global_max = total_levels.iter().copied().max().unwrap_or(1).max(1);

        let max_lits_ok = |sop: &Sop| -> bool {
            sop.cubes
                .iter()
                .all(|c| (c.literal_count() as usize) <= MAX_SPEED_CUBE_LITS)
        };

        let mut best_cand: Option<((bool, bool, usize, isize, std::cmp::Reverse<usize>), CpldIr)> =
            None;

        for i in 0..n_nodes {
            if sink_dist[i] == 0 && total_levels[i] <= 1 {
                continue;
            }
            let sig = ir.nodes[i].signal;
            let bit = VarMask::bit(sig);
            let expr = ir.nodes[i].expr.clone();
            if !(expr.used_vars_mask() & bit).is_empty() || expr.cubes.len() > MAX_SPEED_SUM_CUBES {
                continue;
            }

            let sop_uses_neg = |s: &Sop| s.cubes.iter().any(|c| !(c.neg & bit).is_empty());
            let mut needs_neg = false;
            for (j, other) in ir.nodes.iter().enumerate() {
                if j != i && sop_uses_neg(&other.expr) {
                    needs_neg = true;
                }
            }
            for r in &ir.registers {
                if sop_uses_neg(&r.data)
                    || sop_uses_neg(&r.clk)
                    || r.ce.as_ref().map(sop_uses_neg).unwrap_or(false)
                    || r.ar.as_ref().map(sop_uses_neg).unwrap_or(false)
                    || r.ap.as_ref().map(sop_uses_neg).unwrap_or(false)
                {
                    needs_neg = true;
                }
            }
            for o in &ir.outputs {
                if (o.direct_reg.is_none() && sop_uses_neg(&o.data))
                    || o.oe.as_ref().map(sop_uses_neg).unwrap_or(false)
                {
                    needs_neg = true;
                }
            }
            let neg_expr = if needs_neg {
                let Ok(raw_ne) = try_complement_sop(&expr) else {
                    continue;
                };
                let ne = minimize_sop(&raw_ne);
                if ne.cubes.len() > MAX_SPEED_SUM_CUBES {
                    continue;
                }
                ne
            } else {
                Sop::zero()
            };

            let mut ok = true;
            for (j, other) in ir.nodes.iter().enumerate() {
                if j != i && !(other.expr.used_vars_mask() & bit).is_empty() {
                    let Ok(sub) = try_substitute_var_in_sop(&other.expr, sig, &expr, &neg_expr)
                    else {
                        ok = false;
                        break;
                    };
                    if (sub.used_vars_mask().count_ones() as usize) > MAX_SPEED_VARS
                        || !max_lits_ok(&sub)
                        || comb_mc_cost_no_flb(&sub, 5).1 > MAX_SPEED_SUM_CUBES
                    {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                for (reg_idx, reg) in ir.registers.iter().enumerate() {
                    for ctrl in [&reg.clk]
                        .into_iter()
                        .chain(reg.ar.iter())
                        .chain(reg.ap.iter())
                    {
                        if !(ctrl.used_vars_mask() & bit).is_empty() {
                            let Ok(sub) = try_substitute_var_in_sop(ctrl, sig, &expr, &neg_expr)
                            else {
                                ok = false;
                                break;
                            };
                            if sub.cubes.len() > 1 || !max_lits_ok(&sub) {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if !ok {
                        break;
                    }
                    let touches_ce = reg
                        .ce
                        .as_ref()
                        .map(|c| !(c.used_vars_mask() & bit).is_empty())
                        .unwrap_or(false);
                    let sub_ce = if touches_ce {
                        let Ok(s) = try_substitute_var_in_sop(
                            reg.ce.as_ref().unwrap(),
                            sig,
                            &expr,
                            &neg_expr,
                        ) else {
                            ok = false;
                            break;
                        };
                        if s.cubes.len() > 1 || !max_lits_ok(&s) {
                            ok = false;
                            break;
                        }
                        Some(s)
                    } else {
                        reg.ce.clone()
                    };
                    if !(reg.data.used_vars_mask() & bit).is_empty() || touches_ce {
                        let Ok(sub_d) = try_substitute_var_in_sop(&reg.data, sig, &expr, &neg_expr)
                        else {
                            ok = false;
                            break;
                        };
                        if (sub_d.used_vars_mask().count_ones() as usize) > MAX_SPEED_VARS
                            || !max_lits_ok(&sub_d)
                        {
                            ok = false;
                            break;
                        }
                        let Ok((_, sc)) = reg_mc_cost_no_flb(reg, &sub_d, &sub_ce) else {
                            ok = false;
                            break;
                        };
                        let mut cap = MAX_SPEED_SUM_CUBES;
                        for (oidx, o) in ir.outputs.iter().enumerate() {
                            if o.direct_reg == Some(reg_idx) {
                                if let Some(&lcap) = locked_out_cube_caps.get(&oidx) {
                                    cap = cap.min(lcap);
                                }
                            }
                        }
                        if sc > cap {
                            ok = false;
                            break;
                        }
                    }
                }
            }
            if ok {
                for (oidx, out) in ir.outputs.iter().enumerate() {
                    if let Some(ref oe) = out.oe {
                        if !(oe.used_vars_mask() & bit).is_empty() {
                            let Ok(sub) = try_substitute_var_in_sop(oe, sig, &expr, &neg_expr)
                            else {
                                ok = false;
                                break;
                            };
                            if sub.cubes.len() > 1 || !max_lits_ok(&sub) {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if out.direct_reg.is_none() && !(out.data.used_vars_mask() & bit).is_empty() {
                        let Ok(sub) = try_substitute_var_in_sop(&out.data, sig, &expr, &neg_expr)
                        else {
                            ok = false;
                            break;
                        };
                        let base_slots = if out.oe.is_some() { 4 } else { 5 };
                        let cap = locked_out_cube_caps
                            .get(&oidx)
                            .copied()
                            .unwrap_or(MAX_SPEED_SUM_CUBES)
                            .min(MAX_SPEED_SUM_CUBES);
                        if (sub.used_vars_mask().count_ones() as usize) > MAX_SPEED_VARS
                            || !max_lits_ok(&sub)
                            || comb_mc_cost_no_flb(&sub, base_slots).1 > cap
                        {
                            ok = false;
                            break;
                        }
                    }
                }
            }
            if !ok {
                continue;
            }

            let mut cand_ir = ir.clone();
            for (j, other) in cand_ir.nodes.iter_mut().enumerate() {
                if j != i && !(other.expr.used_vars_mask() & bit).is_empty() {
                    other.expr = substitute_var_in_sop(&other.expr, sig, &expr, &neg_expr);
                }
            }
            for reg in &mut cand_ir.registers {
                reg.data = substitute_var_in_sop(&reg.data, sig, &expr, &neg_expr);
                reg.clk = substitute_var_in_sop(&reg.clk, sig, &expr, &neg_expr);
                if let Some(ref mut ce) = reg.ce {
                    *ce = substitute_var_in_sop(ce, sig, &expr, &neg_expr);
                    if ce.is_one() {
                        reg.ce = None;
                    }
                }
                if fold_zero_ce(reg).is_err() {
                    ok = false;
                    break;
                }
                if let Some(ref mut ar) = reg.ar {
                    *ar = substitute_var_in_sop(ar, sig, &expr, &neg_expr);
                    if ar.is_zero() {
                        reg.ar = None;
                    }
                }
                if let Some(ref mut ap) = reg.ap {
                    *ap = substitute_var_in_sop(ap, sig, &expr, &neg_expr);
                    if ap.is_zero() {
                        reg.ap = None;
                    }
                }
            }
            if !ok {
                continue;
            }
            for out in &mut cand_ir.outputs {
                if out.direct_reg.is_none() {
                    out.data = substitute_var_in_sop(&out.data, sig, &expr, &neg_expr);
                }
                if let Some(ref mut oe) = out.oe {
                    *oe = substitute_var_in_sop(oe, sig, &expr, &neg_expr);
                    if oe.is_one() {
                        out.oe = None;
                    }
                }
            }
            cand_ir.nodes.remove(i);

            let Ok(new_mcs) = estimate_mcs(&cand_ir) else {
                continue;
            };
            if new_mcs > target_max_mcs {
                continue;
            }
            let delta_mc = new_mcs as isize - cur_mcs as isize;
            let key = (
                sink_dist[i] > 0,
                total_levels[i] == global_max,
                total_levels[i],
                -delta_mc,
                std::cmp::Reverse(i),
            );
            if best_cand.as_ref().map(|b| key > b.0).unwrap_or(true) {
                best_cand = Some((key, cand_ir));
            }
        }

        let Some((_, next_ir)) = best_cand else {
            break;
        };
        *ir = next_ir;
    }

    Ok(())
}
