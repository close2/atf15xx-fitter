//! Yosys JSON netlist front-end loader.
//!
//! Supports gate-level Yosys JSON output (`$_NOT_`, `$_BUF_`, `$_AND_`, `$_NAND_`, `$_OR_`,
//! `$_NOR_`, `$_XOR_`, `$_XNOR_`, `$_ANDNOT_`, `$_ORNOT_`, `$_MUX_`, `$sop`, `$_TBUF_`,
//! and all `$_DFF*` / `$_SDFF*` / `$_DFFE*` / `$_DFFSR*` / `$_DLATCH*` storage primitives).

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::ir::{CpldIr, Cube, IrNode, IrOutput, IrRegister, MAX_SIGNALS, SignalKind, Sop, StorageKind};
use crate::opt::{
    MAX_SOP_CUBE_CAP, absorb_cubes, minimize_sop, try_and_sop, try_complement_sop, try_or_sop,
    try_xor_sop,
};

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

fn try_decode_param_u64(cname: &str, param: &str, v: &serde_json::Value) -> Result<u64, String> {
    if let Some(n) = v.as_u64() {
        Ok(n)
    } else if let Some(s) = v.as_str() {
        if !s.is_empty() && s.chars().all(|c| c == '0' || c == '1') {
            u64::from_str_radix(s, 2)
                .map_err(|_| format!("cell '{cname}' parameter '{param}' exceeds 64 bits"))
        } else {
            s.parse::<u64>()
                .map_err(|_| format!("cell '{cname}' invalid integer parameter '{param}': '{s}'"))
        }
    } else {
        Err(format!("cell '{cname}' invalid integer parameter '{param}': {v}"))
    }
}

fn decode_param_u64(v: &serde_json::Value) -> u64 {
    try_decode_param_u64("", "", v).unwrap_or(0)
}

fn conn_bit(cname: &str, cell: &YosysCell, port: &str) -> Result<BitRef, String> {
    let arr = cell
        .connections
        .get(port)
        .ok_or_else(|| format!("cell '{cname}' ({}) missing port '{port}'", cell.cell_type))?;
    if arr.len() != 1 {
        return Err(format!(
            "cell '{cname}' ({}) port '{port}' expected width 1, got {}",
            cell.cell_type,
            arr.len()
        ));
    }
    parse_bit(&arr[0])
}

fn conn_bits(cname: &str, cell: &YosysCell, port: &str) -> Result<Vec<BitRef>, String> {
    let arr = cell
        .connections
        .get(port)
        .ok_or_else(|| format!("cell '{cname}' ({}) missing port '{port}'", cell.cell_type))?;
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        out.push(parse_bit(v)?);
    }
    Ok(out)
}

fn param_u64(cname: &str, cell: &YosysCell, param: &str) -> Result<u64, String> {
    let v = cell
        .parameters
        .get(param)
        .ok_or_else(|| format!("cell '{cname}' ({}) missing parameter '{param}'", cell.cell_type))?;
    try_decode_param_u64(cname, param, v)
}

