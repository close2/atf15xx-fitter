//! Yosys JSON netlist front-end loader.
//!
//! Supports gate-level Yosys JSON output (`$_NOT_`, `$_BUF_`, `$_AND_`, `$_NAND_`, `$_OR_`,
//! `$_NOR_`, `$_XOR_`, `$_XNOR_`, `$_ANDNOT_`, `$_ORNOT_`, `$_MUX_`, `$sop`, `$_TBUF_`,
//! and all `$_DFF*` / `$_SDFF*` / `$_DFFE*` / `$_DFFSR*` / `$_DLATCH*` storage primitives).

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::ir::{CpldIr, Cube, IrNode, IrOutput, IrRegister, SignalKind, Sop, StorageKind};
use crate::opt::{and_sop, complement_sop, minimize_sop, or_sop, xor_sop};

/// Maximum product-term count allowed on a multi-fanout internal net before splitting it into
/// a dedicated buried `IrNode` to prevent exponential SOP blow-up across XOR/adder chains.
const NODE_SPLIT_CUBE_THRESHOLD: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum BitRef {
    Const0,
    Const1,
    ConstZ,
    Net(u64),
}

#[derive(Deserialize)]
struct YosysJson {
    modules: BTreeMap<String, YosysModule>,
}

#[derive(Deserialize)]
struct YosysModule {
    #[serde(default)]
    attributes: BTreeMap<String, serde_json::Value>,
    ports: BTreeMap<String, YosysPort>,
    #[serde(default)]
    cells: BTreeMap<String, YosysCell>,
    #[serde(default)]
    netnames: BTreeMap<String, YosysNetname>,
}

