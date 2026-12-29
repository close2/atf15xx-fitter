//! Bit-parallel Boolean SOP minimizer (ESPRESSO-style expand/irredundant + unate tautology)
//! and ATF15xx-specific macrocell synthesis (polarity, 4-way D/T register encoding, PT2-XOR).

use std::collections::BTreeMap;

use crate::ir::{CpldIr, Cube, IrNode, SignalKind, Sop, StorageKind};

/// Logical OR of two SOP covers with single-cube containment cleanup.
pub fn or_sop(a: &Sop, b: &Sop) -> Sop {
    let mut cubes = Vec::with_capacity(a.cubes.len() + b.cubes.len());
    cubes.extend_from_slice(&a.cubes);
    cubes.extend_from_slice(&b.cubes);
    Sop {
        cubes: absorb_cubes(cubes),
    }
}

/// Logical AND of two SOP covers via pairwise cube intersection + containment cleanup.
pub fn and_sop(a: &Sop, b: &Sop) -> Sop {
    if a.is_zero() || b.is_zero() {
        return Sop::zero();
    }
    if a.is_one() {
        return b.clone();
    }
    if b.is_one() {
        return a.clone();
    }
    let mut cubes = Vec::with_capacity(a.cubes.len() * b.cubes.len());
    for ca in &a.cubes {
        for cb in &b.cubes {
            if let Some(prod) = ca.intersect(cb) {
                cubes.push(prod);
            }
        }
    }
    let absorbed = absorb_cubes(cubes);
    if absorbed.len() > 24 {
        minimize_sop(&Sop { cubes: absorbed })
    } else {
        Sop { cubes: absorbed }
    }
}

/// Logical XOR of two SOP covers (`A ^ B = (A & ~B) | (~A & B)`).
pub fn xor_sop(a: &Sop, b: &Sop) -> Sop {
    let na = complement_sop(a);
    let nb = complement_sop(b);
    let t1 = and_sop(a, &nb);
    let t2 = and_sop(&na, b);
    minimize_sop(&or_sop(&t1, &t2))
}

