//! Independent hardware-accurate fuse map decoder for ATF15xxAS bitstreams.
//!
//! Decodes raw `.jed` fuse arrays directly using the silicon truth tables documented by
//! Project Bureau (`prjbureau`), verifying power-gating fuse invariants and reconstructing
//! cycle-accurate macrocell and pad behavior.

use std::collections::BTreeMap;

use crate::chipdb::{ChipDb, SignalSource};

#[derive(Debug, Clone)]
pub struct DecodedProductTerm {
    /// None = constant 0 (`GND`); `Some(empty)` = constant 1 (`VCC`).
    pub literals: Option<Vec<DecodedLiteral>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedLiteral {
    Uim { switch_idx: usize, polarity: bool },
    Foldback { mc_idx: usize },
}

#[derive(Debug, Clone)]
pub struct DecodedMacrocell {
    pub mc_idx: usize,
    pub pt_power_on: bool,
    pub pterms: [DecodedProductTerm; 5],
    pub opts: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct DecodedChip {
    pub armed: bool,
    pub jtag_enabled: bool,
    pub config_opts: BTreeMap<String, String>,
    pub user_bytes: Vec<u8>,
    pub uim_sources: Vec<Option<SignalSource>>,
    pub gclr_invert: bool,
    pub gclk_sources: [Option<(SignalSource, bool)>; 3],
    pub goe_sources: [Option<(SignalSource, bool)>; 6],
    pub macrocells: Vec<DecodedMacrocell>,
}

/// Decode a complete fuse array against `ChipDb` and validate hardware invariants.
pub fn decode_fuses(db: &ChipDb, fuses: &[u8]) -> Result<DecodedChip, String> {
    if fuses.len() != db.fuse_count {
        return Err(format!(
            "fuse array length {} does not match device fuse count {}",
            fuses.len(),
            db.fuse_count
        ));
    }

    let arm_str = db.config.options["arming_switch"]
        .decode(fuses)
        .ok_or_else(|| "invalid arming_switch fuse code".to_string())?;
    let armed = arm_str == "armed";

    let jtag_str = db.config.options["jtag_pin_func"]
        .decode(fuses)
        .ok_or_else(|| "invalid jtag_pin_func fuse code".to_string())?;
    let jtag_enabled = jtag_str == "jtag";

    let mut config_opts = BTreeMap::new();
    for (k, ff) in &db.config.options {
        if let Some(val) = ff.decode(fuses) {
            config_opts.insert(k.clone(), val.to_string());
        }
    }
    let mut user_bytes = Vec::with_capacity(db.user_bytes.len());
    for ufield in &db.user_bytes {
        let mut b = 0u8;
        for (bit, &f_idx) in ufield.fuses.iter().enumerate().take(8) {
            if fuses[f_idx] != 0 {
                b |= 1u8 << (7 - bit);
            }
        }
        user_bytes.push(b);
    }

    let gclr_inv = db
        .gclr
        .invert
        .decode(fuses)
        .ok_or_else(|| "invalid GCLR invert fuse".to_string())?
        == "on";

    let mut gclk_sources: [Option<(SignalSource, bool)>; 3] = [None, None, None];
    for i in 0..3 {
        let inv = db.gclk[i]
            .invert
            .decode(fuses)
            .ok_or_else(|| format!("invalid GCLK{} invert", i + 1))?
            == "on";
        if let Some(ref mux) = db.gclk[i].mux {
            if let Some(src_name) = mux.decode(fuses) {
                if let Some(src) = SignalSource::from_db_net_name(src_name) {
                    gclk_sources[i] = Some((src, inv));
                }
            }
        }
    }

    let mut goe_sources: [Option<(SignalSource, bool)>; 6] =
        [None, None, None, None, None, None];
    for i in 0..6 {
        let inv = db.goe[i]
            .invert
            .decode(fuses)
            .ok_or_else(|| format!("invalid GOE{} invert", i + 1))?
            == "on";
        if let Some(ref mux) = db.goe[i].mux {
            if let Some(src_name) = mux.decode(fuses) {
                if !src_name.starts_with("GND") {
                    if let Some(src) = SignalSource::from_db_net_name(src_name) {
                        goe_sources[i] = Some((src, inv));
                    }
                }
            }
        }
    }

    let mut uim_sources = Vec::with_capacity(db.switches.len());
    for sw in &db.switches {
        let val_str = sw
            .mux
            .decode(fuses)
            .ok_or_else(|| format!("invalid UIM mux code on {}", sw.name))?;
        if val_str.starts_with("GND") {
            uim_sources.push(None);
        } else {
            let src = SignalSource::from_db_net_name(val_str)
                .ok_or_else(|| format!("unrecognized UIM source '{val_str}'"))?;
            uim_sources.push(Some(src));
        }
    }

    let mut macrocells = Vec::with_capacity(db.macrocells.len());
    for mc in &db.macrocells {
        let block = &db.blocks[mc.block_idx];
        let mut opts = BTreeMap::new();
        for (k, ff) in &mc.options {
            let decoded = ff
                .decode(fuses)
                .ok_or_else(|| format!("invalid option '{k}' on {}", mc.name))?;
            opts.insert(k.clone(), decoded.to_string());
        }
        let pt_power_on = opts["pt_power"] == "on";

        let pterms: [DecodedProductTerm; 5] = std::array::from_fn(|pt_idx| {
            let (start, end) = mc.pterm_ranges[pt_idx];
            let slice = &fuses[start..end];
            if !pt_power_on {
                return DecodedProductTerm { literals: None };
            }
            // Check for x & ~x = 0 contradiction on any UIM line
            for slot in 0..40 {
                let p_col = block.uim_pos_col[slot];
                let n_col = block.uim_neg_col[slot];
                if slice[p_col] == 0 && slice[n_col] == 0 {
                    return DecodedProductTerm { literals: None };
                }
            }
            let mut lits = Vec::new();
            for local_mc in 0..16 {
                let f_col = block.flb_col[local_mc];
                if slice[f_col] == 0 {
                    lits.push(DecodedLiteral::Foldback {
                        mc_idx: block.macrocells[local_mc],
                    });
                }
            }
            for slot in 0..40 {
                let sw_idx = block.switches[slot];
                if slice[block.uim_pos_col[slot]] == 0 {
                    lits.push(DecodedLiteral::Uim {
                        switch_idx: sw_idx,
                        polarity: true,
                    });
                }
                if slice[block.uim_neg_col[slot]] == 0 {
                    lits.push(DecodedLiteral::Uim {
                        switch_idx: sw_idx,
                        polarity: false,
                    });
                }
            }
            DecodedProductTerm {
                literals: Some(lits),
            }
        });

        // Hardware invariant from prjbureau power.rst: when pt_power is off, all PT fuses MUST be 0
        if !pt_power_on {
            for pt_idx in 0..5 {
                let (start, end) = mc.pterm_ranges[pt_idx];
                if fuses[start..end].iter().any(|&b| b != 0) {
                    return Err(format!(
                        "hardware violation on {} PT{}: pt_power is off, so all 96 PT fuses must be 0",
                        mc.name,
                        pt_idx + 1
                    ));
                }
            }
        }

        macrocells.push(DecodedMacrocell {
            mc_idx: mc.index,
            pt_power_on,
            pterms,
            opts,
        });
    }

    Ok(DecodedChip {
        armed,
        jtag_enabled,
        config_opts,
        user_bytes,
        uim_sources,
        gclr_invert: gclr_inv,
        gclk_sources,
        goe_sources,
        macrocells,
    })
}

/// Cycle-level simulation state for evaluating a `DecodedChip` on arbitrary stimulus vectors.
#[derive(Debug, Clone)]
pub struct ChipSimState {
    pub ff_q: Vec<bool>,
}

#[derive(Debug, Clone)]
pub struct EvaluatedChipOutputs {
    /// `pad_name -> Option<bool>` (`None` = high-Z / tri-stated).
    pub driven_pads: BTreeMap<String, Option<bool>>,
    /// Next-cycle `FF.D`, `FF.CLK`, `FF.CE`, `FF.AR`, `FF.AS` per macrocell.
    pub mc_ff_d: Vec<bool>,
    pub mc_ff_clk: Vec<bool>,
    pub mc_ff_ce: Vec<bool>,
    pub mc_ff_ar: Vec<bool>,
    pub mc_ff_as: Vec<bool>,
    pub mc_fb: Vec<bool>,
}

impl DecodedChip {
    pub fn power_on_state(&self) -> ChipSimState {
        let ff_q = self
            .macrocells
            .iter()
            .map(|mc| mc.opts["reset"] == "VCC")
            .collect();
        ChipSimState { ff_q }
    }

