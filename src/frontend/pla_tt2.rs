//! Berkeley PLA (`.pla`) and WinCUPL / Open-ABEL (`.tt2`) front-end parser.

use std::collections::{BTreeMap, BTreeSet};

use crate::ir::{CpldIr, Cube, IrNode, IrOutput, IrRegister, MAX_SIGNALS, SignalKind, Sop, StorageKind};
use crate::opt::{MAX_SOP_CUBE_CAP, absorb_cubes, try_complement_sop};

const MAX_PLA_OUTPUTS: usize = 1024;
const MAX_PLA_ROWS: usize = 65_536;
const MAX_PLA_CELLS: usize = 1_048_576;

#[derive(Debug, Clone, PartialEq, Eq)]
enum OutputRole {
    Comb,
    RegD,
    RegT,
    LatchD,
    Clock,
    ClockEnable,
    AsyncReset,
    AsyncPreset,
    OutputEnable,
}

fn split_ob_label(raw: &str) -> (String, OutputRole, bool) {
    let (label, mut inverted) = if let Some(s) = raw.strip_prefix('!') {
        (s, true)
    } else if let Some(s) = raw.strip_suffix('-') {
        (s, true)
    } else {
        (raw, false)
    };

    if let Some((base, ext_raw)) = label.rsplit_once('.') {
        let ext = ext_raw.to_ascii_uppercase();
        let role = match ext.as_str() {
            "D" | "REG" => OutputRole::RegD,
            "T" => OutputRole::RegT,
            "L" | "LH" => OutputRole::LatchD,
            "C" | "CLK" | "LE" | "G" => OutputRole::Clock,
            "CE" | "ENA" => OutputRole::ClockEnable,
            "AR" | "CLR" | "ACLR" => OutputRole::AsyncReset,
            "AP" | "SP" | "PRE" | "ASET" | "AS" => OutputRole::AsyncPreset,
            "OE" => OutputRole::OutputEnable,
            "INV" => {
                inverted = !inverted;
                OutputRole::Comb
            }
            "CMB" => OutputRole::Comb,
            _ => return (label.to_string(), OutputRole::Comb, inverted),
        };
        let clean_base = base.strip_suffix('-').unwrap_or(base);
        if clean_base.len() != base.len() {
            inverted = !inverted;
        }
        (clean_base.to_string(), role, inverted)
    } else {
        (label.to_string(), OutputRole::Comb, inverted)
    }
}