/// Cofactor of `cubes` with respect to `cond` (`F |_{cond = 1}`).
pub fn cofactor_cubes(cubes: &[Cube], cond: Cube) -> Vec<Cube> {
    let mut out = Vec::with_capacity(cubes.len());
    for c in cubes {
        if (c.pos & cond.neg) != 0 || (c.neg & cond.pos) != 0 {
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

/// Exact unate-recursive Shannon tautology test (`F == 1` for all assignments).
pub fn is_tautology(cubes: &[Cube]) -> bool {
    if cubes.is_empty() {
        return false;
    }
    let mut all_pos: u128 = 0;
    let mut all_neg: u128 = 0;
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
    if all_pos == 0 && all_neg == 0 {
        return false;
    }

    // Unate fast-reject: if no variable appears in both polarities and no cube is empty,
    // assigning 0 to every pos-only variable and 1 to every neg-only variable falsifies all cubes.
    let binate = all_pos & all_neg;
    if binate == 0 {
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
            return is_tautology(&reduced);
        }
    }

    // Pick the most frequent binate variable for balanced Shannon splitting
    let split_var = pick_best_binate_var(cubes, binate);
    let pos_cond = Cube::tautology().with_lit(split_var, true);
    let neg_cond = Cube::tautology().with_lit(split_var, false);

    let f_pos = cofactor_cubes(cubes, pos_cond);
    if !is_tautology(&f_pos) {
        return false;
    }
    let f_neg = cofactor_cubes(cubes, neg_cond);
    is_tautology(&f_neg)
}

fn pick_best_binate_var(cubes: &[Cube], mut mask: u128) -> usize {
    let mut best_var = mask.trailing_zeros() as usize;
    let mut best_score = 0usize;
    while mask != 0 {
        let v = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let bit = 1u128 << v;
        let mut p_cnt = 0usize;
        let mut n_cnt = 0usize;
        for c in cubes {
            if (c.pos & bit) != 0 {
                p_cnt += 1;
            } else if (c.neg & bit) != 0 {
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

/// Unate-recursive Shannon complementation (`~F` as a minimized/absorbed SOP).
pub fn complement_sop(sop: &Sop) -> Sop {
    Sop {
        cubes: complement_cubes(&sop.cubes),
    }
}

fn complement_cubes(cubes: &[Cube]) -> Vec<Cube> {
    let cleaned = absorb_cubes(cubes.to_vec());
    if cleaned.is_empty() {
        return vec![Cube::tautology()];
    }
    if cleaned.iter().any(|c| c.is_tautology()) {
        return Vec::new();
    }
    if cleaned.len() == 1 {
        // De Morgan on single cube: ~(l1 & l2 & ...) = ~l1 | ~l2 | ...
        let c = cleaned[0];
        let mut out = Vec::with_capacity(c.literal_count() as usize);
        let mut pm = c.pos;
        while pm != 0 {
            let v = pm.trailing_zeros() as usize;
            pm &= pm - 1;
            out.push(Cube::tautology().with_lit(v, false));
        }
        let mut nm = c.neg;
        while nm != 0 {
            let v = nm.trailing_zeros() as usize;
            nm &= nm - 1;
            out.push(Cube::tautology().with_lit(v, true));
        }
        return out;
    }

    let mut all_pos = 0u128;
    let mut all_neg = 0u128;
    for c in &cleaned {
        all_pos |= c.pos;
        all_neg |= c.neg;
    }
    let binate = all_pos & all_neg;
    let split_var = if binate != 0 {
        pick_best_binate_var(&cleaned, binate)
    } else {
        pick_best_binate_var(&cleaned, all_pos | all_neg)
    };

    let f_pos = cofactor_cubes(&cleaned, Cube::tautology().with_lit(split_var, true));
    let f_neg = cofactor_cubes(&cleaned, Cube::tautology().with_lit(split_var, false));

    let comp_pos = complement_cubes(&f_pos);
    let comp_neg = complement_cubes(&f_neg);

    let mut merged = Vec::with_capacity(comp_pos.len() + comp_neg.len());
    for c in comp_pos {
        merged.push(c.with_lit(split_var, true));
    }
    for c in comp_neg {
        merged.push(c.with_lit(split_var, false));
    }
    absorb_and_merge_d1(merged)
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
    loop {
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
        while vars != 0 {
            let v = vars.trailing_zeros() as usize;
            vars &= vars - 1;
            let bit = 1u128 << v;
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

    pub fn used_vars_mask(&self) -> u128 {
        let mut m = self
            .sum_cubes
            .iter()
            .fold(0u128, |acc, c| acc | c.used_vars_mask());
        if let Some(c) = self.xor_pt2_cube {
            m |= c.used_vars_mask();
        }
        m
    }
}

/// Select the minimum-product-term hardware realization for a combinational function `target`.
pub fn synthesize_comb_cone(target: &Sop) -> ConeRealization {
    let min_pos = minimize_sop(target);
    let min_neg = minimize_sop(&complement_sop(&min_pos));

    // Baseline 1: Active-high (`xor_invert = on`: `XT = !(sum ^ 1) = sum`)
    let mut best = ConeRealization {
        sum_cubes: min_pos.cubes.clone(),
        xor_pt2_cube: None,
        use_tff: false,
        xor_invert_on: true,
    };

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

    // Candidate 3: Hardware PT2-XOR bi-decomposition (`XT = sum ^ pt2`, `xor_invert = off`, `pt2_mux = xor`)
    if best.total_pterms() >= 2 && best.used_vars_mask().count_ones() <= 16 {
        let mut candidate_pt2s: Vec<Cube> = Vec::new();
        let mut vm = best.used_vars_mask();
        while vm != 0 {
            let v = vm.trailing_zeros() as usize;
            vm &= vm - 1;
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
            let rem = xor_sop(&min_pos, &m_sop);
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

    best
}

/// Select the minimum-product-term hardware realization for a sequential element (`D`, `~D`, `T`, `~T`, or `D_sum ^ PT2`).
pub fn synthesize_reg_cone(kind: StorageKind, reg_sig: usize, data: &Sop) -> ConeRealization {
    let q_sop = Sop::var(reg_sig, true);
    // Normalize to effective next-state D(Q, X)
    let d_eff = match kind {
        StorageKind::Dff | StorageKind::Latch => minimize_sop(data),
        StorageKind::Tff => xor_sop(data, &q_sop),
    };

    let mut best = synthesize_comb_cone(&d_eff);

    // Latches cannot use T-FF feedback (`ff_qn` through transparent latch oscillates!)
    if kind != StorageKind::Latch {
        // Test T-FF active-high (`xor_b_mux = ff_qn, xor_invert = on`: `XT = !(sum ^ ~Q) = sum ^ Q == D_eff => sum = D_eff ^ Q`)
        let t_pos = xor_sop(&d_eff, &q_sop);
        let cand_t_pos = ConeRealization {
            sum_cubes: t_pos.cubes.clone(),
            xor_pt2_cube: None,
            use_tff: true,
            xor_invert_on: true,
        };
        if cand_t_pos.total_pterms() < best.total_pterms()
            || (cand_t_pos.total_pterms() == best.total_pterms()
                && cand_t_pos.used_vars_mask().count_ones() < best.used_vars_mask().count_ones())
        {
            best = cand_t_pos;
        }

        // Test T-FF active-low (`xor_b_mux = ff_qn, xor_invert = off`: `XT = (sum ^ ~Q) = (~sum) ^ Q == D_eff => sum = ~(D_eff ^ Q)`)
        let t_neg = minimize_sop(&complement_sop(&t_pos));
        let cand_t_neg = ConeRealization {
            sum_cubes: t_neg.cubes,
            xor_pt2_cube: None,
            use_tff: true,
            xor_invert_on: false,
        };
        if cand_t_neg.total_pterms() < best.total_pterms()
            || (cand_t_neg.total_pterms() == best.total_pterms()
                && cand_t_neg.used_vars_mask().count_ones() < best.used_vars_mask().count_ones())
        {
            best = cand_t_neg;
        }
    }

    best
}

fn substitute_var_in_sop(sop: &Sop, var: usize, replacement: &Sop, neg_replacement: &Sop) -> Sop {
    let bit = 1u128 << var;
    if (sop.used_vars_mask() & bit) == 0 {
        return sop.clone();
    }
    let mut accum = Sop::zero();
    for c in &sop.cubes {
        if (c.pos & bit) != 0 {
            let rest = Sop {
                cubes: vec![Cube {
                    pos: c.pos & !bit,
                    neg: c.neg,
                }],
            };
            accum = or_sop(&accum, &and_sop(&rest, replacement));
        } else if (c.neg & bit) != 0 {
            let rest = Sop {
                cubes: vec![Cube {
                    pos: c.pos,
                    neg: c.neg & !bit,
                }],
            };
            accum = or_sop(&accum, &and_sop(&rest, neg_replacement));
        } else {
            accum = or_sop(&accum, &Sop { cubes: vec![*c] });
        }
    }
    minimize_sop(&accum)
}

/// Optimize `CpldIr` in-place:
/// 1. Minimize all combinational, control, and sequential SOP cones.
/// 2. Collapse small intermediate `CombNode`s into consumers when doing so keeps consumers `<= 5` PTs
///    (eliminating buried macrocell feedback delay `tLAD` and saving macrocells + UIM switches).
/// 3. Legalize multi-cube `CE` / `AR` / `AP` / `OE` control cones into 1-cube forms (folding complex
///    `CE` into `D` or allocating auxiliary buried nodes for multi-cube `AR`/`AP`/`OE`).
pub fn optimize_ir(ir: &mut CpldIr) -> Result<(), String> {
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

    // Timing- & area-driven node collapsing for small non-recursive intermediate CombNodes
    let mut i = 0;
    while i < ir.nodes.len() {
        let sig = ir.nodes[i].signal;
        let expr = ir.nodes[i].expr.clone();
        // Skip self-referential nodes or large nodes
        if (expr.used_vars_mask() & (1u128 << sig)) != 0 || expr.cubes.len() > 4 {
            i += 1;
            continue;
        }
        let neg_expr = complement_sop(&expr);
        if neg_expr.cubes.len() > 6 {
            i += 1;
            continue;
        }

        // Tentatively test substitution on all consumers; accept if no consumer exceeds 5 PTs
        let mut ok = true;
        let bit = 1u128 << sig;

        for (j, other) in ir.nodes.iter().enumerate() {
            if j != i && (other.expr.used_vars_mask() & bit) != 0 {
                let sub = substitute_var_in_sop(&other.expr, sig, &expr, &neg_expr);
                if sub.cubes.len() > 5 {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            for reg in &ir.registers {
                if (reg.data.used_vars_mask() & bit) != 0 {
                    let sub = substitute_var_in_sop(&reg.data, sig, &expr, &neg_expr);
                    let real = synthesize_reg_cone(reg.kind, reg.signal, &sub);
                    if real.total_pterms() > 4 {
                        ok = false;
                        break;
                    }
                }
                for ctrl in [&reg.clk]
                    .into_iter()
                    .chain(reg.ce.iter())
                    .chain(reg.ar.iter())
                    .chain(reg.ap.iter())
                {
                    if (ctrl.used_vars_mask() & bit) != 0 {
                        let sub = substitute_var_in_sop(ctrl, sig, &expr, &neg_expr);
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
                if out.direct_reg.is_none() && (out.data.used_vars_mask() & bit) != 0 {
                    let sub = substitute_var_in_sop(&out.data, sig, &expr, &neg_expr);
                    let real = synthesize_comb_cone(&sub);
                    if real.total_pterms() > 5 {
                        ok = false;
                        break;
                    }
                }
                if let Some(ref oe) = out.oe {
                    if (oe.used_vars_mask() & bit) != 0 {
                        let sub = substitute_var_in_sop(oe, sig, &expr, &neg_expr);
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
            for (j, other) in ir.nodes.iter_mut().enumerate() {
                if j != i && (other.expr.used_vars_mask() & bit) != 0 {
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
        } else {
            i += 1;
        }
    }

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
        let name = format!("${prefix}_{}", signals.len());
        let id = signals.len();
        if id >= 128 {
            return Err("exceeded 128 internal signal limit while factoring control terms".to_string());
        }
        signals.push(crate::ir::IrSignal {
            id,
            name: name.clone(),
            kind: SignalKind::CombNode,
        });
        sig_map.insert(name, id);
        nodes.push(IrNode {
            signal: id,
            expr: sop.clone(),
        });
        helper_nodes.insert(sop.cubes.clone(), id);
        Ok(Sop::var(id, true))
    };

    for reg in &mut ir.registers {
        if let Some(ref ce) = reg.ce.clone() {
            if ce.cubes.len() > 1 {
                // Fold multi-cube CE into data: for TFF `T' = CE & T`, for DFF `D' = (CE & D) | (~CE & Q)`
                match reg.kind {
                    StorageKind::Tff => {
                        reg.data = minimize_sop(&and_sop(ce, &reg.data));
                    }
                    StorageKind::Dff | StorageKind::Latch => {
                        let q = Sop::var(reg.signal, true);
                        let nce = complement_sop(ce);
                        reg.data = minimize_sop(&or_sop(&and_sop(ce, &reg.data), &and_sop(&nce, &q)));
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
            if ar.cubes.len() > 1 {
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
            if ap.cubes.len() > 1 {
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
            if oe.cubes.len() > 1 {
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

    Ok(())
}