    /// Evaluate combinational settling of foldbacks, UIM, cascades, XORs, and pad drivers
    /// for a given external pad stimulus (`ext_pads: pad_name -> bool`) and register state (`state`).
    pub fn eval_combinational(
        &self,
        db: &ChipDb,
        ext_pads: &BTreeMap<String, bool>,
        state: &ChipSimState,
    ) -> Result<EvaluatedChipOutputs, String> {
        let n_mcs = db.macrocells.len();
        let mut mc_fb: Vec<bool> = (0..n_mcs)
            .map(|i| {
                if self.macrocells[i].opts["fb_mux"] == "sync" {
                    state.ff_q[i]
                } else {
                    false
                }
            })
            .collect();
        let mut mc_flb = vec![true; n_mcs];
        let mut mc_io_a = vec![false; n_mcs];
        let mut mc_io_en = vec![false; n_mcs];
        let mut mc_ff_d = vec![false; n_mcs];
        let mut mc_ff_clk = vec![false; n_mcs];
        let mut mc_ff_ce = vec![true; n_mcs];
        let mut mc_ff_ar = vec![false; n_mcs];
        let mut mc_ff_as = vec![false; n_mcs];

        let read_pad = |pad: &str, io_a: &[bool], io_en: &[bool]| -> bool {
            if let Some(mc_idx) = db.pad_to_macrocell(pad) {
                if !(self.jtag_enabled && db.is_jtag_pad(pad)) && self.armed && io_en[mc_idx] {
                    return io_a[mc_idx];
                }
            }
            *ext_pads.get(pad).unwrap_or(&false)
        };

        let eval_src = |src: &SignalSource, fb: &[bool], io_a: &[bool], io_en: &[bool]| -> bool {
            match src {
                SignalSource::Pad(p) => read_pad(p, io_a, io_en),
                SignalSource::MacrocellFb(idx) => fb[*idx],
            }
        };

        // Fixed-point relaxation across UIM / foldback / cascade combinational paths
        let mut converged = false;
        let max_iters = (n_mcs + 16).max(64);
        for _iter in 0..max_iters {
            let prev_fb = mc_fb.clone();
            let prev_flb = mc_flb.clone();
            let prev_io_a = mc_io_a.clone();
            let prev_io_en = mc_io_en.clone();

            let uim_vals: Vec<bool> = self
                .uim_sources
                .iter()
                .map(|s| {
                    s.as_ref()
                        .map(|src| eval_src(src, &mc_fb, &mc_io_a, &mc_io_en))
                        .unwrap_or(false)
                })
                .collect();

            let clr_pad = db.specials.get("CLR").map(|s| s.as_str()).unwrap_or("R");
            let raw_clr = read_pad(clr_pad, &mc_io_a, &mc_io_en);
            let gclr_val = if self.gclr_invert { !raw_clr } else { raw_clr };

            let gclk_vals: [bool; 3] = std::array::from_fn(|i| {
                self.gclk_sources[i]
                    .as_ref()
                    .map(|(src, inv)| {
                        let v = eval_src(src, &mc_fb, &mc_io_a, &mc_io_en);
                        if *inv { !v } else { v }
                    })
                    .unwrap_or(false)
            });

            let goe_vals: [bool; 6] = std::array::from_fn(|i| {
                self.goe_sources[i]
                    .as_ref()
                    .map(|(src, inv)| {
                        let v = eval_src(src, &mc_fb, &mc_io_a, &mc_io_en);
                        if *inv { !v } else { v }
                    })
                    .unwrap_or(false)
            });

            // Evaluate macrocells in ascending order (1..=N) so 8-MC half-block cascades propagate
            let mut cas_chain = false;
            for mc_idx in 0..n_mcs {
                if mc_idx % 8 == 0 {
                    cas_chain = false;
                }
                let cas_in = cas_chain;
                let dmc = &self.macrocells[mc_idx];
                let mc_info = &db.macrocells[mc_idx];

                let pt: [bool; 5] = std::array::from_fn(|p| match &dmc.pterms[p].literals {
                    None => false,
                    Some(lits) => lits.iter().all(|lit| match lit {
                        DecodedLiteral::Uim {
                            switch_idx,
                            polarity,
                        } => {
                            let v = uim_vals[*switch_idx];
                            if *polarity { v } else { !v }
                        }
                        DecodedLiteral::Foldback { mc_idx: f_mc } => mc_flb[*f_mc],
                    }),
                });

                // PT1 / PT2 routing table
                let (st_i1, st_i2, y1, y2, yf) =
                    match (dmc.opts["pt1_mux"].as_str(), dmc.opts["pt2_mux"].as_str()) {
                        ("flb", "xor") => (false, false, pt[0], pt[1], pt[0]),
                        ("sum", "xor") => (pt[0], false, true, pt[1], false),
                        ("flb", "sum") => (false, pt[1], pt[0], true, pt[0]),
                        ("sum", "sum") => (pt[0], pt[1], true, true, false),
                        other => return Err(format!("unexpected pt1/pt2 mux: {other:?}")),
                    };

                // PT3 / GCLR routing table
                let (st_i3, ff_ar) =
                    match (dmc.opts["pt3_mux"].as_str(), dmc.opts["gclr_mux"].as_str()) {
                        ("ar", "GCLR") => (false, pt[2] || gclr_val),
                        ("ar", "GND") => (false, pt[2]),
                        ("sum", "GCLR") => (pt[2], gclr_val),
                        ("sum", "GND") => (pt[2], false),
                        other => return Err(format!("unexpected pt3/gclr mux: {other:?}")),
                    };

                // PT4 / GCLK / CE routing table
                let gclk_sel = match dmc.opts["gclk_mux"].as_str() {
                    "GCLK1" => gclk_vals[0],
                    "GCLK2" => gclk_vals[1],
                    "GCLK3" => gclk_vals[2],
                    other => return Err(format!("unexpected gclk_mux: {other}")),
                };
                let (st_i4, ff_clk, ff_ce) =
                    match (dmc.opts["pt4_mux"].as_str(), dmc.opts["pt4_func"].as_str()) {
                        ("clk_ce", "ce") => (false, gclk_sel, pt[3]),
                        ("clk_ce", "clk") => (false, pt[3], true),
                        ("sum", "ce") => (pt[3], gclk_sel, true),
                        ("sum", "clk") => (pt[3], true, true),
                        other => return Err(format!("unexpected pt4 mux: {other:?}")),
                    };

                // PT5 / AS / OE routing table
                let decode_goe = |oe: &str| -> Option<bool> {
                    match oe {
                        "GOE1" => Some(goe_vals[0]),
                        "GOE2" => Some(goe_vals[1]),
                        "GOE3" => Some(goe_vals[2]),
                        "GOE4" => Some(goe_vals[3]),
                        "GOE5" => Some(goe_vals[4]),
                        "GOE6" => Some(goe_vals[5]),
                        _ => None,
                    }
                };
                let (st_i5, ff_as, raw_io_en) = match (
                    dmc.opts["pt5_mux"].as_str(),
                    dmc.opts["pt5_func"].as_str(),
                    dmc.opts["oe_mux"].as_str(),
                ) {
                    ("sum", _, "GND") => (pt[4], false, false),
                    ("sum", _, oe) if decode_goe(oe).is_some() => {
                        (pt[4], false, decode_goe(oe).unwrap())
                    }
                    ("sum", "as", "VCC_pt5") => (pt[4], false, true),
                    ("sum", "oe", "VCC_pt5") => (pt[4], false, pt[4]),
                    ("as_oe", "oe", "VCC_pt5") => (false, false, pt[4]),
                    ("as_oe", "oe", "GND") => (false, false, false),
                    ("as_oe", "oe", oe) if decode_goe(oe).is_some() => {
                        (false, false, decode_goe(oe).unwrap())
                    }
                    ("as_oe", "as", "GND") => (false, pt[4], false),
                    ("as_oe", "as", oe) if decode_goe(oe).is_some() => {
                        (false, pt[4], decode_goe(oe).unwrap())
                    }
                    ("as_oe", "as", "VCC_pt5") => (false, pt[4], true),
                    other => return Err(format!("unexpected pt5/oe mux: {other:?}")),
                };

                let st = st_i1 || st_i2 || st_i3 || st_i4 || st_i5 || cas_in;
                let ff_qn = !state.ff_q[mc_idx];
                let xor_inv_on = dmc.opts["xor_invert"] == "on";

                // Hardware-verified 8-row XOR / CASOUT / FLB truth table (prjbureau notes/xor.txt)
                let (xt_a, xt_b, cas_out, flb_out) = match (
                    dmc.opts["xor_a_mux"].as_str(),
                    dmc.opts["xor_b_mux"].as_str(),
                    dmc.opts["cas_mux"].as_str(),
                    xor_inv_on,
                ) {
                    ("sum", "VCC_pt12", "GND", true) => (st, true, false, !yf),
                    ("sum", "VCC_pt12", "GND", false) => (st, y2, false, !yf),
                    ("sum", "ff_qn", "GND", true) => (st, ff_qn, false, !yf),
                    ("sum", "ff_qn", "GND", false) => (st, ff_qn, false, !yf),
                    ("VCC_pt2", "ff_qn", "sum", true) => (y2, ff_qn, st, !yf),
                    ("VCC_pt2", "ff_qn", "sum", false) => (y2, ff_qn, st, !yf),
                    ("VCC_pt2", "VCC_pt12", "sum", true) => (y2, true, st, !yf),
                    ("VCC_pt2", "VCC_pt12", "sum", false) => (y2, y1, st, true),
                    other => return Err(format!("unexpected xor/cas mux: {other:?}")),
                };

                let raw_xor = xt_a ^ xt_b;
                let xt = if xor_inv_on { !raw_xor } else { raw_xor };
                cas_chain = cas_out;
                mc_flb[mc_idx] = flb_out;

                let ioq = read_pad(&mc_info.pad, &mc_io_a, &mc_io_en);
                let prev_ffq = state.ff_q[mc_idx];

                let (ff_d, mut io_a) = match (
                    dmc.opts["d_mux"].as_str(),
                    dmc.opts["o_mux"].as_str(),
                    dmc.opts["dfast_mux"].as_str(),
                ) {
                    ("comb", "sync", "pad") => (xt, prev_ffq),
                    ("fast", "sync", "pad") => (ioq, prev_ffq),
                    ("comb", "comb", "pt2") => (xt, xt),
                    ("fast", "comb", "pt2") => (pt[1], xt),
                    other => return Err(format!("unexpected d/o/dfast mux: {other:?}")),
                };

                let eff_q = if dmc.opts["storage"] == "latch" {
                    if ff_ar {
                        false
                    } else if ff_as {
                        true
                    } else if ff_clk && ff_ce {
                        ff_d
                    } else {
                        prev_ffq
                    }
                } else {
                    prev_ffq
                };
                if dmc.opts["o_mux"] == "sync" {
                    io_a = eff_q;
                }

                let open_drain = dmc.opts["output_driver"] == "open_drain";
                let (eff_io_a, eff_io_en) = if open_drain {
                    // Open-drain pulls low when io_a == 0 and enabled; high-Z when io_a == 1
                    (false, raw_io_en && !io_a)
                } else {
                    (io_a, raw_io_en)
                };

                mc_io_a[mc_idx] = eff_io_a;
                mc_io_en[mc_idx] = eff_io_en;
                mc_fb[mc_idx] = match dmc.opts["fb_mux"].as_str() {
                    "comb" => xt,
                    "sync" => eff_q,
                    other => return Err(format!("unexpected fb_mux: {other}")),
                };
                mc_ff_d[mc_idx] = ff_d;
                mc_ff_clk[mc_idx] = ff_clk;
                mc_ff_ce[mc_idx] = ff_ce;
                mc_ff_ar[mc_idx] = ff_ar;
                mc_ff_as[mc_idx] = ff_as;
            }

            if mc_fb == prev_fb
                && mc_flb == prev_flb
                && mc_io_a == prev_io_a
                && mc_io_en == prev_io_en
            {
                converged = true;
                break;
            }
        }

        if !converged {
            return Err("combinational oscillation detected in decoded fuse map".to_string());
        }

        let mut driven_pads = BTreeMap::new();
        for mc in &db.macrocells {
            let jtag_reserved = self.jtag_enabled && db.is_jtag_pad(&mc.pad);
            let val = if self.armed && !jtag_reserved && mc_io_en[mc.index] {
                Some(mc_io_a[mc.index])
            } else {
                None
            };
            driven_pads.insert(mc.pad.clone(), val);
        }

        Ok(EvaluatedChipOutputs {
            driven_pads,
            mc_ff_d,
            mc_ff_clk,
            mc_ff_ce,
            mc_ff_ar,
            mc_ff_as,
            mc_fb,
        })
    }
}