fn extract_pin_attr(attrs: &BTreeMap<String, serde_json::Value>) -> Option<u16> {
    for key in ["PIN", "pin", "LOC", "loc", "chip_pin", "CHIP_PIN"] {
        if let Some(val) = attrs.get(key) {
            if let Some(n) = val.as_u64() {
                if let Ok(p) = u16::try_from(n) {
                    if p > 0 {
                        return Some(p);
                    }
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

fn parse_pol(c: char) -> Option<bool> {
    match c {
        'P' => Some(true),
        'N' => Some(false),
        _ => None,
    }
}

fn parse_rst_val(c: char) -> Option<bool> {
    match c {
        '1' => Some(true),
        '0' => Some(false),
        _ => None,
    }
}

fn classify_seq_cell(cell_type: &str) -> Option<SeqSpec> {
    if let Some(rest) = cell_type.strip_prefix("$_DFF_") {
        let chars: Vec<char> = rest.strip_suffix('_')?.chars().collect();
        match chars.as_slice() {
            [c] => Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: parse_pol(*c)?,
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
                clk_pos: parse_pol(*c)?,
                has_ce: false,
                ce_pos: true,
                has_ar: true,
                ar_pos: parse_pol(*r)?,
                ar_val: Some(parse_rst_val(*v)?),
                has_sr: false,
                sr_pos: (true, true),
            }),
            _ => None,
        }
    } else if let Some(rest) = cell_type.strip_prefix("$_DFFE_") {
        let chars: Vec<char> = rest.strip_suffix('_')?.chars().collect();
        match chars.as_slice() {
            [c, e] => Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: parse_pol(*c)?,
                has_ce: true,
                ce_pos: parse_pol(*e)?,
                has_ar: false,
                ar_pos: true,
                ar_val: None,
                has_sr: false,
                sr_pos: (true, true),
            }),
            [c, r, v, e] => Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: parse_pol(*c)?,
                has_ce: true,
                ce_pos: parse_pol(*e)?,
                has_ar: true,
                ar_pos: parse_pol(*r)?,
                ar_val: Some(parse_rst_val(*v)?),
                has_sr: false,
                sr_pos: (true, true),
            }),
            _ => None,
        }
    } else if let Some(rest) = cell_type.strip_prefix("$_DFFSR_") {
        let chars: Vec<char> = rest.strip_suffix('_')?.chars().collect();
        if let [c, s, r] = chars.as_slice() {
            Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: parse_pol(*c)?,
                has_ce: false,
                ce_pos: true,
                has_ar: false,
                ar_pos: true,
                ar_val: None,
                has_sr: true,
                sr_pos: (parse_pol(*s)?, parse_pol(*r)?),
            })
        } else {
            None
        }
    } else if let Some(rest) = cell_type.strip_prefix("$_DFFSRE_") {
        let chars: Vec<char> = rest.strip_suffix('_')?.chars().collect();
        if let [c, s, r, e] = chars.as_slice() {
            Some(SeqSpec {
                kind: StorageKind::Dff,
                clk_pos: parse_pol(*c)?,
                has_ce: true,
                ce_pos: parse_pol(*e)?,
                has_ar: false,
                ar_pos: true,
                ar_val: None,
                has_sr: true,
                sr_pos: (parse_pol(*s)?, parse_pol(*r)?),
            })
        } else {
            None
        }
    } else if let Some(rest) = cell_type.strip_prefix("$_DLATCH_") {
        let chars: Vec<char> = rest.strip_suffix('_')?.chars().collect();
        match chars.as_slice() {
            [e] => Some(SeqSpec {
                kind: StorageKind::Latch,
                clk_pos: parse_pol(*e)?,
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
                clk_pos: parse_pol(*e)?,
                has_ce: false,
                ce_pos: true,
                has_ar: true,
                ar_pos: parse_pol(*r)?,
                ar_val: Some(parse_rst_val(*v)?),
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

    // Extract single-bit pin attributes, human names, and register init attributes from netnames
    let mut net_pin_attrs: BTreeMap<u64, u16> = BTreeMap::new();
    let mut net_human_names: BTreeMap<u64, String> = BTreeMap::new();
    let mut net_init_attrs: BTreeMap<u64, bool> = BTreeMap::new();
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
        } else if !nname.starts_with('$') {
            for (bidx, bval) in ninfo.bits.iter().enumerate() {
                if let Ok(BitRef::Net(nid)) = parse_bit(bval) {
                    net_human_names
                        .entry(nid)
                        .or_insert_with(|| format!("{nname}[{bidx}]"));
                }
            }
        }
        if let Some(init_val) = ninfo.attributes.get("init") {
            if let Some(s) = init_val.as_str() {
                // Yosys bitstrings are MSB-first: reverse to index LSB `bits[0]` first.
                for (bidx, ch) in s.chars().rev().enumerate() {
                    if bidx >= ninfo.bits.len() {
                        break;
                    }
                    if let Ok(BitRef::Net(nid)) = parse_bit(&ninfo.bits[bidx]) {
                        match ch {
                            '0' => {
                                net_init_attrs.insert(nid, false);
                            }
                            '1' => {
                                net_init_attrs.insert(nid, true);
                            }
                            _ => {}
                        }
                    }
                }
            } else if let Some(n) = init_val.as_u64() {
                for (bidx, bval) in ninfo.bits.iter().enumerate().take(64) {
                    if let Ok(BitRef::Net(nid)) = parse_bit(bval) {
                        net_init_attrs.insert(nid, ((n >> bidx) & 1) != 0);
                    }
                }
            }
        }
    }

    let mut net_to_leaf_sig: BTreeMap<u64, usize> = BTreeMap::new();
    let mut input_net_sig: BTreeMap<u64, usize> = BTreeMap::new();
    let mut bidir_ports: BTreeMap<u64, (String, usize)> = BTreeMap::new();
    let mut output_ports: Vec<(String, BitRef, bool)> = Vec::new();

    // 1. Process module ports in two passes: register all primary inputs first so
    //    synthetic `<inout>$pad` feedback names and input-net short checks never depend
    //    on port iteration order.
    let mut seen_port_names: BTreeSet<String> = BTreeSet::new();
    let mut deferred_ports: Vec<(&str, String, BitRef)> = Vec::new();
    for (pname, port) in &top_mod.ports {
        let width = port.bits.len();
        for (bidx, bval) in port.bits.iter().enumerate() {
            let bref = parse_bit(bval)?;
            let elem_name = port_elem_name(pname, width, bidx);
            if !seen_port_names.insert(elem_name.clone()) {
                return Err(format!("duplicate port name '{elem_name}' in Yosys JSON"));
            }
            if let BitRef::Net(nid) = bref {
                if let Some(&pin) = net_pin_attrs.get(&nid) {
                    ir.pin_constraints.insert(elem_name.clone(), pin);
                }
            }
            match port.direction.as_str() {
                "input" => {
                    let BitRef::Net(nid) = bref else {
                        return Err(format!("constant-bit input port '{elem_name}' is not supported"));
                    };
                    if input_net_sig.contains_key(&nid) {
                        return Err(format!(
                            "multiple input ports shorted to the same net #{nid} ('{elem_name}')"
                        ));
                    }
                    let sig_id = ir.intern_signal(&elem_name, SignalKind::InputPad)?;
                    if !ir.inputs.iter().any(|(_, s)| *s == sig_id) {
                        ir.inputs.push((elem_name, sig_id));
                    }
                    input_net_sig.insert(nid, sig_id);
                    net_to_leaf_sig.insert(nid, sig_id);
                }
                "inout" | "output" => {
                    deferred_ports.push((port.direction.as_str(), elem_name, bref));
                }
                other => return Err(format!("unsupported port direction '{other}' on '{pname}'")),
            }
        }
    }
    for (dir, elem_name, bref) in deferred_ports {
        match dir {
            "inout" => {
                let BitRef::Net(nid) = bref else {
                    return Err(format!("constant-bit inout port '{elem_name}' is not supported"));
                };
                if bidir_ports.contains_key(&nid) {
                    return Err(format!(
                        "multiple inout ports shorted to the same net #{nid} ('{elem_name}')"
                    ));
                }
                let pad_sig_name = format!("{elem_name}$pad");
                let sig_id =
                    ir.intern_unique_signal(&pad_sig_name, SignalKind::InputPad, nid)?;
                bidir_ports.insert(nid, (elem_name.clone(), sig_id));
                if !input_net_sig.contains_key(&nid) {
                    net_to_leaf_sig.insert(nid, sig_id);
                }
                output_ports.push((elem_name, bref, true));
            }
            "output" => {
                output_ports.push((elem_name, bref, false));
            }
            _ => unreachable!(),
        }
    }

    // 2. Classify cells into sequential elements, tri-state drivers, and combinational gates
    let mut comb_drivers: BTreeMap<u64, (&str, &YosysCell)> = BTreeMap::new();
    let mut tbuf_drivers: BTreeMap<u64, Vec<(BitRef, BitRef)>> = BTreeMap::new();
    let mut seq_cells: Vec<(usize, u64, &str, &YosysCell, SeqSpec)> = Vec::new();
    let mut s_dff_cells: Vec<(usize, u64, &str, &YosysCell)> = Vec::new();
    let mut seq_driven_nets: BTreeSet<u64> = BTreeSet::new();
    let mut fanout_count: BTreeMap<u64, usize> = BTreeMap::new();

    let mut output_net_ids: BTreeSet<u64> = BTreeSet::new();
    for (_, bref, _) in &output_ports {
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
            let q_bit = conn_bit(cname, cell, "Q")?;
            let BitRef::Net(q_nid) = q_bit else {
                continue;
            };
            if input_net_sig.contains_key(&q_nid)
                || !seq_driven_nets.insert(q_nid)
                || comb_drivers.contains_key(&q_nid)
                || tbuf_drivers.contains_key(&q_nid)
            {
                return Err(format!("multiple drivers on net #{q_nid} (cell '{cname}')"));
            }
            let reg_name = net_human_names
                .get(&q_nid)
                .cloned()
                .unwrap_or_else(|| cname.clone());
            let sig_id = ir.intern_unique_signal(&reg_name, SignalKind::Register, q_nid)?;
            net_to_leaf_sig.insert(q_nid, sig_id);
            seq_cells.push((sig_id, q_nid, cname.as_str(), cell, spec));
        } else if cell.cell_type.starts_with("$_SDFF") {
            let q_bit = conn_bit(cname, cell, "Q")?;
            let BitRef::Net(q_nid) = q_bit else {
                continue;
            };
            if input_net_sig.contains_key(&q_nid)
                || !seq_driven_nets.insert(q_nid)
                || comb_drivers.contains_key(&q_nid)
                || tbuf_drivers.contains_key(&q_nid)
            {
                return Err(format!("multiple drivers on net #{q_nid} (cell '{cname}')"));
            }
            let reg_name = net_human_names
                .get(&q_nid)
                .cloned()
                .unwrap_or_else(|| cname.clone());
            let sig_id = ir.intern_unique_signal(&reg_name, SignalKind::Register, q_nid)?;
            net_to_leaf_sig.insert(q_nid, sig_id);
            s_dff_cells.push((sig_id, q_nid, cname.as_str(), cell));
        } else if cell.cell_type == "$_TBUF_" || cell.cell_type == "$tribuf" {
            let y_bits = conn_bits(cname, cell, "Y")?;
            let a_bits = conn_bits(cname, cell, "A")?;
            if y_bits.is_empty() || a_bits.len() != y_bits.len() {
                return Err(format!(
                    "tri-state cell '{cname}' ({}) port width mismatch (A={}, Y={})",
                    cell.cell_type,
                    a_bits.len(),
                    y_bits.len()
                ));
            }
            let e_key = if cell.connections.contains_key("E") {
                "E"
            } else {
                "EN"
            };
            let e_bit = conn_bit(cname, cell, e_key)?;
            for (y_bit, a_bit) in y_bits.into_iter().zip(a_bits.into_iter()) {
                if let BitRef::Net(y_nid) = y_bit {
                    if input_net_sig.contains_key(&y_nid)
                        || comb_drivers.contains_key(&y_nid)
                        || seq_driven_nets.contains(&y_nid)
                    {
                        return Err(format!("multiple drivers on net #{y_nid} (cell '{cname}')"));
                    }
                    tbuf_drivers.entry(y_nid).or_default().push((a_bit, e_bit));
                }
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
                if input_net_sig.contains_key(&y_nid)
                    || comb_drivers.contains_key(&y_nid)
                    || seq_driven_nets.contains(&y_nid)
                    || tbuf_drivers.contains_key(&y_nid)
                {
                    return Err(format!("multiple drivers on net #{y_nid} (cell '{cname}')"));
                }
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

    // 3. Iterative memoized SOP builder with cycle detection & multi-fanout node splitting
    const MAX_SOP_DEPTH: usize = 4096;
    const MAX_SOP_TABLE_LEN: usize = 65_536;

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

        fn cell_input_bits(cname: &str, cell: &YosysCell) -> Result<Vec<BitRef>, String> {
            match cell.cell_type.as_str() {
                "$_BUF_" | "$pos" | "$_NOT_" | "$not" => Ok(vec![conn_bit(cname, cell, "A")?]),
                "$logic_not" => conn_bits(cname, cell, "A"),
                "$logic_and" | "$logic_or" => {
                    let mut out = conn_bits(cname, cell, "A")?;
                    out.extend(conn_bits(cname, cell, "B")?);
                    Ok(out)
                }
                "$_AND_" | "$and" | "$_NAND_" | "$_OR_" | "$or" | "$_NOR_" | "$_ANDNOT_"
                | "$_ORNOT_" | "$_XOR_" | "$xor" | "$_XNOR_" | "$xnor" => Ok(vec![
                    conn_bit(cname, cell, "A")?,
                    conn_bit(cname, cell, "B")?,
                ]),
                "$_MUX_" | "$mux" => Ok(vec![
                    conn_bit(cname, cell, "A")?,
                    conn_bit(cname, cell, "B")?,
                    conn_bit(cname, cell, "S")?,
                ]),
                "$sop" => {
                    let width = usize::try_from(param_u64(cname, cell, "WIDTH")?)
                        .map_err(|_| format!("$sop cell '{cname}' WIDTH exceeds platform usize"))?;
                    let depth = usize::try_from(param_u64(cname, cell, "DEPTH")?)
                        .map_err(|_| format!("$sop cell '{cname}' DEPTH exceeds platform usize"))?;
                    if width > MAX_SIGNALS {
                        return Err(format!(
                            "$sop cell '{cname}' WIDTH {width} exceeds MAX_SIGNALS ({MAX_SIGNALS})"
                        ));
                    }
                    if depth > MAX_SOP_DEPTH {
                        return Err(format!(
                            "$sop cell '{cname}' DEPTH {depth} exceeds limit ({MAX_SOP_DEPTH})"
                        ));
                    }
                    let table_str = cell
                        .parameters
                        .get("TABLE")
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| format!("$sop cell '{cname}' TABLE parameter must be bitstring"))?;
                    let needed_bits = width
                        .checked_mul(depth)
                        .and_then(|x| x.checked_mul(2))
                        .ok_or_else(|| format!("$sop cell '{cname}' WIDTH*DEPTH*2 overflow"))?;
                    if needed_bits > MAX_SOP_TABLE_LEN || table_str.len() > MAX_SOP_TABLE_LEN {
                        return Err(format!(
                            "$sop cell '{cname}' TABLE size exceeds limit ({MAX_SOP_TABLE_LEN})"
                        ));
                    }
                    if table_str.len() != needed_bits
                        || !table_str.bytes().all(|b| b == b'0' || b == b'1')
                    {
                        return Err(format!(
                            "$sop cell '{cname}' TABLE must be a {needed_bits}-bit binary string of '0'/'1'"
                        ));
                    }
                    let a_bits = cell
                        .connections
                        .get("A")
                        .ok_or_else(|| format!("$sop cell '{cname}' missing port 'A'"))?;
                    if a_bits.len() != width {
                        return Err(format!(
                            "$sop cell '{cname}' port 'A' width {} does not match WIDTH {width}",
                            a_bits.len()
                        ));
                    }
                    let mut out = Vec::with_capacity(width);
                    for v in a_bits {
                        out.push(parse_bit(v)?);
                    }
                    Ok(out)
                }
                other => Err(format!(
                    "unsupported Yosys cell type '{other}' on cell '{cname}' (run `simplemap` in Yosys)"
                )),
            }
        }

        fn eval_net(&mut self, root_nid: u64) -> Result<Sop, String> {
            let resolve = |memo: &BTreeMap<u64, Sop>, b: BitRef| -> Result<Sop, String> {
                match b {
                    BitRef::Const0 | BitRef::ConstZ => Ok(Sop::zero()),
                    BitRef::Const1 => Ok(Sop::one()),
                    BitRef::Net(cid) => memo
                        .get(&cid)
                        .cloned()
                        .ok_or_else(|| format!("internal error: unresolved net #{cid}")),
                }
            };

            let mut stack: Vec<(u64, bool)> = vec![(root_nid, false)];
            while let Some((nid, expanded)) = stack.pop() {
                if !expanded {
                    if self.memo.contains_key(&nid) {
                        continue;
                    }
                    // For bidir ports driven by $_TBUF_, reading `nid` inside logic reads the pad leaf_sig
                    if let Some(&sig_id) = self.net_to_leaf_sig.get(&nid) {
                        if !self.comb_drivers.contains_key(&nid) {
                            self.memo.insert(nid, Sop::var(sig_id, true));
                            continue;
                        }
                    }
                    let Some(&(cname, cell)) = self.comb_drivers.get(&nid) else {
                        return Err(format!("undriven net #{nid} in Yosys JSON"));
                    };
                    if !self.visiting.insert(nid) {
                        return Err(format!("combinational loop detected at net #{nid} ({cname})"));
                    }
                    let inputs = Self::cell_input_bits(cname, cell)?;
                    stack.push((nid, true));
                    let mut seen_children = BTreeSet::new();
                    for b in inputs.into_iter().rev() {
                        if let BitRef::Net(child_nid) = b {
                            if !seen_children.insert(child_nid) {
                                continue;
                            }
                            if self.memo.contains_key(&child_nid) {
                                continue;
                            }
                            if self.visiting.contains(&child_nid) {
                                return Err(format!(
                                    "combinational loop detected at net #{child_nid} ({cname})"
                                ));
                            }
                            stack.push((child_nid, false));
                        }
                    }
                } else {
                    let &(cname, cell) = self.comb_drivers.get(&nid).ok_or_else(|| {
                        format!("internal error: missing driver for net #{nid}")
                    })?;
                    let eval_or_reduce =
                        |memo: &BTreeMap<u64, Sop>, bits: &[BitRef]| -> Result<Sop, String> {
                            let mut cubes: Vec<Cube> = Vec::new();
                            for &b in bits {
                                let s = resolve(memo, b)?;
                                if s.cubes.len() > MAX_SOP_CUBE_CAP {
                                    return Err(format!(
                                        "OR reduction exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                        s.cubes.len()
                                    ));
                                }
                                cubes.extend(s.cubes);
                                if cubes.len() > MAX_SOP_CUBE_CAP * 4 {
                                    cubes = absorb_cubes(cubes);
                                    if cubes.len() > MAX_SOP_CUBE_CAP {
                                        return Err(format!(
                                            "OR reduction exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                            cubes.len()
                                        ));
                                    }
                                }
                            }
                            cubes = absorb_cubes(cubes);
                            if cubes.len() > MAX_SOP_CUBE_CAP {
                                return Err(format!(
                                    "OR reduction exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                    cubes.len()
                                ));
                            }
                            Ok(Sop { cubes })
                        };
                    let raw_sop = match cell.cell_type.as_str() {
                        "$_BUF_" | "$pos" => resolve(&self.memo, conn_bit(cname, cell, "A")?)?,
                        "$_NOT_" | "$not" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            try_complement_sop(&a)?
                        }
                        "$logic_not" => {
                            let a = eval_or_reduce(&self.memo, &conn_bits(cname, cell, "A")?)?;
                            try_complement_sop(&a)?
                        }
                        "$_AND_" | "$and" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            try_and_sop(&a, &b)?
                        }
                        "$logic_and" => {
                            let a = eval_or_reduce(&self.memo, &conn_bits(cname, cell, "A")?)?;
                            let b = eval_or_reduce(&self.memo, &conn_bits(cname, cell, "B")?)?;
                            try_and_sop(&a, &b)?
                        }
                        "$_NAND_" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            try_complement_sop(&try_and_sop(&a, &b)?)?
                        }
                        "$_OR_" | "$or" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            try_or_sop(&a, &b)?
                        }
                        "$logic_or" => {
                            let a = eval_or_reduce(&self.memo, &conn_bits(cname, cell, "A")?)?;
                            let b = eval_or_reduce(&self.memo, &conn_bits(cname, cell, "B")?)?;
                            try_or_sop(&a, &b)?
                        }
                        "$_NOR_" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            try_complement_sop(&try_or_sop(&a, &b)?)?
                        }
                        "$_ANDNOT_" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            try_and_sop(&a, &try_complement_sop(&b)?)?
                        }
                        "$_ORNOT_" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            try_or_sop(&a, &try_complement_sop(&b)?)?
                        }
                        "$_XOR_" | "$xor" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            try_xor_sop(&a, &b)?
                        }
                        "$_XNOR_" | "$xnor" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            try_complement_sop(&try_xor_sop(&a, &b)?)?
                        }
                        "$_MUX_" | "$mux" => {
                            let a = resolve(&self.memo, conn_bit(cname, cell, "A")?)?;
                            let b = resolve(&self.memo, conn_bit(cname, cell, "B")?)?;
                            let s = resolve(&self.memo, conn_bit(cname, cell, "S")?)?;
                            let not_s = try_complement_sop(&s)?;
                            try_or_sop(&try_and_sop(&not_s, &a)?, &try_and_sop(&s, &b)?)?
                        }
                        "$sop" => {
                            let width = usize::try_from(param_u64(cname, cell, "WIDTH")?).map_err(
                                |_| format!("$sop cell '{cname}' WIDTH exceeds platform usize"),
                            )?;
                            let depth = usize::try_from(param_u64(cname, cell, "DEPTH")?).map_err(
                                |_| format!("$sop cell '{cname}' DEPTH exceeds platform usize"),
                            )?;
                            let table_str = cell
                                .parameters
                                .get("TABLE")
                                .and_then(|v| v.as_str())
                                .ok_or_else(|| {
                                    format!("$sop cell '{cname}' TABLE parameter must be bitstring")
                                })?;
                            let tbits: Vec<char> = table_str.chars().rev().collect();
                            let a_bits = cell
                                .connections
                                .get("A")
                                .ok_or_else(|| format!("$sop cell '{cname}' missing port 'A'"))?;
                            let mut in_sops = Vec::with_capacity(width);
                            let mut inv_sops = Vec::with_capacity(width);
                            for i in 0..width {
                                let s = resolve(&self.memo, parse_bit(&a_bits[i])?)?;
                                inv_sops.push(try_complement_sop(&s)?);
                                in_sops.push(s);
                            }
                            let mut total_cubes: Vec<Cube> = Vec::new();
                            for r in 0..depth {
                                let mut prod = Sop::one();
                                for i in 0..width {
                                    let base = r
                                        .checked_mul(width)
                                        .and_then(|x| x.checked_add(i))
                                        .and_then(|x| x.checked_mul(2))
                                        .ok_or_else(|| {
                                            format!("$sop cell '{cname}' table index overflow")
                                        })?;
                                    let b0 = tbits.get(base).copied().unwrap_or('0') == '1';
                                    let b1 = tbits.get(base + 1).copied().unwrap_or('0') == '1';
                                    match (b0, b1) {
                                        (true, false) => prod = try_and_sop(&prod, &inv_sops[i])?,
                                        (false, true) => prod = try_and_sop(&prod, &in_sops[i])?,
                                        (false, false) => {}
                                        (true, true) => {
                                            prod = Sop::zero();
                                            break;
                                        }
                                    }
                                }
                                total_cubes.extend(prod.cubes);
                                if total_cubes.len() > MAX_SOP_CUBE_CAP * 4 {
                                    total_cubes = absorb_cubes(total_cubes);
                                    if total_cubes.len() > MAX_SOP_CUBE_CAP {
                                        return Err(format!(
                                            "$sop cell '{cname}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                            total_cubes.len()
                                        ));
                                    }
                                }
                            }
                            total_cubes = absorb_cubes(total_cubes);
                            if total_cubes.len() > MAX_SOP_CUBE_CAP {
                                return Err(format!(
                                    "$sop cell '{cname}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                    total_cubes.len()
                                ));
                            }
                            Sop { cubes: total_cubes }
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
                        && try_complement_sop(&min_sop)
                            .map(|s| minimize_sop(&s).cubes.len() >= 11)
                            .unwrap_or(true);
                    if (fanout > 1
                        && (min_sop.cubes.len() >= NODE_SPLIT_CUBE_THRESHOLD
                            || split_because_output))
                        || split_because_deep_chain
                    {
                        let node_name = self
                            .net_human_names
                            .get(&nid)
                            .cloned()
                            .unwrap_or_else(|| format!("$n{nid}"));
                        let sig_id = self.ir.intern_unique_signal(
                            &node_name,
                            SignalKind::CombNode,
                            nid,
                        )?;
                        self.ir.nodes.push(IrNode {
                            signal: sig_id,
                            expr: min_sop,
                        });
                        min_sop = Sop::var(sig_id, true);
                    }

                    self.memo.insert(nid, min_sop);
                }
            }

            self.memo
                .get(&root_nid)
                .cloned()
                .ok_or_else(|| format!("internal error: net #{root_nid} was not evaluated"))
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

        for (sig_id, q_nid, cname, cell, spec) in seq_cells {
            let d_bit = conn_bit(cname, cell, "D")?;
            let d_sop = builder.eval_bit(d_bit)?;

            let clk_port = if spec.kind == StorageKind::Latch {
                "E"
            } else {
                "C"
            };
            let raw_clk = builder.eval_bit(conn_bit(cname, cell, clk_port)?)?;
            let clk_sop = if spec.clk_pos {
                raw_clk
            } else {
                try_complement_sop(&raw_clk)?
            };

            let ce = if spec.has_ce {
                let raw_e = builder.eval_bit(conn_bit(cname, cell, "E")?)?;
                Some(if spec.ce_pos {
                    raw_e
                } else {
                    try_complement_sop(&raw_e)?
                })
            } else {
                None
            };

            let (ar, ap) = if spec.has_sr {
                let raw_s = builder.eval_bit(conn_bit(cname, cell, "S")?)?;
                let raw_r = builder.eval_bit(conn_bit(cname, cell, "R")?)?;
                let s_sop = if spec.sr_pos.0 {
                    raw_s
                } else {
                    try_complement_sop(&raw_s)?
                };
                let r_sop = if spec.sr_pos.1 {
                    raw_r
                } else {
                    try_complement_sop(&raw_r)?
                };
                (
                    if r_sop.is_zero() { None } else { Some(r_sop) },
                    if s_sop.is_zero() { None } else { Some(s_sop) },
                )
            } else if spec.has_ar {
                let raw_r = builder.eval_bit(conn_bit(cname, cell, "R")?)?;
                let r_sop = if spec.ar_pos {
                    raw_r
                } else {
                    try_complement_sop(&raw_r)?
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

            let reg_idx = builder.ir.registers.len();
            builder.ir.registers.push(IrRegister {
                signal: sig_id,
                kind: spec.kind,
                data: d_sop,
                clk: clk_sop,
                ce,
                ar,
                ap,
                init: net_init_attrs.get(&q_nid).copied(),
                fast_input_pad,
            });
            reg_by_net.insert(q_nid, reg_idx);
        }

        // Synchronous reset flip-flops ($_SDFF_ / $_SDFFE_ / $_SDFFCE_): fold sync reset into D/CE mux
        for (sig_id, q_nid, cname, cell) in s_dff_cells {
            let (body, has_ce, ce_before_rst) =
                if let Some(r) = cell.cell_type.strip_prefix("$_SDFFCE_") {
                    (r, true, true)
                } else if let Some(r) = cell.cell_type.strip_prefix("$_SDFFE_") {
                    (r, true, false)
                } else if let Some(r) = cell.cell_type.strip_prefix("$_SDFF_") {
                    (r, false, false)
                } else {
                    return Err(format!("unrecognized SDFF variant '{}'", cell.cell_type));
                };
            let clean = body
                .strip_suffix('_')
                .ok_or_else(|| format!("unrecognized SDFF variant '{}'", cell.cell_type))?;
            let chars: Vec<char> = clean.chars().collect();
            let expected_len = if has_ce { 4 } else { 3 };
            if chars.len() != expected_len {
                return Err(format!("unrecognized SDFF variant '{}'", cell.cell_type));
            }
            let clk_pos = parse_pol(chars[0])
                .ok_or_else(|| format!("unrecognized SDFF variant '{}'", cell.cell_type))?;
            let rst_pos = parse_pol(chars[1])
                .ok_or_else(|| format!("unrecognized SDFF variant '{}'", cell.cell_type))?;
            let rst_val = parse_rst_val(chars[2])
                .ok_or_else(|| format!("unrecognized SDFF variant '{}'", cell.cell_type))?;
            let ce_pos = if has_ce {
                parse_pol(chars[3])
                    .ok_or_else(|| format!("unrecognized SDFF variant '{}'", cell.cell_type))?
            } else {
                true
            };

            let raw_d = builder.eval_bit(conn_bit(cname, cell, "D")?)?;
            let raw_c = builder.eval_bit(conn_bit(cname, cell, "C")?)?;
            let clk_sop = if clk_pos {
                raw_c
            } else {
                try_complement_sop(&raw_c)?
            };
            let raw_r = builder.eval_bit(conn_bit(cname, cell, "R")?)?;
            let r_sop = if rst_pos {
                raw_r
            } else {
                try_complement_sop(&raw_r)?
            };

            let d_with_rst = if rst_val {
                try_or_sop(&raw_d, &r_sop)?
            } else {
                try_and_sop(&raw_d, &try_complement_sop(&r_sop)?)?
            };
            let d_min = minimize_sop(&d_with_rst);

            let ce = if has_ce {
                let raw_e = builder.eval_bit(conn_bit(cname, cell, "E")?)?;
                let e_sop = if ce_pos {
                    raw_e
                } else {
                    try_complement_sop(&raw_e)?
                };
                let eff_ce = if ce_before_rst {
                    e_sop
                } else {
                    minimize_sop(&try_or_sop(&e_sop, &r_sop)?)
                };
                Some(eff_ce)
            } else {
                None
            };

            let reg_idx = builder.ir.registers.len();
            builder.ir.registers.push(IrRegister {
                signal: sig_id,
                kind: StorageKind::Dff,
                data: d_min,
                clk: clk_sop,
                ce,
                ar: None,
                ap: None,
                init: net_init_attrs.get(&q_nid).copied(),
                fast_input_pad: None,
            });
            reg_by_net.insert(q_nid, reg_idx);
        }

        // Module outputs & bidirectional pins
        for (out_name, bref, is_inout) in output_ports {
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
                    let bidir_fb = if is_inout {
                        bidir_ports.get(&nid).map(|(_, s)| *s)
                    } else {
                        None
                    };
                    if !is_inout && bidir_ports.contains_key(&nid) {
                        // A regular `output` aliased to an `inout` net mirrors the `inout` pad
                        // (without claiming `bidir_feedback_sig` or `tbuf` ownership).
                        let leaf_sig = if let Some(&in_s) = input_net_sig.get(&nid) {
                            in_s
                        } else {
                            bidir_ports[&nid].1
                        };
                        builder.ir.outputs.push(IrOutput {
                            name: out_name,
                            data: Sop::var(leaf_sig, true),
                            direct_reg: None,
                            oe: None,
                            bidir_feedback_sig: None,
                            open_drain: false,
                            fast_slew: true,
                        });
                    } else if is_inout && input_net_sig.contains_key(&nid) {
                        // `inout` shorted to a primary `input`: permanently drive the input value
                        let in_sig = input_net_sig[&nid];
                        builder.ir.outputs.push(IrOutput {
                            name: out_name,
                            data: Sop::var(in_sig, true),
                            direct_reg: None,
                            oe: None,
                            bidir_feedback_sig: None,
                            open_drain: false,
                            fast_slew: true,
                        });
                    } else if let Some(tbufs) = tbuf_drivers.get(&nid) {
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
                            let mut data_cubes: Vec<Cube> = Vec::new();
                            let mut oe_cubes: Vec<Cube> = Vec::new();
                            for &(a_bit, e_bit) in tbufs {
                                let a_sop = builder.eval_bit(a_bit)?;
                                let e_sop = builder.eval_bit(e_bit)?;
                                let d_term = try_and_sop(&a_sop, &e_sop)?;
                                data_cubes.extend(d_term.cubes);
                                oe_cubes.extend(e_sop.cubes);
                                if data_cubes.len() > MAX_SOP_CUBE_CAP * 4 {
                                    data_cubes = absorb_cubes(data_cubes);
                                    if data_cubes.len() > MAX_SOP_CUBE_CAP {
                                        return Err(format!(
                                            "tri-state data mux on '{out_name}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                            data_cubes.len()
                                        ));
                                    }
                                }
                                if oe_cubes.len() > MAX_SOP_CUBE_CAP * 4 {
                                    oe_cubes = absorb_cubes(oe_cubes);
                                    if oe_cubes.len() > MAX_SOP_CUBE_CAP {
                                        return Err(format!(
                                            "tri-state OE mux on '{out_name}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                            oe_cubes.len()
                                        ));
                                    }
                                }
                            }
                            data_cubes = absorb_cubes(data_cubes);
                            if data_cubes.len() > MAX_SOP_CUBE_CAP {
                                return Err(format!(
                                    "tri-state data mux on '{out_name}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                    data_cubes.len()
                                ));
                            }
                            oe_cubes = absorb_cubes(oe_cubes);
                            if oe_cubes.len() > MAX_SOP_CUBE_CAP {
                                return Err(format!(
                                    "tri-state OE mux on '{out_name}' exceeded cube limit ({} > {MAX_SOP_CUBE_CAP})",
                                    oe_cubes.len()
                                ));
                            }
                            builder.ir.outputs.push(IrOutput {
                                name: out_name,
                                data: minimize_sop(&Sop { cubes: data_cubes }),
                                direct_reg: None,
                                oe: Some(minimize_sop(&Sop { cubes: oe_cubes })),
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
                        let (data_sop, eff_bidir_fb) = if let Some(ridx) = direct_reg {
                            let r_sig = builder.ir.registers[ridx].signal;
                            (Sop::var(r_sig, true), bidir_fb)
                        } else {
                            (builder.eval_net(nid)?, bidir_fb)
                        };
                        builder.ir.outputs.push(IrOutput {
                            name: out_name,
                            data: data_sop,
                            direct_reg,
                            oe: None,
                            bidir_feedback_sig: eff_bidir_fb,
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