/// Parse a Berkeley PLA or CUPL/ABEL `.tt2` netlist into `CpldIr`.
pub fn parse_pla_tt2(input: &str, default_name: &str) -> Result<CpldIr, String> {
    let mut design_name = default_name.to_string();
    let mut num_in: Option<usize> = None;
    let mut num_out: Option<usize> = None;
    let mut ilb: Vec<String> = Vec::new();
    let mut ob: Vec<String> = Vec::new();
    let mut phase: Vec<bool> = Vec::new();
    let mut declared_nodes: BTreeSet<String> = BTreeSet::new();
    let mut pin_map: BTreeMap<String, u16> = BTreeMap::new();
    let mut init_map: BTreeMap<String, bool> = BTreeMap::new();
    let mut rows: Vec<(String, String)> = Vec::new();

    // Join lines ending with backslash continuation (used in CUPL .tt2 headers)
    let mut logical_lines: Vec<String> = Vec::new();
    let mut pending = String::new();
    for raw_line in input.lines() {
        let trimmed_end = raw_line.trim_end();
        if let Some(prefix) = trimmed_end.strip_suffix('\\') {
            pending.push_str(prefix);
            pending.push(' ');
        } else {
            pending.push_str(trimmed_end);
            logical_lines.push(std::mem::take(&mut pending));
        }
    }
    if !pending.trim().is_empty() {
        logical_lines.push(pending);
    }

    for (idx, line) in logical_lines.iter().enumerate() {
        let s = line.trim();
        if s.is_empty() {
            continue;
        }
        if let Some(directive) = s.strip_prefix("#$") {
            let parts: Vec<&str> = directive.split_whitespace().collect();
            if parts.is_empty() {
                continue;
            }
            match parts[0].to_ascii_uppercase().as_str() {
                "MODULE" | "DESIGN" => {
                    if let Some(&n) = parts.get(1) {
                        design_name = n.to_string();
                    }
                }
                "PINS" => {
                    for &tok in &parts[1..] {
                        if let Some((raw_sig, pin_s)) = tok.split_once(':') {
                            let clean_sig = raw_sig.trim_end_matches(['+', '-', '*']);
                            if let Ok(pnum) = pin_s.parse::<u16>() {
                                if pnum > 0 {
                                    pin_map.insert(clean_sig.to_string(), pnum);
                                }
                            }
                        }
                    }
                }
                "NODES" => {
                    for &tok in &parts[1..] {
                        if tok.chars().all(|c| c.is_ascii_digit()) {
                            continue;
                        }
                        let clean_node = tok
                            .split(':')
                            .next()
                            .unwrap_or(tok)
                            .trim_end_matches(['+', '-', '*']);
                        if !clean_node.is_empty() {
                            declared_nodes.insert(clean_node.to_string());
                        }
                    }
                }
                "INIT" => {
                    for &tok in &parts[1..] {
                        if let Some((raw_sig, val_s)) = tok.split_once(':') {
                            let clean_sig = raw_sig.trim_end_matches(['+', '-', '*']);
                            match val_s {
                                "0" => {
                                    init_map.insert(clean_sig.to_string(), false);
                                }
                                "1" => {
                                    init_map.insert(clean_sig.to_string(), true);
                                }
                                other => {
                                    return Err(format!(
                                        "invalid #$ INIT value '{other}' for '{clean_sig}' (expected 0 or 1)"
                                    ));
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if s.starts_with('#') {
            continue;
        }
        let s_no_comment = s.split('#').next().unwrap_or(s).trim();
        if s_no_comment.is_empty() {
            continue;
        }

        if s_no_comment.starts_with('.') {
            let mut parts = s_no_comment.split_whitespace();
            let cmd = parts.next().unwrap().to_ascii_lowercase();
            match cmd.as_str() {
                ".i" => {
                    let v: usize = parts
                        .next()
                        .ok_or("missing count after .i")?
                        .parse()
                        .map_err(|_| "invalid .i count")?;
                    if v > MAX_SIGNALS {
                        return Err(format!(".i count {v} exceeds MAX_SIGNALS ({MAX_SIGNALS})"));
                    }
                    num_in = Some(v);
                }
                ".o" => {
                    let v: usize = parts
                        .next()
                        .ok_or("missing count after .o")?
                        .parse()
                        .map_err(|_| "invalid .o count")?;
                    if v > MAX_PLA_OUTPUTS {
                        return Err(format!(".o count {v} exceeds limit ({MAX_PLA_OUTPUTS})"));
                    }
                    num_out = Some(v);
                }
                ".p" | ".type" => {}
                ".na" | ".name" => {
                    if let Some(n) = parts.next() {
                        design_name = n.to_string();
                    }
                }
                ".ilb" => {
                    ilb.extend(parts.map(|x| x.to_string()));
                }
                ".ob" => {
                    ob.extend(parts.map(|x| x.to_string()));
                }
                ".phase" => {
                    if let Some(ph) = parts.next() {
                        phase = ph.chars().map(|c| c != '0').collect();
                    }
                }
                ".e" | ".end" => break,
                _ => {}
            }
        } else {
            // Product term row
            if rows.len() >= MAX_PLA_ROWS {
                return Err(format!("PLA row count exceeds limit ({MAX_PLA_ROWS})"));
            }
            let parts: Vec<&str> = s_no_comment.split_whitespace().collect();
            if parts.len() >= 2 {
                rows.push((parts[0].to_string(), parts[1].to_string()));
            } else if parts.len() == 1 {
                let ni = num_in.ok_or_else(|| format!("line {}: product row before .i", idx + 1))?;
                let no = num_out.ok_or_else(|| format!("line {}: product row before .o", idx + 1))?;
                if !parts[0].is_ascii() || Some(parts[0].len()) != ni.checked_add(no) {
                    return Err(format!(
                        "line {}: expected {}+{} ASCII columns, got '{}'",
                        idx + 1,
                        ni,
                        no,
                        parts[0]
                    ));
                }
                rows.push((parts[0][..ni].to_string(), parts[0][ni..].to_string()));
            }
        }
    }

    let ni = num_in.unwrap_or(ilb.len());
    let no = num_out.unwrap_or(ob.len());
    if ni > MAX_SIGNALS {
        return Err(format!(".i count {ni} exceeds MAX_SIGNALS ({MAX_SIGNALS})"));
    }
    if no > MAX_PLA_OUTPUTS {
        return Err(format!(".o count {no} exceeds limit ({MAX_PLA_OUTPUTS})"));
    }
    if ilb.is_empty() {
        ilb = (0..ni).map(|i| format!("in{i}")).collect();
    }
    if ob.is_empty() {
        ob = (0..no).map(|i| format!("out{i}")).collect();
    }
    if ilb.len() != ni {
        return Err(format!(".i is {ni}, but .ilb lists {} labels", ilb.len()));
    }
    if ob.len() != no {
        return Err(format!(".o is {no}, but .ob lists {} labels", ob.len()));
    }

    let parsed_obs: Vec<(String, OutputRole, bool)> = ob
        .iter()
        .enumerate()
        .map(|(idx, raw)| {
            let (base, role, mut inv) = split_ob_label(raw);
            if idx < phase.len() && !phase[idx] {
                inv = !inv;
            }
            (base, role, inv)
        })
        .collect();
    for (idx, (base, _, _)) in parsed_obs.iter().enumerate() {
        if base.is_empty() {
            return Err(format!("empty output signal name in .ob label '{}'", ob[idx]));
        }
    }

    // Identify registers vs combinational targets vs tri-stated outputs
    let mut reg_kinds: BTreeMap<String, StorageKind> = BTreeMap::new();
    let mut has_oe: BTreeSet<String> = BTreeSet::new();
    let mut comb_targets: BTreeSet<String> = BTreeSet::new();

    for (base, role, _) in &parsed_obs {
        let new_kind = match role {
            OutputRole::RegD => Some(StorageKind::Dff),
            OutputRole::RegT => Some(StorageKind::Tff),
            OutputRole::LatchD => Some(StorageKind::Latch),
            OutputRole::OutputEnable => {
                has_oe.insert(base.clone());
                None
            }
            OutputRole::Comb => {
                comb_targets.insert(base.clone());
                None
            }
            _ => None,
        };
        if let Some(kind) = new_kind {
            if let Some(&prev) = reg_kinds.get(base) {
                if prev != kind {
                    return Err(format!(
                        "conflicting storage kinds ({prev:?} vs {kind:?}) for signal '{base}' in .ob"
                    ));
                }
            } else {
                reg_kinds.insert(base.clone(), kind);
            }
        }
    }

    let mut ir = CpldIr::new(design_name);
    ir.pin_constraints = pin_map;

    // Map each .ilb column to a signal in CpldIr in two passes so primary inputs
    // claim their names before synthetic `<name>$pad` bidirectional feedback signals.
    let mut ilb_sig_ids: Vec<usize> = vec![0; ni];
    let mut deferred_bidir: Vec<(usize, String)> = Vec::new();
    let mut bidir_pad_sigs: BTreeMap<String, usize> = BTreeMap::new();

    for (col, raw_in) in ilb.iter().enumerate() {
        if let Some(base) = raw_in
            .strip_suffix(".Q")
            .or_else(|| raw_in.strip_suffix(".q"))
            .or_else(|| raw_in.strip_suffix(".FB"))
            .or_else(|| raw_in.strip_suffix(".fb"))
        {
            if base.is_empty() {
                return Err(format!("empty signal name in .ilb label '{raw_in}'"));
            }
            let kind = if reg_kinds.contains_key(base) {
                SignalKind::Register
            } else {
                SignalKind::CombNode
            };
            let id = ir.intern_signal(base, kind)?;
            ilb_sig_ids[col] = id;
        } else if let Some(base) = raw_in
            .strip_suffix(".PIN")
            .or_else(|| raw_in.strip_suffix(".pin"))
            .or_else(|| raw_in.strip_suffix(".IO"))
            .or_else(|| raw_in.strip_suffix(".io"))
        {
            if base.is_empty() {
                return Err(format!("empty signal name in .ilb label '{raw_in}'"));
            }
            deferred_bidir.push((col, base.to_string()));
        } else if reg_kinds.contains_key(raw_in) {
            let id = ir.intern_signal(raw_in, SignalKind::Register)?;
            ilb_sig_ids[col] = id;
        } else if comb_targets.contains(raw_in) {
            if has_oe.contains(raw_in) && !declared_nodes.contains(raw_in) {
                deferred_bidir.push((col, raw_in.clone()));
            } else {
                let id = ir.intern_signal(raw_in, SignalKind::CombNode)?;
                ilb_sig_ids[col] = id;
            }
        } else {
            let id = ir.intern_signal(raw_in, SignalKind::InputPad)?;
            if !ir.inputs.iter().any(|(_, s)| *s == id) {
                ir.inputs.push((raw_in.clone(), id));
            }
            ilb_sig_ids[col] = id;
        }
    }
    for (col, base) in deferred_bidir {
        let id = if let Some(&existing) = bidir_pad_sigs.get(&base) {
            existing
        } else {
            let pad_sig_name = format!("{base}$pad");
            let id = ir.intern_unique_signal(&pad_sig_name, SignalKind::InputPad, col as u64)?;
            bidir_pad_sigs.insert(base, id);
            id
        };
        ilb_sig_ids[col] = id;
    }

    // Ensure all registers and comb targets have interned signal IDs
    for rname in reg_kinds.keys() {
        ir.intern_signal(rname, SignalKind::Register)?;
    }
    for cname in &comb_targets {
        if declared_nodes.contains(cname) {
            ir.intern_signal(cname, SignalKind::CombNode)?;
        }
    }

    if rows.len().saturating_mul(no) > MAX_PLA_CELLS {
        return Err(format!(
            "PLA table too large ({} rows x {no} outputs > {MAX_PLA_CELLS} cells)",
            rows.len()
        ));
    }

    // Build SOP per .ob column
    let mut col_sops: Vec<Sop> = vec![Sop::zero(); no];
    for (lineno, (in_pat, out_pat)) in rows.iter().enumerate() {
        if !in_pat.is_ascii() || !out_pat.is_ascii() || in_pat.len() != ni || out_pat.len() != no {
            return Err(format!(
                "product row #{}: expected ({ni}, {no}) ASCII widths, got ({}, {})",
                lineno + 1,
                in_pat.len(),
                out_pat.len()
            ));
        }
        let mut cube = Cube::tautology();
        let mut contradiction = false;
        for (col, ch) in in_pat.chars().enumerate() {
            let sig = ilb_sig_ids[col];
            match ch {
                '1' => {
                    cube = cube.with_lit(sig, true);
                }
                '0' => {
                    cube = cube.with_lit(sig, false);
                }
                '-' | '~' | '?' | 'x' | 'X' => {}
                _ => {
                    return Err(format!(
                        "invalid input character '{ch}' in PLA row #{}",
                        lineno + 1
                    ));
                }
            }
            if cube.is_contradiction() {
                contradiction = true;
                break;
            }
        }
        if contradiction {
            continue;
        }
        for (ocol, och) in out_pat.chars().enumerate() {
            if och == '1' {
                col_sops[ocol].cubes.push(cube);
                if col_sops[ocol].cubes.len() > MAX_SOP_CUBE_CAP * 4 {
                    let cubes = std::mem::take(&mut col_sops[ocol].cubes);
                    let absorbed = absorb_cubes(cubes);
                    if absorbed.len() > MAX_SOP_CUBE_CAP {
                        return Err(format!(
                            "PLA output column #{ocol} exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                            absorbed.len()
                        ));
                    }
                    col_sops[ocol].cubes = absorbed;
                }
            }
        }
    }
    for (ocol, sop) in col_sops.iter_mut().enumerate() {
        if !sop.cubes.is_empty() {
            let cubes = std::mem::take(&mut sop.cubes);
            let absorbed = absorb_cubes(cubes);
            if absorbed.len() > MAX_SOP_CUBE_CAP {
                return Err(format!(
                    "PLA output column #{ocol} exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                    absorbed.len()
                ));
            }
            sop.cubes = absorbed;
        }
    }

    // Group columns by target base signal
    #[derive(Default)]
    struct TargetBundle {
        comb: Option<Sop>,
        reg_data: Option<Sop>,
        clk: Option<Sop>,
        ce: Option<Sop>,
        ar: Option<Sop>,
        ap: Option<Sop>,
        oe: Option<Sop>,
    }

    let mut bundles: BTreeMap<String, TargetBundle> = BTreeMap::new();
    let merge_into = |slot: &mut Option<Sop>, addition: Sop, label: &str| -> Result<(), String> {
        if addition.cubes.len() > MAX_SOP_CUBE_CAP {
            return Err(format!(
                "PLA target '{label}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                addition.cubes.len()
            ));
        }
        if let Some(existing) = slot {
            existing.cubes.extend(addition.cubes);
            if existing.cubes.len() > MAX_SOP_CUBE_CAP * 2 {
                let cubes = std::mem::take(&mut existing.cubes);
                let absorbed = absorb_cubes(cubes);
                if absorbed.len() > MAX_SOP_CUBE_CAP {
                    return Err(format!(
                        "PLA target '{label}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                        absorbed.len()
                    ));
                }
                existing.cubes = absorbed;
            }
        } else {
            *slot = Some(addition);
        }
        Ok(())
    };
    for (ocol, (base, role, inverted)) in parsed_obs.into_iter().enumerate() {
        let mut sop = std::mem::take(&mut col_sops[ocol]);
        if inverted {
            sop = try_complement_sop(&sop)?;
        }
        let label = base.clone();
        let b = bundles.entry(base).or_default();
        match role {
            OutputRole::Comb => merge_into(&mut b.comb, sop, &label)?,
            OutputRole::RegD | OutputRole::RegT | OutputRole::LatchD => {
                merge_into(&mut b.reg_data, sop, &label)?
            }
            OutputRole::Clock => merge_into(&mut b.clk, sop, &label)?,
            OutputRole::ClockEnable => merge_into(&mut b.ce, sop, &label)?,
            OutputRole::AsyncReset => merge_into(&mut b.ar, sop, &label)?,
            OutputRole::AsyncPreset => merge_into(&mut b.ap, sop, &label)?,
            OutputRole::OutputEnable => merge_into(&mut b.oe, sop, &label)?,
        }
    }

    let absorb_and_cap = |slot: &mut Option<Sop>, label: &str| -> Result<(), String> {
        if let Some(sop) = slot {
            if !sop.cubes.is_empty() {
                let cubes = std::mem::take(&mut sop.cubes);
                let absorbed = absorb_cubes(cubes);
                if absorbed.len() > MAX_SOP_CUBE_CAP {
                    return Err(format!(
                        "PLA target '{label}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                        absorbed.len()
                    ));
                }
                sop.cubes = absorbed;
            }
        }
        Ok(())
    };

    for (name, mut bundle) in bundles {
        absorb_and_cap(&mut bundle.comb, &name)?;
        absorb_and_cap(&mut bundle.reg_data, &name)?;
        absorb_and_cap(&mut bundle.clk, &name)?;
        absorb_and_cap(&mut bundle.ce, &name)?;
        absorb_and_cap(&mut bundle.ar, &name)?;
        absorb_and_cap(&mut bundle.ap, &name)?;
        absorb_and_cap(&mut bundle.oe, &name)?;
        let is_buried = declared_nodes.contains(&name);
        if let Some(&rkind) = reg_kinds.get(&name) {
            if bundle.comb.is_some() {
                return Err(format!(
                    "conflicting combinational and register equations for '{name}' in .ob"
                ));
            }
            if is_buried && bundle.oe.is_some() {
                return Err(format!(
                    "buried node '{name}' cannot specify an output enable (.OE) in .ob"
                ));
            }
            let sig_id = ir.intern_signal(&name, SignalKind::Register)?;
            let reg_idx = ir.registers.len();
            let clk_sop = bundle.clk.unwrap_or_else(|| {
                // Default to global clock primary input named "clk"/"CLK" if present
                let default_clk = ["clk", "CLK"].into_iter().find_map(|cname| {
                    let &id = ir.signal_by_name.get(cname)?;
                    (ir.signals[id].kind == SignalKind::InputPad).then_some(id)
                });
                if let Some(clk_id) = default_clk {
                    Sop::var(clk_id, true)
                } else {
                    Sop::zero()
                }
            });
            ir.registers.push(IrRegister {
                signal: sig_id,
                kind: rkind,
                data: bundle.reg_data.unwrap_or_else(Sop::zero),
                clk: clk_sop,
                ce: bundle.ce,
                ar: bundle.ar,
                ap: bundle.ap,
                init: init_map.get(&name).copied(),
                fast_input_pad: None,
            });
            if !is_buried {
                ir.outputs.push(IrOutput {
                    name: name.clone(),
                    data: Sop::var(sig_id, true),
                    direct_reg: Some(reg_idx),
                    oe: bundle.oe,
                    bidir_feedback_sig: bidir_pad_sigs.get(&name).copied(),
                    open_drain: false,
                    fast_slew: true,
                });
            }
        } else {
            if bundle.clk.is_some()
                || bundle.ce.is_some()
                || bundle.ar.is_some()
                || bundle.ap.is_some()
            {
                return Err(format!(
                    "control equation (.C/.CE/.AR/.AP) for '{name}' has no matching .D/.T/.L register equation"
                ));
            }
            if is_buried && bundle.oe.is_some() {
                return Err(format!(
                    "buried node '{name}' cannot specify an output enable (.OE) in .ob"
                ));
            }
            if is_buried {
                let sig_id = ir.intern_signal(&name, SignalKind::CombNode)?;
                ir.nodes.push(IrNode {
                    signal: sig_id,
                    expr: bundle.comb.unwrap_or_else(Sop::zero),
                });
            } else {
                let expr = bundle.comb.unwrap_or_else(Sop::zero);
                // If this output name is also referenced internally as a CombNode, keep an IrNode too
                let out_data = if let Some(&sig_id) = ir.signal_by_name.get(&name) {
                    if ir.signals[sig_id].kind == SignalKind::CombNode {
                        ir.nodes.push(IrNode {
                            signal: sig_id,
                            expr: expr.clone(),
                        });
                        Sop::var(sig_id, true)
                    } else {
                        expr
                    }
                } else {
                    expr
                };
                ir.outputs.push(IrOutput {
                    name: name.clone(),
                    data: out_data,
                    direct_reg: None,
                    oe: bundle.oe,
                    bidir_feedback_sig: bidir_pad_sigs.get(&name).copied(),
                    open_drain: false,
                    fast_slew: true,
                });
            }
        }
    }

    // Reject orphaned .FB/.Q feedback signals lacking a matching IrNode/IrRegister definition.
    let defined_nodes: BTreeSet<usize> = ir.nodes.iter().map(|n| n.signal).collect();
    let defined_regs: BTreeSet<usize> = ir.registers.iter().map(|r| r.signal).collect();
    for (sig_id, sig) in ir.signals.iter().enumerate() {
        match sig.kind {
            SignalKind::CombNode if !defined_nodes.contains(&sig_id) => {
                return Err(format!(
                    "orphaned feedback signal '{}' has no matching definition in .ob",
                    sig.name
                ));
            }
            SignalKind::Register if !defined_regs.contains(&sig_id) => {
                return Err(format!(
                    "orphaned register feedback '{}' has no matching .D/.T/.L definition in .ob",
                    sig.name
                ));
            }
            _ => {}
        }
    }

    for bname in bidir_pad_sigs.keys() {
        if !ir.outputs.iter().any(|o| o.name == *bname) {
            return Err(format!(
                "orphaned .PIN/.IO feedback '{bname}' has no matching output in .ob"
            ));
        }
    }
    for out in &ir.outputs {
        if ir.inputs.iter().any(|(in_name, _)| in_name == &out.name) {
            return Err(format!(
                "signal '{}' cannot be both an input and an output",
                out.name
            ));
        }
    }

    // Reject combinational cycles among IrNode definitions (e.g., `a = a`).
    let node_by_sig: BTreeMap<usize, usize> = ir
        .nodes
        .iter()
        .enumerate()
        .map(|(idx, n)| (n.signal, idx))
        .collect();
    let mut color = vec![0u8; ir.nodes.len()]; // 0 = unvisited, 1 = visiting, 2 = done
    for start in 0..ir.nodes.len() {
        if color[start] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, bool)> = vec![(start, false)];
        while let Some((nidx, done)) = stack.pop() {
            if done {
                color[nidx] = 2;
                continue;
            }
            if color[nidx] == 2 {
                continue;
            }
            color[nidx] = 1;
            stack.push((nidx, true));
            let mut mask = ir.nodes[nidx].expr.used_vars_mask();
            while let Some(dep) = mask.pop_first() {
                if let Some(&dep_idx) = node_by_sig.get(&dep) {
                    if color[dep_idx] == 1 {
                        return Err(format!(
                            "combinational cycle detected involving node '{}'",
                            ir.signals[ir.nodes[dep_idx].signal].name
                        ));
                    }
                    if color[dep_idx] == 0 {
                        stack.push((dep_idx, false));
                    }
                }
            }
        }
    }

    Ok(ir)
}