#[derive(Deserialize)]
struct YosysPort {
    direction: String,
    bits: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct YosysCell {
    #[serde(rename = "type")]
    cell_type: String,
    #[serde(default)]
    parameters: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    port_directions: BTreeMap<String, String>,
    connections: BTreeMap<String, Vec<serde_json::Value>>,
}

#[derive(Deserialize)]
struct YosysNetname {
    bits: Vec<serde_json::Value>,
    #[serde(default)]
    attributes: BTreeMap<String, serde_json::Value>,
}

fn parse_bit(v: &serde_json::Value) -> Result<BitRef, String> {
    if let Some(n) = v.as_u64() {
        Ok(BitRef::Net(n))
    } else if let Some(s) = v.as_str() {
        match s {
            "0" => Ok(BitRef::Const0),
            "1" => Ok(BitRef::Const1),
            "z" | "Z" | "x" | "X" => Ok(BitRef::ConstZ),
            _ => Err(format!("unrecognized Yosys bit literal '{s}'")),
        }
    } else {
        Err(format!("invalid Yosys bit value: {v}"))
    }
}

fn decode_param_u64(v: &serde_json::Value) -> u64 {
    if let Some(n) = v.as_u64() {
        n
    } else if let Some(s) = v.as_str() {
        if s.chars().all(|c| c == '0' || c == '1') && !s.is_empty() {
            u64::from_str_radix(s, 2).unwrap_or(0)
        } else {
            s.parse::<u64>().unwrap_or(0)
        }
    } else {
        0
    }
}

fn extract_pin_attr(attrs: &BTreeMap<String, serde_json::Value>) -> Option<u16> {
    for key in ["PIN", "pin", "LOC", "loc", "chip_pin", "CHIP_PIN"] {
        if let Some(val) = attrs.get(key) {
            if let Some(n) = val.as_u64() {
                if n > 0 {
                    return Some(n as u16);
                }
            } else if let Some(s) = val.as_str() {
                let trimmed = s.trim();
                // Could be Yosys binary bitstring if integer attribute e.g. "00001100"
                if trimmed.len() >= 8 && trimmed.chars().all(|c| c == '0' || c == '1') {
                    if let Ok(num) = u16::from_str_radix(trimmed, 2) {
                        if num > 0 && num <= 208 {
                            return Some(num);
                        }
                    }
                }
                let digits = trimmed.trim_start_matches(['P', 'p']);
                if let Ok(num) = digits.parse::<u16>() {
                    if num > 0 {
                        return Some(num);
                    }
                }
            }
        }
    }
    None
}

fn port_elem_name(port_name: &str, width: usize, idx: usize) -> String {
    if width == 1 {
        port_name.to_string()
    } else {
        format!("{port_name}[{idx}]")
    }
}

#[derive(Debug)]
struct SeqSpec {
    kind: StorageKind,
    clk_pos: bool,
    has_ce: bool,
    ce_pos: bool,
    has_ar: bool,
    ar_pos: bool,
    ar_val: Option<bool>,
    has_sr: bool, // $_DFFSR_ / $_DFFSRE_ with separate R and S ports
    sr_pos: (bool, bool),
}

fn classify_seq_cell(cell_type: &str) -> Option<SeqSpec> {
    if let Some(rest) = cell_type.strip_prefix("$_DFF_") {
        let chars: Vec<char> = rest.trim_end_matches('_').chars().collect();
        match chars.as_slice() {
            [c] => Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: *c == 'P',
                has_ce: false,
                ce_pos: true,
                has_ar: false,
                ar_pos: true,
                ar_val: None,
                has_sr: false,
                sr_pos: (true, true),
            }),
            [c, r, v] => Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: *c == 'P',
                has_ce: false,
                ce_pos: true,
                has_ar: true,
                ar_pos: *r == 'P',
                ar_val: Some(*v == '1'),
                has_sr: false,
                sr_pos: (true, true),
            }),
            _ => None,
        }
    } else if let Some(rest) = cell_type.strip_prefix("$_DFFE_") {
        let chars: Vec<char> = rest.trim_end_matches('_').chars().collect();
        match chars.as_slice() {
            [c, e] => Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: *c == 'P',
                has_ce: true,
                ce_pos: *e == 'P',
                has_ar: false,
                ar_pos: true,
                ar_val: None,
                has_sr: false,
                sr_pos: (true, true),
            }),
            [c, r, v, e] => Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: *c == 'P',
                has_ce: true,
                ce_pos: *e == 'P',
                has_ar: true,
                ar_pos: *r == 'P',
                ar_val: Some(*v == '1'),
                has_sr: false,
                sr_pos: (true, true),
            }),
            _ => None,
        }
    } else if let Some(rest) = cell_type.strip_prefix("$_DFFSR_") {
        let chars: Vec<char> = rest.trim_end_matches('_').chars().collect();
        if let [c, s, r] = chars.as_slice() {
            Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: *c == 'P',
                has_ce: false,
                ce_pos: true,
                has_ar: false,
                ar_pos: true,
                ar_val: None,
                has_sr: true,
                sr_pos: (*s == 'P', *r == 'P'),
            })
        } else {
            None
        }
    } else if let Some(rest) = cell_type.strip_prefix("$_DFFSRE_") {
        let chars: Vec<char> = rest.trim_end_matches('_').chars().collect();
        if let [c, s, r, e] = chars.as_slice() {
            Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: *c == 'P',
                has_ce: true,
                ce_pos: *e == 'P',
                has_ar: false,
                ar_pos: true,
                ar_val: None,
                has_sr: true,
                sr_pos: (*s == 'P', *r == 'P'),
            })
        } else {
            None
        }
    } else if let Some(rest) = cell_type.strip_prefix("$_DLATCH_") {
        let chars: Vec<char> = rest.trim_end_matches('_').chars().collect();
        match chars.as_slice() {
            [e] => Some(SeqSpec {
                kind: StorageKind::Latch,
                clk_pos: *e == 'P',
                has_ce: false,
                ce_pos: true,
                has_ar: false,
                ar_pos: true,
                ar_val: None,
                has_sr: false,
                sr_pos: (true, true),
            }),
            [e, r, v] => Some(SeqSpec {
                kind: StorageKind::Latch,
                clk_pos: *e == 'P',
                has_ce: false,
                ce_pos: true,
                has_ar: true,
                ar_pos: *r == 'P',
                ar_val: Some(*v == '1'),
                has_sr: false,
                sr_pos: (true, true),
            }),
            _ => None,
        }
    } else {
        None
    }
}

/// Load a Yosys JSON netlist into `CpldIr`.
pub fn parse_yosys_json(input: &str, top_override: Option<&str>) -> Result<CpldIr, String> {
    let parsed: YosysJson =
        serde_json::from_str(input).map_err(|e| format!("failed to parse Yosys JSON: {e}"))?;
    if parsed.modules.is_empty() {
        return Err("Yosys JSON contains no modules".to_string());
    }

    let (top_name, top_mod) = if let Some(want) = top_override {
        parsed
            .modules
            .get_key_value(want)
            .ok_or_else(|| format!("top module '{want}' not found in Yosys JSON"))?
    } else {
        parsed
            .modules
            .iter()
            .find(|(_, m)| {
                m.attributes
                    .get("top")
                    .map(|v| decode_param_u64(v) == 1)
                    .unwrap_or(false)
            })
            .or_else(|| {
                if parsed.modules.len() == 1 {
                    parsed.modules.iter().next()
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                "multiple modules in Yosys JSON and none marked (* top *); pass --top".to_string()
            })?
    };

    let mut ir = CpldIr::new(top_name.clone());

    // Extract single-bit pin attributes from netnames
    let mut net_pin_attrs: BTreeMap<u64, u16> = BTreeMap::new();
    let mut net_human_names: BTreeMap<u64, String> = BTreeMap::new();
    for (nname, ninfo) in &top_mod.netnames {
        if ninfo.bits.len() == 1 {
            if let Ok(BitRef::Net(nid)) = parse_bit(&ninfo.bits[0]) {
                if !nname.starts_with('$') || !net_human_names.contains_key(&nid) {
                    net_human_names.insert(nid, nname.clone());
                }
                if let Some(pin) = extract_pin_attr(&ninfo.attributes) {
                    net_pin_attrs.insert(nid, pin);
                }
            }
        }
    }

    let mut net_to_leaf_sig: BTreeMap<u64, usize> = BTreeMap::new();
    let mut bidir_ports: BTreeMap<u64, (String, usize)> = BTreeMap::new();
    let mut output_ports: Vec<(String, BitRef)> = Vec::new();

    // 1. Process module ports
    for (pname, port) in &top_mod.ports {
        let width = port.bits.len();
        for (bidx, bval) in port.bits.iter().enumerate() {
            let bref = parse_bit(bval)?;
            let elem_name = port_elem_name(pname, width, bidx);
            if let BitRef::Net(nid) = bref {
                if let Some(&pin) = net_pin_attrs.get(&nid) {
                    ir.pin_constraints.insert(elem_name.clone(), pin);
                }
            }
            match port.direction.as_str() {
                "input" => {
                    if let BitRef::Net(nid) = bref {
                        let sig_id = ir.intern_signal(&elem_name, SignalKind::InputPad)?;
                        if !ir.inputs.iter().any(|(_, s)| *s == sig_id) {
                            ir.inputs.push((elem_name, sig_id));
                        }
                        net_to_leaf_sig.insert(nid, sig_id);
                    }
                }
                "inout" => {
                    if let BitRef::Net(nid) = bref {
                        let pad_sig_name = format!("{elem_name}$pad");
                        let sig_id = ir.intern_signal(&pad_sig_name, SignalKind::InputPad)?;
                        bidir_ports.insert(nid, (elem_name.clone(), sig_id));
                        net_to_leaf_sig.insert(nid, sig_id);
                        output_ports.push((elem_name, bref));
                    }
                }
                "output" => {
                    output_ports.push((elem_name, bref));
                }
                other => return Err(format!("unsupported port direction '{other}' on '{pname}'")),
            }
        }
    }

    // 2. Classify cells into sequential elements, tri-state drivers, and combinational gates
    let mut comb_drivers: BTreeMap<u64, (&str, &YosysCell)> = BTreeMap::new();
    let mut tbuf_drivers: BTreeMap<u64, Vec<(BitRef, BitRef)>> = BTreeMap::new();
    let mut seq_cells: Vec<(String, u64, &YosysCell, SeqSpec)> = Vec::new();
    let mut s_dff_cells: Vec<(String, u64, &YosysCell)> = Vec::new();
    let mut fanout_count: BTreeMap<u64, usize> = BTreeMap::new();

    let mut output_net_ids: BTreeSet<u64> = BTreeSet::new();
    for (_, bref) in &output_ports {
        if let BitRef::Net(nid) = bref {
            *fanout_count.entry(*nid).or_insert(0) += 1;
            output_net_ids.insert(*nid);
        }
    }

    for (cname, cell) in &top_mod.cells {
        for (p, bits) in &cell.connections {
            let is_out = cell
                .port_directions
                .get(p)
                .map(|d| d == "output")
                .unwrap_or(matches!(p.as_str(), "Y" | "Q"));
            if !is_out {
                for b in bits {
                    if let Ok(BitRef::Net(nid)) = parse_bit(b) {
                        *fanout_count.entry(nid).or_insert(0) += 1;
                    }
                }
            }
        }

        if let Some(spec) = classify_seq_cell(&cell.cell_type) {
            let q_bit = parse_bit(&cell.connections["Q"][0])?;
            let BitRef::Net(q_nid) = q_bit else {
                continue;
            };
            let reg_name = net_human_names
                .get(&q_nid)
                .cloned()
                .unwrap_or_else(|| cname.clone());
            let sig_id = ir.intern_signal(&reg_name, SignalKind::Register)?;
            net_to_leaf_sig.insert(q_nid, sig_id);
            seq_cells.push((reg_name, q_nid, cell, spec));
        } else if cell.cell_type.starts_with("$_SDFF") {
            let q_bit = parse_bit(&cell.connections["Q"][0])?;
            let BitRef::Net(q_nid) = q_bit else {
                continue;
            };
            let reg_name = net_human_names
                .get(&q_nid)
                .cloned()
                .unwrap_or_else(|| cname.clone());
            let sig_id = ir.intern_signal(&reg_name, SignalKind::Register)?;
            net_to_leaf_sig.insert(q_nid, sig_id);
            s_dff_cells.push((reg_name, q_nid, cell));
        } else if cell.cell_type == "$_TBUF_" || cell.cell_type == "$tribuf" {
            let y_bit = parse_bit(&cell.connections["Y"][0])?;
            if let BitRef::Net(y_nid) = y_bit {
                let a_bit = parse_bit(&cell.connections["A"][0])?;
                let e_key = if cell.connections.contains_key("E") {
                    "E"
                } else {
                    "EN"
                };
                let e_bit = parse_bit(&cell.connections[e_key][0])?;
                tbuf_drivers.entry(y_nid).or_default().push((a_bit, e_bit));
            }
        } else {
            let y_conn = cell.connections.get("Y").or_else(|| cell.connections.get("Q"));
            let Some(y_bits) = y_conn else {
                return Err(format!(
                    "unsupported multi-output or blackbox Yosys cell '{}' of type '{}'",
                    cname, cell.cell_type
                ));
            };
            if y_bits.len() != 1 {
                return Err(format!(
                    "unsupported wide cell '{}' of type '{}' (run `synth -flatten; simplemap` in Yosys first)",
                    cname, cell.cell_type
                ));
            }
            if let BitRef::Net(y_nid) = parse_bit(&y_bits[0])? {
                comb_drivers.insert(y_nid, (cname.as_str(), cell));
            }
        }
    }

    // Track nets feeding multiplicative gate inputs (AND/XOR/MUX-S) so deep fanout==1 ripple-comparator
    // chains split cleanly before flattening exponentially into >200-cube SOPs, without breaking
    // additive OR trees or D->T cancellable XOR-into-MUX register cones.
    let mut mult_input_nets: BTreeSet<u64> = BTreeSet::new();
    for &(_, cell) in comb_drivers.values() {
        let ct = cell.cell_type.as_str();
        let is_mult = matches!(
            ct,
            "$_AND_"
                | "$and"
                | "$logic_and"
                | "$_NAND_"
                | "$_ANDNOT_"
                | "$_ORNOT_"
                | "$_XOR_"
                | "$xor"
                | "$_XNOR_"
                | "$xnor"
        );
        let is_mux = matches!(ct, "$_MUX_" | "$mux");
        if !is_mult && !is_mux {
            continue;
        }
        for (p, bits) in &cell.connections {
            let is_out = cell
                .port_directions
                .get(p)
                .map(|d| d == "output")
                .unwrap_or(matches!(p.as_str(), "Y" | "Q"));
            if !is_out && (is_mult || p == "S") {
                for b in bits {
                    if let Ok(BitRef::Net(in_nid)) = parse_bit(b) {
                        mult_input_nets.insert(in_nid);
                    }
                }
            }
        }
    }

    // 3. Recursive memoized SOP builder with cycle detection & multi-fanout node splitting
    struct ConeBuilder<'a> {
        ir: &'a mut CpldIr,
        comb_drivers: &'a BTreeMap<u64, (&'a str, &'a YosysCell)>,
        net_to_leaf_sig: &'a BTreeMap<u64, usize>,
        net_human_names: &'a BTreeMap<u64, String>,
        fanout_count: &'a BTreeMap<u64, usize>,
        output_net_ids: &'a BTreeSet<u64>,
        mult_input_nets: &'a BTreeSet<u64>,
        memo: BTreeMap<u64, Sop>,
        visiting: BTreeSet<u64>,
    }

    impl<'a> ConeBuilder<'a> {
        fn eval_bit(&mut self, b: BitRef) -> Result<Sop, String> {
            match b {
                BitRef::Const0 | BitRef::ConstZ => Ok(Sop::zero()),
                BitRef::Const1 => Ok(Sop::one()),
                BitRef::Net(nid) => self.eval_net(nid),
            }
        }

        fn eval_net(&mut self, nid: u64) -> Result<Sop, String> {
            if let Some(cached) = self.memo.get(&nid) {
                return Ok(cached.clone());
            }
            // Note: for pure output nets that are NOT bidir, check comb_drivers before leaf_sig;
            // for bidir ports driven by $_TBUF_, reading `nid` inside logic reads the pad leaf_sig!
            if let Some(&sig_id) = self.net_to_leaf_sig.get(&nid) {
                if !self.comb_drivers.contains_key(&nid) {
                    return Ok(Sop::var(sig_id, true));
                }
            }
            let Some(&(cname, cell)) = self.comb_drivers.get(&nid) else {
                return Err(format!("undriven net #{nid} in Yosys JSON"));
            };
            if !self.visiting.insert(nid) {
                return Err(format!("combinational loop detected at net #{nid} ({cname})"));
            }

            let get1 = |port: &str| -> Result<BitRef, String> {
                let v = cell
                    .connections
                    .get(port)
                    .and_then(|arr| arr.first())
                    .ok_or_else(|| format!("cell '{cname}' ({}) missing port '{port}'", cell.cell_type))?;
                parse_bit(v)
            };

            let raw_sop = match cell.cell_type.as_str() {
                "$_BUF_" | "$pos" => self.eval_bit(get1("A")?)?,
                "$_NOT_" | "$not" | "$logic_not" => {
                    let a = self.eval_bit(get1("A")?)?;
                    complement_sop(&a)
                }
                "$_AND_" | "$and" | "$logic_and" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    and_sop(&a, &b)
                }
                "$_NAND_" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    complement_sop(&and_sop(&a, &b))
                }
                "$_OR_" | "$or" | "$logic_or" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    or_sop(&a, &b)
                }
                "$_NOR_" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    complement_sop(&or_sop(&a, &b))
                }
                "$_ANDNOT_" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    and_sop(&a, &complement_sop(&b))
                }
                "$_ORNOT_" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    or_sop(&a, &complement_sop(&b))
                }
                "$_XOR_" | "$xor" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    xor_sop(&a, &b)
                }
                "$_XNOR_" | "$xnor" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    complement_sop(&xor_sop(&a, &b))
                }
                "$_MUX_" | "$mux" => {
                    let a = self.eval_bit(get1("A")?)?;
                    let b = self.eval_bit(get1("B")?)?;
                    let s = self.eval_bit(get1("S")?)?;
                    let not_s = complement_sop(&s);
                    or_sop(&and_sop(&not_s, &a), &and_sop(&s, &b))
                }
                "$sop" => {
                    let width = decode_param_u64(&cell.parameters["WIDTH"]) as usize;
                    let depth = decode_param_u64(&cell.parameters["DEPTH"]) as usize;
                    let table_str = cell.parameters["TABLE"]
                        .as_str()
                        .ok_or("$sop TABLE parameter must be bitstring")?;
                    // Yosys bitstring is MSB-first; reverse so index `2*(row*width + i)` is bit 0
                    let tbits: Vec<char> = table_str.chars().rev().collect();
                    let a_bits = &cell.connections["A"];
                    let mut in_sops = Vec::with_capacity(width);
                    let mut inv_sops = Vec::with_capacity(width);
                    for i in 0..width {
                        let s = self.eval_bit(parse_bit(&a_bits[i])?)?;
                        inv_sops.push(complement_sop(&s));
                        in_sops.push(s);
                    }
                    let mut total = Sop::zero();
                    for r in 0..depth {
                        let mut prod = Sop::one();
                        for i in 0..width {
                            let base = 2 * (r * width + i);
                            let b0 = tbits.get(base).copied().unwrap_or('0') == '1';
                            let b1 = tbits.get(base + 1).copied().unwrap_or('0') == '1';
                            match (b0, b1) {
                                (true, false) => prod = and_sop(&prod, &inv_sops[i]),
                                (false, true) => prod = and_sop(&prod, &in_sops[i]),
                                (false, false) => {} // don't-care ('-')
                                (true, true) => {
                                    prod = Sop::zero();
                                    break;
                                }
                            }
                        }
                        total = or_sop(&total, &prod);
                    }
                    total
                }
                other => {
                    return Err(format!(
                        "unsupported Yosys cell type '{other}' on cell '{cname}' (run `simplemap` in Yosys)"
                    ));
                }
            };

            self.visiting.remove(&nid);
            let mut min_sop = minimize_sop(&raw_sop);

            let fanout = self.fanout_count.get(&nid).copied().unwrap_or(0);
            let split_because_output =
                self.output_net_ids.contains(&nid) && min_sop.cubes.len() >= 3;
            let split_because_deep_chain = self.mult_input_nets.contains(&nid)
                && min_sop.cubes.len() >= 11
                && minimize_sop(&complement_sop(&min_sop)).cubes.len() >= 11;
            if (fanout > 1
                && (min_sop.cubes.len() >= NODE_SPLIT_CUBE_THRESHOLD || split_because_output))
                || split_because_deep_chain
            {
                let node_name = self
                    .net_human_names
                    .get(&nid)
                    .cloned()
                    .unwrap_or_else(|| format!("$n{nid}"));
                let sig_id = self.ir.intern_signal(&node_name, SignalKind::CombNode)?;
                self.ir.nodes.push(IrNode {
                    signal: sig_id,
                    expr: min_sop,
                });
                min_sop = Sop::var(sig_id, true);
            }

            self.memo.insert(nid, min_sop.clone());
            Ok(min_sop)
        }
    }

    // Populate sequential elements and outputs using ConeBuilder
    let mut reg_by_net: BTreeMap<u64, usize> = BTreeMap::new();
    {
        let mut builder = ConeBuilder {
            ir: &mut ir,
            comb_drivers: &comb_drivers,
            net_to_leaf_sig: &net_to_leaf_sig,
            net_human_names: &net_human_names,
            fanout_count: &fanout_count,
            output_net_ids: &output_net_ids,
            mult_input_nets: &mult_input_nets,
            memo: BTreeMap::new(),
            visiting: BTreeSet::new(),
        };

        for (reg_name, q_nid, cell, spec) in seq_cells {
            let d_bit = parse_bit(&cell.connections["D"][0])?;
            let d_sop = builder.eval_bit(d_bit)?;

            let clk_port = if cell.connections.contains_key("C") {
                "C"
            } else {
                "E"
            };
            let raw_clk = builder.eval_bit(parse_bit(&cell.connections[clk_port][0])?)?;
            let clk_sop = if spec.clk_pos {
                raw_clk
            } else {
                complement_sop(&raw_clk)
            };

            let ce = if spec.has_ce {
                let raw_e = builder.eval_bit(parse_bit(&cell.connections["E"][0])?)?;
                Some(if spec.ce_pos {
                    raw_e
                } else {
                    complement_sop(&raw_e)
                })
            } else {
                None
            };

            let (ar, ap) = if spec.has_sr {
                let raw_s = builder.eval_bit(parse_bit(&cell.connections["S"][0])?)?;
                let raw_r = builder.eval_bit(parse_bit(&cell.connections["R"][0])?)?;
                let s_sop = if spec.sr_pos.0 {
                    raw_s
                } else {
                    complement_sop(&raw_s)
                };
                let r_sop = if spec.sr_pos.1 {
                    raw_r
                } else {
                    complement_sop(&raw_r)
                };
                (
                    if r_sop.is_zero() { None } else { Some(r_sop) },
                    if s_sop.is_zero() { None } else { Some(s_sop) },
                )
            } else if spec.has_ar {
                let raw_r = builder.eval_bit(parse_bit(&cell.connections["R"][0])?)?;
                let r_sop = if spec.ar_pos {
                    raw_r
                } else {
                    complement_sop(&raw_r)
                };
                if spec.ar_val == Some(true) {
                    (None, if r_sop.is_zero() { None } else { Some(r_sop) })
                } else {
                    (if r_sop.is_zero() { None } else { Some(r_sop) }, None)
                }
            } else {
                (None, None)
            };

            let fast_input_pad = if let BitRef::Net(d_nid) = d_bit {
                builder
                    .ir
                    .inputs
                    .iter()
                    .find_map(|(iname, isig)| {
                        if builder.net_to_leaf_sig.get(&d_nid) == Some(isig)
                            && !builder.comb_drivers.contains_key(&d_nid)
                        {
                            Some(iname.clone())
                        } else {
                            None
                        }
                    })
            } else {
                None
            };

            let sig_id = builder.ir.signal_by_name[&reg_name];
            let reg_idx = builder.ir.registers.len();
            builder.ir.registers.push(IrRegister {
                signal: sig_id,
                kind: spec.kind,
                data: d_sop,
                clk: clk_sop,
                ce,
                ar,
                ap,
                init: false,
                fast_input_pad,
            });
            reg_by_net.insert(q_nid, reg_idx);
        }

        // Synchronous reset flip-flops ($_SDFF* / $_SDFFE*): fold synchronous reset into D/CE mux
        for (reg_name, q_nid, cell) in s_dff_cells {
            let suffix = cell
                .cell_type
                .trim_start_matches("$_SDFF")
                .trim_end_matches('_');
            let has_ce = suffix.starts_with("E_") || suffix.starts_with("CE_");
            let clean = suffix
                .trim_start_matches("CE_")
                .trim_start_matches("E_")
                .trim_start_matches('_');
            let chars: Vec<char> = clean.chars().collect();
            if chars.len() < 3 {
                return Err(format!("unrecognized SDFF variant '{}'", cell.cell_type));
            }
            let clk_pos = chars[0] == 'P';
            let rst_pos = chars[1] == 'P';
            let rst_val = chars[2] == '1';
            let ce_pos = chars.get(3).map(|&c| c == 'P').unwrap_or(true);
            let ce_before_rst = cell.cell_type.starts_with("$_SDFFCE_");

            let raw_d = builder.eval_bit(parse_bit(&cell.connections["D"][0])?)?;
            let raw_c = builder.eval_bit(parse_bit(&cell.connections["C"][0])?)?;
            let clk_sop = if clk_pos { raw_c } else { complement_sop(&raw_c) };
            let raw_r = builder.eval_bit(parse_bit(&cell.connections["R"][0])?)?;
            let r_sop = if rst_pos { raw_r } else { complement_sop(&raw_r) };

            let d_with_rst = if rst_val {
                or_sop(&raw_d, &r_sop)
            } else {
                and_sop(&raw_d, &complement_sop(&r_sop))
            };
            let d_min = minimize_sop(&d_with_rst);

            let ce = if has_ce {
                let raw_e = builder.eval_bit(parse_bit(&cell.connections["E"][0])?)?;
                let e_sop = if ce_pos { raw_e } else { complement_sop(&raw_e) };
                let eff_ce = if ce_before_rst {
                    e_sop
                } else {
                    minimize_sop(&or_sop(&e_sop, &r_sop))
                };
                Some(eff_ce)
            } else {
                None
            };

            let sig_id = builder.ir.signal_by_name[&reg_name];
            let reg_idx = builder.ir.registers.len();
            builder.ir.registers.push(IrRegister {
                signal: sig_id,
                kind: StorageKind::Dff,
                data: d_min,
                clk: clk_sop,
                ce,
                ar: None,
                ap: None,
                init: false,
                fast_input_pad: None,
            });
            reg_by_net.insert(q_nid, reg_idx);
        }

        // Module outputs & bidirectional pins
        for (out_name, bref) in output_ports {
            match bref {
                BitRef::Const0 => {
                    builder.ir.outputs.push(IrOutput {
                        name: out_name,
                        data: Sop::zero(),
                        direct_reg: None,
                        oe: None,
                        bidir_feedback_sig: None,
                        open_drain: false,
                        fast_slew: true,
                    });
                }
                BitRef::Const1 => {
                    builder.ir.outputs.push(IrOutput {
                        name: out_name,
                        data: Sop::one(),
                        direct_reg: None,
                        oe: None,
                        bidir_feedback_sig: None,
                        open_drain: false,
                        fast_slew: true,
                    });
                }
                BitRef::ConstZ => {
                    builder.ir.outputs.push(IrOutput {
                        name: out_name,
                        data: Sop::zero(),
                        direct_reg: None,
                        oe: Some(Sop::zero()),
                        bidir_feedback_sig: None,
                        open_drain: false,
                        fast_slew: true,
                    });
                }
                BitRef::Net(nid) => {
                    let bidir_fb = bidir_ports.get(&nid).map(|(_, s)| *s);
                    if let Some(tbufs) = tbuf_drivers.get(&nid) {
                        if tbufs.len() == 1 {
                            let (a_bit, e_bit) = tbufs[0];
                            let direct_reg = if let BitRef::Net(a_nid) = a_bit {
                                reg_by_net.get(&a_nid).copied()
                            } else {
                                None
                            };
                            let data_sop = builder.eval_bit(a_bit)?;
                            let oe_sop = builder.eval_bit(e_bit)?;
                            builder.ir.outputs.push(IrOutput {
                                name: out_name,
                                data: data_sop,
                                direct_reg,
                                oe: Some(oe_sop),
                                bidir_feedback_sig: bidir_fb,
                                open_drain: false,
                                fast_slew: true,
                            });
                        } else {
                            // Multiple tri-state drivers muxed onto one output pad
                            let mut combined_data = Sop::zero();
                            let mut combined_oe = Sop::zero();
                            for &(a_bit, e_bit) in tbufs {
                                let a_sop = builder.eval_bit(a_bit)?;
                                let e_sop = builder.eval_bit(e_bit)?;
                                combined_data = or_sop(&combined_data, &and_sop(&a_sop, &e_sop));
                                combined_oe = or_sop(&combined_oe, &e_sop);
                            }
                            builder.ir.outputs.push(IrOutput {
                                name: out_name,
                                data: minimize_sop(&combined_data),
                                direct_reg: None,
                                oe: Some(minimize_sop(&combined_oe)),
                                bidir_feedback_sig: bidir_fb,
                                open_drain: false,
                                fast_slew: true,
                            });
                        }
                    } else if bidir_fb.is_some() && !comb_drivers.contains_key(&nid) && !reg_by_net.contains_key(&nid) {
                        // Inout port used purely as input (undriven internally)
                        builder.ir.outputs.push(IrOutput {
                            name: out_name,
                            data: Sop::zero(),
                            direct_reg: None,
                            oe: Some(Sop::zero()),
                            bidir_feedback_sig: bidir_fb,
                            open_drain: false,
                            fast_slew: true,
                        });
                    } else {
                        let direct_reg = reg_by_net.get(&nid).copied();
                        let data_sop = builder.eval_net(nid)?;
                        builder.ir.outputs.push(IrOutput {
                            name: out_name,
                            data: data_sop,
                            direct_reg,
                            oe: None,
                            bidir_feedback_sig: bidir_fb,
                            open_drain: false,
                            fast_slew: true,
                        });
                    }
                }
            }
        }
    }

    // Remove unused literal warnings cleanly via Cube check
    let _ = Cube::tautology();

    Ok(ir)
}
