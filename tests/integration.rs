use std::fmt::Write;

use atf15xx_fitter::bitstream::jedec::parse_jed;
use atf15xx_fitter::chipdb::ChipDb;
use atf15xx_fitter::frontend::constraints::apply_pin_constraints;
use atf15xx_fitter::frontend::pla_tt2::parse_pla_tt2;
use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;
use atf15xx_fitter::ir::FitterOptions;
use atf15xx_fitter::verify::decode::decode_fuses;
use atf15xx_fitter::{DeviceFamily, compile_design};

#[test]
fn template_jed_decode_and_svf_padding() {
    for fam in [
        DeviceFamily::Atf1502As,
        DeviceFamily::Atf1504As,
        DeviceFamily::Atf1508As,
    ] {
        let db = ChipDb::get(fam).unwrap();
        let fuses = db.init_fuse_buffer();
        let decoded = decode_fuses(db, &fuses).unwrap();
        // Blank vendor template JED starts in 'safe' (unarmed) state until a design is fitted
        assert!(!decoded.armed);
        assert!(decoded.jtag_enabled);
        assert!(decoded.uim_sources.iter().all(|s| s.is_none()));

        let svf = atf15xx_fitter::bitstream::svf::generate_svf(fam, &fuses, "test").unwrap();
        // Verify leading-zero hex width: 86 bits -> 22 hex chars, 166 bits -> 42 hex chars
        let expected_nibbles = match fam {
            DeviceFamily::Atf1502As => 22,
            DeviceFamily::Atf1504As => 42,
            DeviceFamily::Atf1508As => 82,
        };
        let sdr_line = svf
            .lines()
            .find(|l| l.starts_with(&format!("SDR {} TDI (", expected_nibbles * 4 - 2)))
            .expect("missing main-row SDR command");
        let open = sdr_line.find('(').unwrap();
        let close = sdr_line.find(')').unwrap();
        assert_eq!(close - open - 1, expected_nibbles);
    }
}

#[test]
fn combinational_74688_comparator_and_pt2_xor_pla() {
    // 4-bit equality comparator + hardware PT2 XOR output `(a0 & b0) ^ (a1 | b1 | a2)`
    let pla = "\
.name comp_xor
.i 8
.o 2
.ilb a0 a1 a2 a3 b0 b1 b2 b3
.ob eq_n xor_out
1---1--- 00
# eq_n is active-low ~( (a0==b0) & (a1==b1) & (a2==b2) & (a3==b3) )
1---0--- 10
0---1--- 10
-1---0-- 10
-0---1-- 10
--1---0- 10
--0---1- 10
---1---0 10
---0---1 10
# xor_out = (a0 & b0) ^ (a1 | b1 | a2)
100-10-- 01
01----0- 01
01----1- 01
0-1----- 01
0----1-- 01
11---0-- 00
1-1--0-- 00
1----1-- 00
11--0--- 01
1-1-0--- 01
1---01-- 01
.e
";
    let ir = parse_pla_tt2(pla, "comp_xor").unwrap();
    let res = compile_design(
        DeviceFamily::Atf1502As,
        "PLCC44",
        ir,
        &FitterOptions::default(),
    )
    .unwrap();

    // Only 2 macrocells needed! (Active-low eq_n collapses from 8 cubes to 8 or negated 16, xor_out uses PT2-XOR in 1 MC!)
    assert_eq!(res.fit.used_macrocells, 3); // eq_n uses 8 PTs -> 1 primary + 1 cascade donor; xor_out uses 1 MC (PT2-XOR)!
    let parsed_jed = parse_jed(&res.jed_text).unwrap();
    assert_eq!(parsed_jed.fuses, res.fit.fuses);
}

#[test]
fn wide_cascade_and_pin1_mc1_locked_overflow() {
    // 11-term disjoint SOP function locked to Pin 4 on PLCC44 (= MC1, head of half-block 0..8 with 0 upstream cascade slots!)
    let mut pla = String::from(
        "#$ PINS 12 x0:5 x1:6 x2:8 x3:9 x4:11 x5:12 x6:19 x7:14 x8:16 x9:17 x10:18 y:4\n\
         .i 11\n.o 1\n\
         .ilb x0 x1 x2 x3 x4 x5 x6 x7 x8 x9 x10\n\
         .ob y\n",
    );
    // 11 prime implicants that cannot merge: x_i & ~x_{(i+1)%11} & x_{(i+3)%11}
    for i in 0..11 {
        let mut pat = vec!['-'; 11];
        pat[i] = '1';
        pat[(i + 1) % 11] = '0';
        pat[(i + 3) % 11] = '1';
        let s: String = pat.into_iter().collect();
        let _ = writeln!(pla, "{s} 1");
    }
    pla.push_str(".e\n");

    let ir = parse_pla_tt2(&pla, "wide_mc1").unwrap();
    let res = compile_design(
        DeviceFamily::Atf1502As,
        "PLCC44",
        ir,
        &FitterOptions::default(),
    )
    .unwrap();
    assert_eq!(res.fit.output_pads["y"], "M1");
}

#[test]
fn cupl_tt2_8bit_counter_auto_tff_and_globals() {
    // 8-bit synchronous counter specified in D-FF form (`q_i.D = q_i ^ (en & q_0 & ... & q_{i-1})`)
    // Our optimizer must automatically synthesize T-FF mode (`T_i = en & q_0 & ... & q_{i-1}`, 1 PT per bit!)
    // and promote `clk` (pin 43 = C1) to GCLK and `rst` (pin 1 = R) to GCLR!
    let mut tt2 = String::from(
        "#$ MODULE cnt8\n\
         #$ PINS 11 clk:43 rst:1 en:2 q0:4 q1:5 q2:6 q3:8 q4:9 q5:11 q6:12 q7:14\n\
         .i 11\n.o 24\n\
         .ilb clk rst en q0.Q q1.Q q2.Q q3.Q q4.Q q5.Q q6.Q q7.Q\n\
         .ob q0.D q1.D q2.D q3.D q4.D q5.D q6.D q7.D \
             q0.C q1.C q2.C q3.C q4.C q5.C q6.C q7.C \
             q0.AR q1.AR q2.AR q3.AR q4.AR q5.AR q6.AR q7.AR\n",
    );

    // Clock and AR rows for all 8 bits
    tt2.push_str("1---------- 000000001111111100000000\n");
    tt2.push_str("-1--------- 000000000000000011111111\n");

    // D-FF equations for each bit i: `q_i ^ (en & q_0 & ... & q_{i-1})`
    for bit in 0..8 {
        let mut out_cols = vec!['0'; 24];
        out_cols[bit] = '1';
        let out_s: String = out_cols.into_iter().collect();

        // Term A: `~q_i & en & q_0 & ... & q_{i-1}`
        let mut in_a = vec!['-'; 11];
        in_a[2] = '1'; // en
        for prev in 0..bit {
            in_a[3 + prev] = '1';
        }
        in_a[3 + bit] = '0';
        let _ = writeln!(tt2, "{} {out_s}", in_a.into_iter().collect::<String>());

        // Hold terms when `q_i == 1` and NOT toggling (`~en` or any `~q_prev`)
        let mut in_no_en = vec!['-'; 11];
        in_no_en[2] = '0';
        in_no_en[3 + bit] = '1';
        let _ = writeln!(tt2, "{} {out_s}", in_no_en.into_iter().collect::<String>());

        for prev in 0..bit {
            let mut in_hold = vec!['-'; 11];
            in_hold[3 + prev] = '0';
            in_hold[3 + bit] = '1';
            let _ = writeln!(tt2, "{} {out_s}", in_hold.into_iter().collect::<String>());
        }
    }
    tt2.push_str(".e\n");

    let ir = parse_pla_tt2(&tt2, "cnt8").unwrap();
    let res = compile_design(
        DeviceFamily::Atf1502As,
        "PLCC44",
        ir,
        &FitterOptions::default(),
    )
    .unwrap();

    // T-FF synthesis + GCLK + GCLR => exactly 8 macrocells and 8 product terms total (1 PT per counter bit)!
    assert_eq!(res.fit.used_macrocells, 8);
    assert_eq!(res.fit.used_product_terms, 8);
    assert!(!res.fit.uses_array_clock);
}

#[test]
fn yosys_json_fsm_and_tristate_bus_on_atf1504() {
    // Gate-level Yosys JSON netlist with $_DFF_PP0_, $_DFFE_PP_, $_XOR_, $_AND_, $_MUX_, and $_TBUF_ bidirectional port
    let json = r#"{
      "modules": {
        "bus_fsm": {
          "attributes": { "top": 1 },
          "ports": {
            "clk":  { "direction": "input",  "bits": [ 2 ] },
            "rst":  { "direction": "input",  "bits": [ 3 ] },
            "oe":   { "direction": "input",  "bits": [ 4 ] },
            "din":  { "direction": "input",  "bits": [ 5 ] },
            "dio":  { "direction": "inout",  "bits": [ 6 ] },
            "dout": { "direction": "output", "bits": [ 7 ] }
          },
          "cells": {
            "xor0": {
              "type": "$_XOR_",
              "connections": { "A": [ 5 ], "B": [ 6 ], "Y": [ 8 ] }
            },
            "ff0": {
              "type": "$_DFF_PP0_",
              "connections": { "C": [ 2 ], "R": [ 3 ], "D": [ 8 ], "Q": [ 9 ] }
            },
            "ff1": {
              "type": "$_DFFE_PP_",
              "connections": { "C": [ 2 ], "E": [ 4 ], "D": [ 9 ], "Q": [ 7 ] }
            },
            "tbuf0": {
              "type": "$_TBUF_",
              "connections": { "A": [ 9 ], "E": [ 4 ], "Y": [ 6 ] }
            }
          },
          "netnames": {
            "state0": { "bits": [ 9 ] }
          }
        }
      }
    }"#;

    let mut ir = parse_yosys_json(json, None).unwrap();
    apply_pin_constraints(&mut ir, "clk = 83\nrst = 1\noe = 84\ndin = 4\ndio = 5\ndout = 6\n")
        .unwrap();

    let res = compile_design(
        DeviceFamily::Atf1504As,
        "PLCC84",
        ir,
        &FitterOptions::default(),
    )
    .unwrap();

    assert_eq!(res.fit.input_pads["clk"], "C1");
    assert_eq!(res.fit.input_pads["rst"], "R");
    assert_eq!(res.fit.input_pads["oe"], "E1");
    assert!(res.jed_text.contains("ATF1504AS PLCC84"));
}

#[test]
fn logic_doubling_fits_36_functions_into_32_mc_atf1502() {
    // 24 combinational outputs + 12 buried 1-PT D-FF registers = 36 logical functions on a 32-MC ATF1502AS!
    // With JTAG disabled (--jtag off), all 32 MC pads + 4 dedicated inputs = 36 pins available:
    //   clk (C1), d0 (C2), d1 (E1), d2 (R) + 8 inputs on MC pads + 24 comb outputs on MC pads = 32 MCs!
    //   12 buried registers co-inhabit: 8 under the 8 input-only MC pads + 4 co-packed via PT2 Logic Doubling
    //   onto combinational output macrocells!
    let mut pla = String::from(
        ".name logic_double_36\n\
         .i 20\n.o 48\n\
         .ilb clk a0 a1 a2 a3 a4 a5 a6 \
              r0.Q r1.Q r2.Q r3.Q r4.Q r5.Q r6.Q r7.Q r8.Q r9.Q r10.Q r11.Q\n\
         .ob ",
    );
    for i in 0..24 {
        let _ = write!(pla, "y{i} ");
    }
    for i in 0..12 {
        let _ = write!(pla, "r{i}.D ");
    }
    for i in 0..12 {
        let _ = write!(pla, "r{i}.C ");
    }
    pla.push('\n');

    // Clock line for r0..r11
    let mut clk_out = vec!['0'; 48];
    for i in 0..12 {
        clk_out[36 + i] = '1';
    }
    let _ = writeln!(
        pla,
        "1------------------- {}",
        clk_out.into_iter().collect::<String>()
    );

    // Buried shift/pipeline D-FFs r0..r11 (1-PT active-high each)
    for i in 0..12 {
        let mut inp = vec!['-'; 20];
        inp[1 + (i % 7)] = '1';
        if i > 0 {
            inp[8 + i - 1] = '1';
        }
        let mut outp = vec!['0'; 48];
        outp[24 + i] = '1';
        let _ = writeln!(
            pla,
            "{} {}",
            inp.into_iter().collect::<String>(),
            outp.into_iter().collect::<String>()
        );
    }

    // 24 combinational outputs y0..y23 reading inputs + buried registers r0..r11
    for i in 0..24 {
        let mut inp = vec!['-'; 20];
        inp[1 + (i % 7)] = '1';
        inp[8 + (i % 12)] = '1';
        let mut outp = vec!['0'; 48];
        outp[i] = '1';
        let _ = writeln!(
            pla,
            "{} {}",
            inp.into_iter().collect::<String>(),
            outp.into_iter().collect::<String>()
        );
    }
    pla.push_str(".e\n");

    let mut ir = parse_pla_tt2(&pla, "logic_double_36").unwrap();
    // Declare r0..r11 as buried registers (remove them from external outputs; keep y0..y23 as external outputs)
    ir.outputs.retain(|o| o.name.starts_with('y'));
    assert_eq!(ir.outputs.len(), 24);
    assert_eq!(ir.registers.len(), 12);

    let mut opts = FitterOptions::default();
    opts.jtag_enabled = false;

    let res = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &opts).unwrap();
    assert!(res.fit.used_macrocells <= 32);
    assert!(res.fit_report.contains("co-packed PT2 FF"));
}

#[test]
fn foldback_nand_collapses_wide_or_and_avoids_cascade() {
    // Function: `y = (en0 & en1 & (x0 | x1 | x2 | x3 | x4 | x5)) | (sel0 & sel1 & sel2)`
    // - Active-high SOP has 7 cubes (> 5 PTs)
    // - Active-low SOP (~y) has 3 * 3 = 9 cubes (> 7 PTs)
    // - Self-PT1 Foldback NAND (`PT1 = ~x0 & ~x1 & ~x2 & ~x3 & ~x4 & ~x5`, `FLB = x0|..|x5`)
    //   collapses all 6 `en0 & en1 & x_i` cubes into `en0 & en1 & FLB`, fitting in ONE macrocell (3 PTs, 0 cascades)!
    let pla = "\
.name foldback_demo
.i 11
.o 1
.ilb en0 en1 sel0 sel1 sel2 x0 x1 x2 x3 x4 x5
.ob y
11---1----- 1
11----1---- 1
11-----1--- 1
11------1-- 1
11-------1- 1
11--------1 1
--111------ 1
.e
";
    let ir = parse_pla_tt2(pla, "foldback_demo").unwrap();
    let res = compile_design(
        DeviceFamily::Atf1502As,
        "PLCC44",
        ir,
        &FitterOptions::default(),
    )
    .unwrap();

    assert_eq!(res.fit.used_foldbacks, 1);
    assert_eq!(res.fit.used_macrocells, 1);
    assert_eq!(res.fit.used_product_terms, 3);
    assert_eq!(res.fit.max_cascade_hops, 0);
}

#[test]
fn atf1508as_multiblock_datapath_and_packages() {
    // 64-bit loadable shift/toggle counter pipeline with async reset + enable:
    // exceeds ATF1504AS (64 MCs) when combined with a 4-output reduction/parity/decode block,
    // exercising blocks A..H, buried macrocells on unbonded slots, global CLK/CLR, `.jed`, `.svf`,
    // and automatic `verify_fitted_bitstream` hardware equivalence checking!
    let mut pla = String::new();
    pla.push_str(".name datapath_1508\n");
    let n_bits = 48usize;
    // Inputs: clk, rst, en, mode, sin + q0..q47 (via register feedback)
    let mut ilb = vec![
        "clk".to_string(),
        "rst".to_string(),
        "en".to_string(),
        "mode".to_string(),
        "sin".to_string(),
    ];
    for i in 0..n_bits {
        ilb.push(format!("q{i}.Q"));
    }
    let mut ob = Vec::new();
    for i in 0..n_bits {
        ob.push(format!("q{i}.T"));
        ob.push(format!("q{i}.C"));
        ob.push(format!("q{i}.AR"));
    }
    for j in 0..4 {
        ob.push(format!("grp{j}"));
    }
    let n_in = ilb.len();
    let n_out = ob.len();
    let _ = writeln!(pla, ".i {n_in}");
    let _ = writeln!(pla, ".o {n_out}");
    let _ = writeln!(pla, ".ilb {}", ilb.join(" "));
    let _ = writeln!(pla, ".ob {}", ob.join(" "));
    let _ = writeln!(pla, ".type f");
    let _ = writeln!(pla, ".phase {}", "1".repeat(n_out));

    // Each bit i: T_i = (en & mode & q0..q_{i-1}) | (en & ~mode & (q_i ^ prev)), C = clk, AR = rst
    for i in 0..n_bits {
        // Clock & reset cubes
        let mut inp_c = vec!['-'; n_in];
        inp_c[0] = '1';
        let mut out_c = vec!['0'; n_out];
        out_c[i * 3 + 1] = '1';
        let _ = writeln!(pla, "{} {}", inp_c.into_iter().collect::<String>(), out_c.into_iter().collect::<String>());

        let mut inp_r = vec!['-'; n_in];
        inp_r[1] = '1';
        let mut out_r = vec!['0'; n_out];
        out_r[i * 3 + 2] = '1';
        let _ = writeln!(pla, "{} {}", inp_r.into_iter().collect::<String>(), out_r.into_iter().collect::<String>());

        // Mode 1: increment (toggle when all lower bits == 1; capped at 5 bits per chunk for fast SOP)
        let mut inp_inc = vec!['-'; n_in];
        inp_inc[2] = '1';
        inp_inc[3] = '1';
        let lo = i.saturating_sub(4);
        for k in lo..i {
            inp_inc[5 + k] = '1';
        }
        let mut out_t = vec!['0'; n_out];
        out_t[i * 3] = '1';
        let _ = writeln!(pla, "{} {}", inp_inc.into_iter().collect::<String>(), out_t.iter().copied().collect::<String>());

        // Mode 0: shift (toggle when q_i != prev)
        let prev_idx = if i == 0 { 4 } else { 5 + (i - 1) };
        let mut inp_s0 = vec!['-'; n_in];
        inp_s0[2] = '1';
        inp_s0[3] = '0';
        inp_s0[5 + i] = '0';
        inp_s0[prev_idx] = '1';
        let _ = writeln!(pla, "{} {}", inp_s0.into_iter().collect::<String>(), out_t.iter().copied().collect::<String>());

        let mut inp_s1 = vec!['-'; n_in];
        inp_s1[2] = '1';
        inp_s1[3] = '0';
        inp_s1[5 + i] = '1';
        inp_s1[prev_idx] = '0';
        let _ = writeln!(pla, "{} {}", inp_s1.into_iter().collect::<String>(), out_t.iter().copied().collect::<String>());
    }

    // 4 wide OR-reduction outputs spanning all 48 registers (forcing multi-block UIM routing!)
    for j in 0..4 {
        let mut out_g = vec!['0'; n_out];
        out_g[n_bits * 3 + j] = '1';
        let out_s: String = out_g.into_iter().collect();
        for b in (j * 12)..((j + 1) * 12) {
            let mut inp_g = vec!['-'; n_in];
            inp_g[5 + b] = '1';
            let _ = writeln!(pla, "{} {}", inp_g.into_iter().collect::<String>(), out_s);
        }
    }
    pla.push_str(".e\n");

    let base_ir = parse_pla_tt2(&pla, "datapath_1508").unwrap();
    for pkg in ["PLCC84", "TQFP100", "PQFP160"] {
        let mut opts = FitterOptions::default();
        opts.jtag_enabled = true;
        let res = compile_design(DeviceFamily::Atf1508As, pkg, base_ir.clone(), &opts)
            .unwrap_or_else(|e| panic!("ATF1508AS-{pkg} compile failed: {e}"));
        assert!(res.fit.used_macrocells >= 52 && res.fit.used_macrocells <= 128);
        let parsed = parse_jed(&res.jed_text).unwrap();
        assert_eq!(parsed.fuses.len(), 74136);
        assert_eq!(parsed.fuses, res.fit.fuses);
        assert!(res.svf_text.contains("0150803f"));
    }
}

#[test]
fn atf1508as_wide_64bit_counter_exceeds_single_block_uim() {
    use atf15xx_fitter::ir::{CpldIr, Cube, IrOutput, IrRegister, SignalKind, Sop, StorageKind};

    let mut ir = CpldIr::new("cnt64_ar_ce");
    let clk = ir.intern_signal("clk", SignalKind::InputPad).unwrap();
    let rst = ir.intern_signal("rst", SignalKind::InputPad).unwrap();
    let ce = ir.intern_signal("ce", SignalKind::InputPad).unwrap();
    ir.inputs.push(("clk".to_string(), clk));
    ir.inputs.push(("rst".to_string(), rst));
    ir.inputs.push(("ce".to_string(), ce));
    ir.pin_constraints.insert("clk".to_string(), 83);
    ir.pin_constraints.insert("rst".to_string(), 1);
    ir.pin_constraints.insert("ce".to_string(), 2);

    let q_pins: [u16; 64] = [
        4, 5, 6, 8, 9, 10, 11, 12, 14, 15, 16, 17, 18, 20, 21, 22,
        23, 24, 25, 27, 28, 29, 30, 31, 33, 34, 35, 36, 37, 39, 40, 41,
        44, 45, 46, 48, 49, 50, 51, 52, 54, 55, 56, 57, 58, 60, 61, 62,
        63, 64, 65, 67, 68, 69, 70, 71, 73, 74, 75, 76, 77, 79, 80, 81,
    ];
    let mut q_sigs = Vec::with_capacity(64);
    for (i, &pin) in q_pins.iter().enumerate() {
        let name = format!("q[{i}]");
        let sig = ir.intern_signal(&name, SignalKind::Register).unwrap();
        q_sigs.push(sig);
        ir.pin_constraints.insert(name, pin);
    }

    for i in 0..64 {
        let mut t_cube = Cube::tautology().with_lit(ce, true);
        for &prev in &q_sigs[..i] {
            t_cube = t_cube.with_lit(prev, true);
        }
        // Build Yosys-style DFF `D = q[i] ^ (ce & q[0..i-1])` to verify wide D->T pre-conversion + factoring
        let d_sop = atf15xx_fitter::opt::xor_sop(
            &Sop::var(q_sigs[i], true),
            &Sop {
                cubes: vec![t_cube],
            },
        );
        ir.registers.push(IrRegister {
            signal: q_sigs[i],
            kind: StorageKind::Dff,
            data: d_sop,
            clk: Sop::var(clk, true),
            ce: None,
            ar: Some(Sop::var(rst, true)),
            ap: None,
            init: None,
            fast_input_pad: None,
        });
        ir.outputs.push(IrOutput {
            name: format!("q[{i}]"),
            data: Sop::var(q_sigs[i], true),
            direct_reg: Some(i),
            oe: None,
            bidir_feedback_sig: None,
            open_drain: false,
            fast_slew: true,
        });
    }

    let mut opts = FitterOptions::default();
    opts.jtag_enabled = false;
    let res = compile_design(DeviceFamily::Atf1508As, "PLCC84", ir, &opts)
        .expect("ATF1508AS-PLCC84 64-bit counter should factor wide carry cones and fit");
    assert!(
        res.fit.used_macrocells >= 68 && res.fit.used_macrocells <= 72,
        "expected 68..=72 macrocells for 64-bit DFF counter, got {}",
        res.fit.used_macrocells
    );
    let parsed = parse_jed(&res.jed_text).unwrap();
    assert_eq!(parsed.fuses.len(), 74136);
    assert_eq!(parsed.fuses, res.fit.fuses);
}

#[test]
fn near_full_chip_scavenges_neighbor_foldbacks_to_fit() {
    use atf15xx_fitter::ir::{CpldIr, Cube, IrOutput, IrRegister, SignalKind, Sop, StorageKind};

    // 30 buried 1-PT D-FFs + 2 wide 11-cube combinational outputs on a 32-MC ATF1502AS (jtag off):
    // without neighbor PT1 Foldback scavenging, 30 + 2*2 = 34 MCs > 32 MCs (cannot fit!).
    let mut ir = CpldIr::new("full32_flb_scavenge");
    let clk = ir.intern_signal("clk", SignalKind::InputPad).unwrap();
    let rst = ir.intern_signal("rst", SignalKind::InputPad).unwrap();
    let din = ir.intern_signal("din", SignalKind::InputPad).unwrap();
    ir.inputs.push(("clk".to_string(), clk));
    ir.inputs.push(("rst".to_string(), rst));
    ir.inputs.push(("din".to_string(), din));
    ir.pin_constraints.insert("clk".to_string(), 43);
    ir.pin_constraints.insert("rst".to_string(), 1);

    let mut mk_in = |name: &str| {
        let s = ir.intern_signal(name, SignalKind::InputPad).unwrap();
        ir.inputs.push((name.to_string(), s));
        s
    };
    let g0 = mk_in("g0");
    let g1 = mk_in("g1");
    let g2 = mk_in("g2");
    let x: [usize; 9] = [
        mk_in("x0"),
        mk_in("x1"),
        mk_in("x2"),
        mk_in("x3"),
        mk_in("x4"),
        mk_in("x5"),
        mk_in("x6"),
        mk_in("x7"),
        mk_in("x8"),
    ];

    let mut sr = Vec::with_capacity(30);
    for i in 0..30 {
        let sig = ir.intern_signal(&format!("sr{i}"), SignalKind::Register).unwrap();
        sr.push(sig);
    }
    for i in 0..30 {
        let src = if i == 0 { din } else { sr[i - 1] };
        ir.registers.push(IrRegister {
            signal: sr[i],
            kind: StorageKind::Dff,
            data: Sop::var(src, true),
            clk: Sop::var(clk, true),
            ce: None,
            ar: Some(Sop::var(rst, true)),
            ap: None,
            init: None,
            fast_input_pad: None,
        });
    }

    // Build two 11-cube combinational outputs:
    // (g0 & (x0|x1|x2)) | (g1 & (x3|x4|x5)) | (g2 & (x6|x7|x8)) | (sr_a & sr_b) | (sr_c & sr_d)
    let build_wide_out = |a: usize, b: usize, c: usize, d: usize| -> Sop {
        let mut cubes = Vec::with_capacity(11);
        for k in 0..3 {
            cubes.push(Cube::tautology().with_lit(g0, true).with_lit(x[k], true));
        }
        for k in 3..6 {
            cubes.push(Cube::tautology().with_lit(g1, true).with_lit(x[k], true));
        }
        for k in 6..9 {
            cubes.push(Cube::tautology().with_lit(g2, true).with_lit(x[k], true));
        }
        cubes.push(Cube::tautology().with_lit(a, true).with_lit(b, true));
        cubes.push(Cube::tautology().with_lit(c, true).with_lit(d, true));
        Sop { cubes }
    };

    ir.outputs.push(IrOutput {
        name: "out_a".to_string(),
        data: build_wide_out(sr[11], sr[12], sr[13], sr[14]),
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "out_b".to_string(),
        data: build_wide_out(sr[26], sr[27], sr[28], sr[29]),
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });

    let mut opts = FitterOptions::default();
    opts.jtag_enabled = false;
    let res = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &opts)
        .expect("32-MC ATF1502AS should scavenge neighbor PT1 foldbacks to fit 30 FFs + two 11-cube outputs");
    assert_eq!(res.fit.used_macrocells, 32);
    assert!(
        res.fit.used_foldbacks >= 6,
        "expected >= 6 foldbacks, got {}",
        res.fit.used_foldbacks
    );
    assert_eq!(res.fit.max_cascade_hops, 0);
}

#[test]
fn optimize_speed_flattens_critical_path_into_single_level_cascades() {
    use atf15xx_fitter::ir::{CpldIr, Cube, IrNode, IrOutput, IrRegister, SignalKind, Sop, StorageKind};
    use atf15xx_fitter::opt::{and_sop, or_sop};

    let mut ir = CpldIr::new("speed_flatten_3lvl");
    let mut mk_in = |name: &str| {
        let s = ir.intern_signal(name, SignalKind::InputPad).unwrap();
        ir.inputs.push((name.to_string(), s));
        s
    };

    let clk = mk_in("clk");
    let a: [usize; 6] = [mk_in("a0"), mk_in("a1"), mk_in("a2"), mk_in("a3"), mk_in("a4"), mk_in("a5")];
    let b: [usize; 5] = [mk_in("b0"), mk_in("b1"), mk_in("b2"), mk_in("b3"), mk_in("b4")];
    let c: [usize; 5] = [mk_in("c0"), mk_in("c1"), mk_in("c2"), mk_in("c3"), mk_in("c4")];
    let d: [usize; 4] = [mk_in("d0"), mk_in("d1"), mk_in("d2"), mk_in("d3")];
    let e0 = mk_in("e0");
    let e1 = mk_in("e1");
    let g0 = mk_in("g0");
    ir.pin_constraints.insert("clk".to_string(), 43);

    let n1_sig = ir.intern_signal("n1", SignalKind::CombNode).unwrap();
    let n2a_sig = ir.intern_signal("n2a", SignalKind::CombNode).unwrap();
    let n2b_sig = ir.intern_signal("n2b", SignalKind::CombNode).unwrap();
    let q_sig = ir.intern_signal("q_out", SignalKind::Register).unwrap();

    // Stage 1 (4 cubes so area mode keeps n1 uncollapsed):
    // n1 = (a0 & a1) | (a2 & a3) | (a4 & a5) | (a0 & a2 & a4)
    let n1_expr = Sop {
        cubes: vec![
            Cube::tautology().with_lit(a[0], true).with_lit(a[1], true),
            Cube::tautology().with_lit(a[2], true).with_lit(a[3], true),
            Cube::tautology().with_lit(a[4], true).with_lit(a[5], true),
            Cube::tautology().with_lit(a[0], true).with_lit(a[2], true).with_lit(a[4], true),
        ],
    };
    ir.nodes.push(IrNode { signal: n1_sig, expr: n1_expr });

    // Stage 2 (3 cubes each; collapsing n1 expands each to 6 cubes / 2 MCs so area mode keeps 3 levels)
    let n2a_expr = Sop {
        cubes: vec![
            Cube::tautology().with_lit(n1_sig, true).with_lit(b[0], true),
            Cube::tautology().with_lit(b[1], true).with_lit(b[2], true),
            Cube::tautology().with_lit(b[3], true).with_lit(b[4], true),
        ],
    };
    let n2b_expr = Sop {
        cubes: vec![
            Cube::tautology().with_lit(n1_sig, true).with_lit(c[0], true),
            Cube::tautology().with_lit(c[1], true).with_lit(c[2], true),
            Cube::tautology().with_lit(c[3], true).with_lit(c[4], true),
        ],
    };
    ir.nodes.push(IrNode { signal: n2a_sig, expr: n2a_expr });
    ir.nodes.push(IrNode { signal: n2b_sig, expr: n2b_expr });

    let y0_expr = Sop {
        cubes: vec![
            Cube::tautology().with_lit(n2a_sig, true).with_lit(d[0], true),
            Cube::tautology().with_lit(n2b_sig, true).with_lit(d[1], true),
            Cube::tautology().with_lit(e0, true).with_lit(e1, true),
        ],
    };
    let y1_expr = Sop {
        cubes: vec![
            Cube::tautology().with_lit(n2a_sig, true).with_lit(d[2], true),
            Cube::tautology().with_lit(n2b_sig, true).with_lit(d[3], true),
        ],
    };
    let q_expr = Sop {
        cubes: vec![
            Cube::tautology().with_lit(n2a_sig, true).with_lit(d[0], true),
            Cube::tautology().with_lit(n2b_sig, true).with_lit(d[3], true),
        ],
    };
    let mut a_or = Sop::zero();
    for &ai in &a {
        a_or = or_sop(&a_or, &Sop::var(ai, true));
    }
    let y_flb_expr = and_sop(&Sop::var(g0, true), &a_or);

    ir.registers.push(IrRegister {
        signal: q_sig,
        kind: StorageKind::Dff,
        data: q_expr,
        clk: Sop::var(clk, true),
        ce: None,
        ar: None,
        ap: None,
        init: None,
        fast_input_pad: None,
    });
    ir.outputs.push(IrOutput {
        name: "y0".to_string(),
        data: y0_expr,
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "y1".to_string(),
        data: y1_expr,
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "y_flb".to_string(),
        data: y_flb_expr,
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "q_out".to_string(),
        data: Sop::var(q_sig, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });

    let area_opts = FitterOptions::default();
    let mut speed_opts = FitterOptions::default();
    speed_opts.optimize_speed = true;

    let res_area = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir.clone(), &area_opts)
        .expect("area mode compile failed");
    let res_speed = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &speed_opts)
        .expect("speed mode compile failed");

    assert!(
        res_area.fit.max_comb_levels >= 3,
        "expected >= 3 levels in area mode, got {}",
        res_area.fit.max_comb_levels
    );
    assert_eq!(
        res_speed.fit.max_comb_levels, 1,
        "expected 1 level in speed mode, got {}",
        res_speed.fit.max_comb_levels
    );
    assert!(
        res_speed.fit.used_macrocells > res_area.fit.used_macrocells,
        "expected speed mode ({}) to spend more MCs than area mode ({})",
        res_speed.fit.used_macrocells,
        res_area.fit.used_macrocells
    );
    assert_eq!(
        res_speed.fit.used_foldbacks, 0,
        "expected 0 foldbacks in speed mode, got {}",
        res_speed.fit.used_foldbacks
    );
    assert!(
        res_speed.fit.max_cascade_hops >= 1,
        "expected parallel cascades in speed mode"
    );
    assert!(
        res_speed.timing.max_tpd_ns < res_area.timing.max_tpd_ns,
        "expected faster tPD in speed mode ({}) vs area mode ({})",
        res_speed.timing.max_tpd_ns,
        res_area.timing.max_tpd_ns
    );
    assert!(
        res_speed.timing.est_fmax_mhz.unwrap() > res_area.timing.est_fmax_mhz.unwrap(),
        "expected higher Fmax in speed mode ({:?}) vs area mode ({:?})",
        res_speed.timing.est_fmax_mhz,
        res_area.timing.est_fmax_mhz
    );
}

#[test]
fn logic_doubling_preserves_ce_on_pterm_and_non_gclk_clocks() {
    use atf15xx_fitter::ir::{CpldIr, Cube, IrOutput, IrRegister, SignalKind, Sop, StorageKind};

    let mut ir = CpldIr::new("ld_ce_pterm");
    let mut mk_in = |name: &str| {
        let s = ir.intern_signal(name, SignalKind::InputPad).unwrap();
        ir.inputs.push((name.to_string(), s));
        s
    };
    let a = mk_in("a");
    let b = mk_in("b");
    let d0 = mk_in("d0");
    let d1 = mk_in("d1");
    let ce0 = mk_in("ce0");
    let ce1 = mk_in("ce1");
    let clk_io = mk_in("clk_io");
    // Pin-constrain clk_io to a normal I/O pin (not C1/C2) so it cannot use GCLK
    ir.pin_constraints.insert("clk_io".to_string(), 4);

    let q0 = ir.intern_signal("q0", SignalKind::Register).unwrap();
    let q1 = ir.intern_signal("q1", SignalKind::Register).unwrap();
    // Buried 1-cube D-FF with CE and product-term clock `a & b`
    ir.registers.push(IrRegister {
        signal: q0,
        kind: StorageKind::Dff,
        data: Sop::var(d0, true),
        clk: Sop {
            cubes: vec![Cube::tautology().with_lit(a, true).with_lit(b, true)],
        },
        ce: Some(Sop::var(ce0, true)),
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    // Buried 1-cube D-FF with CE and non-GCLK single-input clock `clk_io`
    ir.registers.push(IrRegister {
        signal: q1,
        kind: StorageKind::Dff,
        data: Sop::var(d1, true),
        clk: Sop::var(clk_io, true),
        ce: Some(Sop::var(ce1, true)),
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    // Combinational outputs eligible as Logic Doubling hosts
    ir.outputs.push(IrOutput {
        name: "y0".to_string(),
        data: Sop::var(q0, true),
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "y1".to_string(),
        data: Sop::var(q1, true),
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "host0".to_string(),
        data: Sop {
            cubes: vec![
                Cube::tautology().with_lit(a, true),
                Cube::tautology().with_lit(b, true),
                Cube::tautology().with_lit(d0, true),
            ],
        },
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });

    // Built-in round-trip verifier proves CE is never dropped on either register
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &FitterOptions::default())
        .expect("Logic Doubling with PT/non-GCLK CE must preserve CE and verify");
}

#[test]
fn mixed_polarity_gclr_and_mc1_five_cube_reg_legalizes_cleanly() {
    use atf15xx_fitter::ir::{CpldIr, Cube, IrOutput, IrRegister, SignalKind, Sop, StorageKind};

    let mut ir = CpldIr::new("mixed_gclr_mc1");
    let mut mk_in = |name: &str| {
        let s = ir.intern_signal(name, SignalKind::InputPad).unwrap();
        ir.inputs.push((name.to_string(), s));
        s
    };
    let clk = mk_in("clk");
    let rst = mk_in("rst");
    let x0 = mk_in("x0");
    let x1 = mk_in("x1");
    let x2 = mk_in("x2");
    let x3 = mk_in("x3");
    let x4 = mk_in("x4");
    ir.pin_constraints.insert("clk".to_string(), 43);
    ir.pin_constraints.insert("rst".to_string(), 1); // R pad (GCLR)

    let q_pos = ir.intern_signal("q_pos", SignalKind::Register).unwrap();
    let q_neg = ir.intern_signal("q_neg", SignalKind::Register).unwrap();
    let q_tff = ir.intern_signal("q_tff", SignalKind::Register).unwrap();

    let five_cubes = Sop {
        cubes: vec![
            Cube::tautology().with_lit(x0, true).with_lit(x1, true),
            Cube::tautology().with_lit(x1, false).with_lit(x2, true),
            Cube::tautology().with_lit(x2, false).with_lit(x3, true),
            Cube::tautology().with_lit(x3, false).with_lit(x4, true),
            Cube::tautology().with_lit(x0, false).with_lit(x4, false),
        ],
    };
    // q_neg uses ~rst on R (non-dominant polarity if q_pos takes GCLR), locked to MC1 (0 upstream donors)
    ir.registers.push(IrRegister {
        signal: q_pos,
        kind: StorageKind::Dff,
        data: Sop::var(x0, true),
        clk: Sop::var(clk, true),
        ce: None,
        ar: Some(Sop::var(rst, true)),
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir.registers.push(IrRegister {
        signal: q_neg,
        kind: StorageKind::Dff,
        data: five_cubes.clone(),
        clk: Sop::var(clk, true),
        ce: None,
        ar: Some(Sop::var(rst, false)),
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    // Also verify Tff locked-cascade legalization on MC2
    ir.registers.push(IrRegister {
        signal: q_tff,
        kind: StorageKind::Tff,
        data: five_cubes,
        clk: Sop::var(clk, true),
        ce: None,
        ar: Some(Sop::var(rst, false)),
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir.outputs.push(IrOutput {
        name: "q_pos".to_string(),
        data: Sop::var(q_pos, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "q_neg".to_string(),
        data: Sop::var(q_neg, true),
        direct_reg: Some(1),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "q_tff".to_string(),
        data: Sop::var(q_tff, true),
        direct_reg: Some(2),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.mc_constraints.insert("q_neg".to_string(), 1);
    ir.mc_constraints.insert("q_tff".to_string(), 17);

    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &FitterOptions::default())
        .expect("mixed-polarity GCLR and MC1/MC9 5-cube DFF/TFF must not underflow or fail");
}

#[test]
fn explicit_init_power_on_state_and_yosys_multibit_init() {
    use atf15xx_fitter::chipdb::ChipDb;
    use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;
    use atf15xx_fitter::verify::decode::decode_fuses;

    // Multi-bit MSB-first `"init": "1010"` on bits [20, 21, 22, 23] =>
    // b[0]=0, b[1]=1, b[2]=0, b[3]=1!
    let json = r#"{
      "modules": {
        "init_demo": {
          "attributes": { "top": "00000000000000000000000000000001" },
          "ports": {
            "clk": { "direction": "input", "bits": [2] },
            "d":   { "direction": "input", "bits": [3, 4, 5, 6] },
            "q":   { "direction": "output", "bits": [10, 11, 12, 13] }
          },
          "cells": {
            "ff0": { "type": "$_DFF_P_", "connections": { "C": [2], "D": [3], "Q": [10] } },
            "ff1": { "type": "$_DFF_P_", "connections": { "C": [2], "D": [4], "Q": [11] } },
            "ff2": { "type": "$_DFF_P_", "connections": { "C": [2], "D": [5], "Q": [12] } },
            "ff3": { "type": "$_DFF_P_", "connections": { "C": [2], "D": [6], "Q": [13] } }
          },
          "netnames": {
            "clk": { "bits": [2] },
            "d": { "bits": [3, 4, 5, 6] },
            "q": { "bits": [10, 11, 12, 13], "attributes": { "init": "1010" } }
          }
        }
      }
    }"#;

    let ir = parse_yosys_json(json, None).expect("parse init_demo JSON");
    let expected = [Some(false), Some(true), Some(false), Some(true)];
    for i in 0..4 {
        let ridx = ir.outputs[i].direct_reg.unwrap();
        assert_eq!(ir.registers[ridx].init, expected[i]);
    }

    let res = compile_design(
        DeviceFamily::Atf1502As,
        "PLCC44",
        ir.clone(),
        &FitterOptions::default(),
    )
    .expect("compile init_demo");
    let db = ChipDb::get(DeviceFamily::Atf1502As).unwrap();
    let decoded = decode_fuses(db, &res.fit.fuses).unwrap();
    let por = decoded.power_on_state();
    for i in 0..4 {
        let ridx = ir.outputs[i].direct_reg.unwrap();
        let mc_idx = res.fit.register_mcs[&ridx];
        assert_eq!(Some(por.ff_q[mc_idx]), expected[i]);
    }
}

#[test]
fn open_drain_default_zero_ce_latch_and_pin_constraints() {
    use atf15xx_fitter::frontend::constraints::apply_pin_constraints;
    use atf15xx_fitter::ir::{CpldIr, IrOutput, IrRegister, SignalKind, Sop, StorageKind};

    let mut ir = CpldIr::new("opts_test");
    let clk = ir.intern_signal("clk", SignalKind::InputPad).unwrap();
    let d = ir.intern_signal("d", SignalKind::InputPad).unwrap();
    ir.inputs.push(("clk".to_string(), clk));
    ir.inputs.push(("d".to_string(), d));

    let ql = ir.intern_signal("ql", SignalKind::Register).unwrap();
    let qhold = ir.intern_signal("qhold", SignalKind::Register).unwrap();
    ir.registers.push(IrRegister {
        signal: ql,
        kind: StorageKind::Latch,
        data: Sop::var(d, true),
        clk: Sop::var(clk, true),
        ce: None,
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir.registers.push(IrRegister {
        signal: qhold,
        kind: StorageKind::Dff,
        data: Sop::var(d, true),
        clk: Sop::var(clk, true),
        ce: Some(Sop::zero()),
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir.outputs.push(IrOutput {
        name: "ql".to_string(),
        data: Sop::var(ql, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "qhold".to_string(),
        data: Sop::var(qhold, true),
        direct_reg: Some(1),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });

    apply_pin_constraints(&mut ir, "clk = 43\nql = 4 MC=5\n").expect("valid MC=5");
    assert_eq!(ir.mc_constraints.get("ql"), Some(&5));
    assert!(apply_pin_constraints(&mut ir, "ql = 4 MC=999\n").is_err());

    let mut opts = FitterOptions::default();
    opts.open_drain_default = true;
    opts.fast_slew_default = false;
    opts.low_power = true;
    opts.pin_keeper = true;
    opts.security = true;
    opts.power_reset_hysteresis = true;
    opts.ues_ascii = Some([b'A', b'7']);
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &opts)
        .expect("open_drain_default + zero CE + latch + global config fuses must pass verification");
}

#[test]
fn adversarial_parsers_fail_safely_without_panic_oom_or_stack_overflow() {
    use atf15xx_fitter::bitstream::jedec::JedecFile;
    use atf15xx_fitter::frontend::pla_tt2::parse_pla_tt2;
    use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;

    // 1. Malformed $sop with huge WIDTH/DEPTH and missing A connection
    let bad_sop = r#"{
      "modules": {
        "m": {
          "ports": { "y": { "direction": "output", "bits": [2] } },
          "cells": {
            "s": {
              "type": "$sop",
              "parameters": { "WIDTH": 999999, "DEPTH": 999999, "TABLE": "01" },
              "connections": { "Y": [2] }
            }
          }
        }
      }
    }"#;
    assert!(parse_yosys_json(bad_sop, None).is_err());

    // 2. Empty connections array must return Err instead of panicking
    let empty_conn = r#"{
      "modules": {
        "m": {
          "ports": { "y": { "direction": "output", "bits": [2] } },
          "cells": { "f": { "type": "$_DFF_P_", "connections": { "Q": [] } } }
        }
      }
    }"#;
    assert!(parse_yosys_json(empty_conn, None).is_err());

    // 3. 5,000-deep $_NOT_ chain must not stack-overflow
    let mut cells = String::new();
    for i in 0..5000 {
        if i > 0 {
            cells.push(',');
        }
        cells.push_str(&format!(
            r#""n{i}":{{"type":"$_NOT_","connections":{{"A":[{}],"Y":[{}]}}}}"#,
            i + 2,
            i + 3
        ));
    }
    let deep_json = format!(
        r#"{{"modules":{{"deep":{{"ports":{{"a":{{"direction":"input","bits":[2]}},"y":{{"direction":"output","bits":[5002]}}}},"cells":{{{cells}}}}}}}}}"#
    );
    let deep_ir = parse_yosys_json(&deep_json, None).expect("5000-deep NOT chain should succeed");
    assert_eq!(deep_ir.outputs.len(), 1);

    // 4. JEDEC huge QF rejection + multi-byte UTF-8 after ETX + control-char sanitization
    assert!(parse_jed("\x02t*\nQF999999999999*\n\x030000").is_err());
    let utf8_jed = parse_jed("\x02t*\nQF8*\nF0*\nC0000*\n\x03ééé");
    assert!(utf8_jed.is_err());
    let mut j = JedecFile::new("bad\x03\x02*\x00name", vec![0; 8]);
    j.notes.push("note\x03*end".to_string());
    let rendered = j.to_jed_string();
    let reparsed = parse_jed(&rendered).expect("sanitized JEDEC must round-trip cleanly");
    assert!(!reparsed.design_spec.contains('\x03'));
    assert!(!reparsed.design_spec.contains('\x02'));
    assert!(!reparsed.design_spec.contains('\x00'));

    // 5. PLA bounds, non-ASCII safety, and 25-cube active-low De Morgan blowup guard
    assert!(parse_pla_tt2(".i 99999999999999999999\n.o 1\n.e\n", "ovf").is_err());
    assert!(parse_pla_tt2(".i 2\n.o 1\näää\n.e\n", "utf8").is_err());
    let mut big_pla = String::from(".i 50\n.o 1\n.phase 0\n");
    for g in 0..25 {
        let mut pat = vec!['-'; 50];
        pat[2 * g] = '1';
        pat[2 * g + 1] = '1';
        big_pla.push_str(&pat.iter().collect::<String>());
        big_pla.push_str(" 1\n");
    }
    big_pla.push_str(".e\n");
    assert!(parse_pla_tt2(&big_pla, "demorgan_bomb").is_err());
}

#[test]
fn locked_mc1_pt2_xor_overflow_buried_mc_lock_and_standalone_mc_constraints() {
    use atf15xx_fitter::frontend::constraints::apply_pin_constraints;
    use atf15xx_fitter::ir::{CpldIr, IrOutput, IrRegister, SignalKind, Sop, StorageKind};
    use atf15xx_fitter::opt::{and_sop, or_sop, xor_sop};

    // 1. PT2-XOR output `y = p ^ (a0&b0 | a1&b1 | a2&b2 | a3&b3 | a4&b4 | a5&b5)` locked to MC1
    //    (0 upstream cascade donors): must NOT silently invert under `legalize_locked_cascades`.
    let mut ir = CpldIr::new("mc1_pt2_xor_check");
    let mut mk_in = |name: &str| {
        let s = ir.intern_signal(name, SignalKind::InputPad).unwrap();
        ir.inputs.push((name.to_string(), s));
        s
    };
    let p = mk_in("p");
    let clk = mk_in("clk");
    let mut inner = Sop::zero();
    for k in 0..6 {
        let ak = mk_in(&format!("a{k}"));
        let bk = mk_in(&format!("b{k}"));
        inner = or_sop(&inner, &and_sop(&Sop::var(ak, true), &Sop::var(bk, true)));
    }
    let y_expr = xor_sop(&Sop::var(p, true), &inner);
    ir.outputs.push(IrOutput {
        name: "y_xor".to_string(),
        data: y_expr,
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    // Eligible Logic Doubling host output + buried 1-PT D-FF explicitly locked to MC18
    ir.outputs.push(IrOutput {
        name: "ld_host".to_string(),
        data: or_sop(&Sop::var(p, true), &Sop::var(clk, true)),
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    let q_bur = ir.intern_signal("q_bur", SignalKind::Register).unwrap();
    ir.registers.push(IrRegister {
        signal: q_bur,
        kind: StorageKind::Dff,
        data: Sop::var(p, true),
        clk: Sop::var(clk, true),
        ce: None,
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir.outputs.push(IrOutput {
        name: "q_obs".to_string(),
        data: Sop::var(q_bur, true),
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });

    // Standalone MC= and MC <n> syntax + range checks
    apply_pin_constraints(&mut ir, "clk = 43\ny_xor MC=1\nq_bur = MC 18\n")
        .expect("standalone MC=1 and MC 18 should parse");
    assert_eq!(ir.mc_constraints.get("y_xor"), Some(&1));
    assert_eq!(ir.mc_constraints.get("q_bur"), Some(&18));
    assert!(apply_pin_constraints(&mut ir, "bad = MC0\n").is_err());
    assert!(apply_pin_constraints(&mut ir, "bad = MC999\n").is_err());
    assert!(apply_pin_constraints(&mut ir, "bad = ééé\n").is_err());

    let res = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &FitterOptions::default())
        .expect("locked MC1 PT2-XOR + buried MC18 lock must compile and verify against orig_ir");
    assert_eq!(
        res.fit.register_mcs.get(&0),
        Some(&17),
        "buried register q_bur locked to MC18 must remain at MC18 (0-based 17), not be co-packed"
    );
}

#[test]
fn fast_slew_override_beats_slow_default_and_mc1_non_gclk_ce_folds_cleanly() {
    use atf15xx_fitter::chipdb::ChipDb;
    use atf15xx_fitter::frontend::constraints::apply_pin_constraints;
    use atf15xx_fitter::ir::{CpldIr, Cube, IrOutput, IrRegister, SignalKind, Sop, StorageKind};
    use atf15xx_fitter::verify::decode::decode_fuses;

    let mut ir = CpldIr::new("slew_and_mc1_ce");
    let mut mk_in = |name: &str| {
        let s = ir.intern_signal(name, SignalKind::InputPad).unwrap();
        ir.inputs.push((name.to_string(), s));
        s
    };
    let clk_io = mk_in("clk_io");
    let ce = mk_in("ce");
    let x0 = mk_in("x0");
    let x1 = mk_in("x1");
    let x2 = mk_in("x2");
    let x3 = mk_in("x3");
    let x4 = mk_in("x4");
    let q = ir.intern_signal("q", SignalKind::Register).unwrap();
    let d_five = Sop {
        cubes: vec![
            Cube::tautology().with_lit(x0, true).with_lit(x1, true),
            Cube::tautology().with_lit(x1, false).with_lit(x2, true),
            Cube::tautology().with_lit(x2, false).with_lit(x3, true),
            Cube::tautology().with_lit(x3, false).with_lit(x4, true),
            Cube::tautology().with_lit(x0, false).with_lit(x4, false),
        ],
    };
    ir.registers.push(IrRegister {
        signal: q,
        kind: StorageKind::Dff,
        data: d_five,
        clk: Sop::var(clk_io, true),
        ce: Some(Sop::var(ce, true)),
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir.outputs.push(IrOutput {
        name: "q".to_string(),
        data: Sop::var(q, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "y_slow".to_string(),
        data: Sop::var(x0, true),
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    apply_pin_constraints(&mut ir, "clk_io = 5\nq MC=1 FAST\ny_slow = 6\n").unwrap();

    let mut opts = FitterOptions::default();
    opts.fast_slew_default = false;
    let res = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &opts)
        .expect("MC1 non-GCLK CE fold + explicit FAST override under slow default must succeed");
    let db = ChipDb::get(DeviceFamily::Atf1502As).unwrap();
    let decoded = decode_fuses(db, &res.fit.fuses).unwrap();
    let q_mc = db.pad_to_macrocell(&res.fit.output_pads["q"]).unwrap();
    let y_mc = db.pad_to_macrocell(&res.fit.output_pads["y_slow"]).unwrap();
    assert_eq!(decoded.macrocells[q_mc].opts["slew_rate"], "fast");
    assert_eq!(decoded.macrocells[y_mc].opts["slew_rate"], "slow");
}

#[test]
fn multibit_logic_ops_tribuf_disabled_direct_reg_and_validation() {
    use atf15xx_fitter::bitstream::svf::generate_svf;
    use atf15xx_fitter::frontend::pla_tt2::parse_pla_tt2;
    use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;
    use atf15xx_fitter::ir::{CpldIr, IrOutput, IrRegister, SignalKind, Sop, StorageKind};

    // 1. Multi-bit $logic_not / $logic_and / $logic_or / $tribuf must NOT truncate to bit 0
    let json = r#"{
      "modules": {
        "logic_mb": {
          "attributes": { "top": "00000000000000000000000000000001" },
          "ports": {
            "a":   { "direction": "input",  "bits": [2, 3] },
            "b":   { "direction": "input",  "bits": [4, 5] },
            "en":  { "direction": "input",  "bits": [6] },
            "yn":  { "direction": "output", "bits": [10] },
            "ya":  { "direction": "output", "bits": [11] },
            "yo":  { "direction": "output", "bits": [12] },
            "tri": { "direction": "output", "bits": [13, 14] }
          },
          "cells": {
            "lnot": { "type": "$logic_not", "connections": { "A": [2, 3], "Y": [10] } },
            "land": { "type": "$logic_and", "connections": { "A": [2, 3], "B": [4, 5], "Y": [11] } },
            "lor":  { "type": "$logic_or",  "connections": { "A": [2, 3], "B": [4, 5], "Y": [12] } },
            "tb":   { "type": "$tribuf",    "connections": { "A": [2, 3], "EN": [6], "Y": [13, 14] } }
          }
        }
      }
    }"#;
    let ir = parse_yosys_json(json, None).expect("multi-bit logic ops & $tribuf should parse");
    // Verify yn = ~(a[0] | a[1]) depends on BOTH bit 0 and bit 1
    let yn_out = ir.outputs.iter().find(|o| o.name == "yn").unwrap();
    let a0 = ir.signal_by_name["a[0]"];
    let a1 = ir.signal_by_name["a[1]"];
    assert!(yn_out.data.used_vars_mask().contains(a0));
    assert!(yn_out.data.used_vars_mask().contains(a1));
    let ya_out = ir.outputs.iter().find(|o| o.name == "ya").unwrap();
    assert_eq!(ya_out.data.used_vars_mask().count_ones(), 4);
    let tri1 = ir.outputs.iter().find(|o| o.name == "tri[1]").unwrap();
    assert!(tri1.data.used_vars_mask().contains(a1));
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &FitterOptions::default())
        .expect("multi-bit logic ops & $tribuf should compile and verify");

    // Reject multi-bit input on 1-bit $and, invalid seq polarity chars, and invalid SDFF chars
    let bad_and = r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2,3]},"b":{"direction":"input","bits":[4]},"y":{"direction":"output","bits":[5]}},"cells":{"g":{"type":"$and","connections":{"A":[2,3],"B":[4],"Y":[5]}}}}}}"#;
    assert!(parse_yosys_json(bad_and, None).is_err());
    let bad_dff = r#"{"modules":{"m":{"ports":{"c":{"direction":"input","bits":[2]},"d":{"direction":"input","bits":[3]},"q":{"direction":"output","bits":[4]}},"cells":{"f":{"type":"$_DFF_X_","connections":{"C":[2],"D":[3],"Q":[4]}}}}}}"#;
    assert!(parse_yosys_json(bad_dff, None).is_err());
    let bad_sdff = r#"{"modules":{"m":{"ports":{"c":{"direction":"input","bits":[2]},"d":{"direction":"input","bits":[3]},"r":{"direction":"input","bits":[4]},"q":{"direction":"output","bits":[5]}},"cells":{"f":{"type":"$_SDFF_PX0_","connections":{"C":[2],"D":[3],"R":[4],"Q":[5]}}}}}}"#;
    assert!(parse_yosys_json(bad_sdff, None).is_err());

    // 2. Disabled direct-register output (`oe == 0`, `direct_reg == Some(0)`) keeps its pin & verifies cleanly
    let mut ir2 = CpldIr::new("disabled_direct_reg");
    let clk = ir2.intern_signal("clk", SignalKind::InputPad).unwrap();
    let d = ir2.intern_signal("d", SignalKind::InputPad).unwrap();
    ir2.inputs.push(("clk".to_string(), clk));
    ir2.inputs.push(("d".to_string(), d));
    let q = ir2.intern_signal("q", SignalKind::Register).unwrap();
    ir2.registers.push(IrRegister {
        signal: q,
        kind: StorageKind::Dff,
        data: Sop::var(d, true),
        clk: Sop::var(clk, true),
        ce: None,
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir2.outputs.push(IrOutput {
        name: "q_act".to_string(),
        data: Sop::var(q, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir2.outputs.push(IrOutput {
        name: "q_off".to_string(),
        data: Sop::var(q, true),
        direct_reg: Some(0),
        oe: Some(Sop::zero()),
        bidir_feedback_sig: None,
        open_drain: true,
        fast_slew: false,
    });
    ir2.pin_constraints.insert("q_off".to_string(), 6);
    let res2 = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir2, &FitterOptions::default())
        .expect("disabled direct-reg output must keep pin constraint and verify");
    assert_eq!(res2.fit.output_pads.get("q_off").map(|s| s.as_str()), Some("M3"));

    // 3. PLA orphaned .PIN and input/output collision rejections
    assert!(parse_pla_tt2(".i 1\n.o 1\n.ilb foo.PIN\n.ob bar\n1 1\n.e\n", "orph").is_err());
    assert!(parse_pla_tt2(".i 1\n.o 1\n.ilb a\n.ob a.OE\n1 1\n.e\n", "coll").is_err());

    // 4. SVF header comment CR sanitization
    let svf = generate_svf(DeviceFamily::Atf1502As, &res2.fit.fuses, "ok\rbad\x00line\nnext")
        .expect("svf generation");
    for line in svf.lines() {
        assert!(!line.contains('\r'));
        assert!(!line.contains('\x00'));
    }
    assert!(svf.contains("// ok\n// badline\n// next\n"));
}

#[test]
fn round4_inout_aliasing_pad_gclk_latch_ce_and_strict_json_validation() {
    use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;
    use atf15xx_fitter::ir::{CpldIr, Cube, IrOutput, IrRegister, SignalKind, Sop, StorageKind};

    // 1a. `output` aliased to an undriven `inout` net mirrors `io$pad` without stealing bidir_fb.
    let inout_undriven_alias = r#"{
      "modules": {
        "m": {
          "ports": {
            "io":  { "direction": "inout",  "bits": [2] },
            "obs": { "direction": "output", "bits": [2] }
          },
          "cells": {}
        }
      }
    }"#;
    let ir_u = parse_yosys_json(inout_undriven_alias, None).expect("undriven inout alias");
    let io_u = ir_u.outputs.iter().find(|o| o.name == "io").unwrap();
    let obs_u = ir_u.outputs.iter().find(|o| o.name == "obs").unwrap();
    let io_pad_sig = ir_u.signal_by_name["io$pad"];
    assert_eq!(io_u.bidir_feedback_sig, Some(io_pad_sig));
    assert_eq!(io_u.oe, Some(Sop::zero()));
    assert_eq!(obs_u.bidir_feedback_sig, None);
    assert_eq!(obs_u.oe, None);
    assert_eq!(obs_u.data, Sop::var(io_pad_sig, true));
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_u, &FitterOptions::default())
        .expect("undriven inout alias compiles");

    // 1b. `output` aliased to a $_TBUF_-driven `inout` net mirrors `io$pad` without stealing tbuf/bidir_fb.
    let inout_tbuf_alias = r#"{
      "modules": {
        "m": {
          "ports": {
            "a":   { "direction": "input",  "bits": [2] },
            "en":  { "direction": "input",  "bits": [3] },
            "io":  { "direction": "inout",  "bits": [4] },
            "obs": { "direction": "output", "bits": [4] }
          },
          "cells": {
            "tb": { "type": "$_TBUF_", "connections": { "A": [2], "E": [3], "Y": [4] } }
          }
        }
      }
    }"#;
    let ir_t = parse_yosys_json(inout_tbuf_alias, None).expect("tbuf inout alias");
    let io_t = ir_t.outputs.iter().find(|o| o.name == "io").unwrap();
    let obs_t = ir_t.outputs.iter().find(|o| o.name == "obs").unwrap();
    let io_t_sig = ir_t.signal_by_name["io$pad"];
    assert_eq!(io_t.bidir_feedback_sig, Some(io_t_sig));
    assert_eq!(io_t.oe, Some(Sop::var(ir_t.signal_by_name["en"], true)));
    assert_eq!(io_t.data, Sop::var(ir_t.signal_by_name["a"], true));
    assert_eq!(obs_t.bidir_feedback_sig, None);
    assert_eq!(obs_t.oe, None);
    assert_eq!(obs_t.data, Sop::var(io_t_sig, true));
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_t, &FitterOptions::default())
        .expect("tbuf inout alias compiles");

    // 1c. `inout` shorted to primary `input` drives the input value permanently.
    let inout_in_short = r#"{
      "modules": {
        "m": {
          "ports": {
            "inp": { "direction": "input", "bits": [2] },
            "io":  { "direction": "inout", "bits": [2] }
          },
          "cells": {}
        }
      }
    }"#;
    let ir_s = parse_yosys_json(inout_in_short, None).expect("inout shorted to input");
    let io_s = ir_s.outputs.iter().find(|o| o.name == "io").unwrap();
    assert_eq!(io_s.bidir_feedback_sig, None);
    assert_eq!(io_s.oe, None);
    assert_eq!(io_s.data, Sop::var(ir_s.signal_by_name["inp"], true));
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_s, &FitterOptions::default())
        .expect("inout shorted to input compiles");

    // 1d. Two `inout` ports shorted to the same net must be rejected.
    let two_inouts = r#"{
      "modules": {
        "m": {
          "ports": {
            "io1": { "direction": "inout", "bits": [2] },
            "io2": { "direction": "inout", "bits": [2] }
          },
          "cells": {}
        }
      }
    }"#;
    assert!(parse_yosys_json(two_inouts, None).is_err());

    // 2. `inout` pad driving register clk/ar and output oe must NOT be promoted to dedicated input pads.
    let mut ir_io_ctrl = CpldIr::new("io_pad_ctrl");
    let d_in = ir_io_ctrl.intern_signal("d_in", SignalKind::InputPad).unwrap();
    ir_io_ctrl.inputs.push(("d_in".to_string(), d_in));
    let io_fb = ir_io_ctrl.intern_signal("io$pad", SignalKind::InputPad).unwrap();
    ir_io_ctrl.outputs.push(IrOutput {
        name: "io".to_string(),
        data: Sop::var(d_in, true),
        direct_reg: None,
        oe: Some(Sop::var(d_in, false)),
        bidir_feedback_sig: Some(io_fb),
        open_drain: false,
        fast_slew: true,
    });
    let q_ctrl = ir_io_ctrl.intern_signal("q_ctrl", SignalKind::Register).unwrap();
    ir_io_ctrl.registers.push(IrRegister {
        signal: q_ctrl,
        kind: StorageKind::Dff,
        data: Sop::var(d_in, true),
        clk: Sop::var(io_fb, true),
        ce: None,
        ar: Some(Sop::var(io_fb, false)),
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir_io_ctrl.outputs.push(IrOutput {
        name: "q_ctrl".to_string(),
        data: Sop::var(q_ctrl, true),
        direct_reg: Some(0),
        oe: Some(Sop::var(io_fb, true)),
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    let res_io = compile_design(
        DeviceFamily::Atf1502As,
        "PLCC44",
        ir_io_ctrl,
        &FitterOptions::default(),
    )
    .expect("inout pad driving clk/ar/oe must compile cleanly without stealing global pads");
    assert!(!res_io.fit.input_pads.contains_key("io$pad"));
    let db = ChipDb::get(DeviceFamily::Atf1502As).unwrap();
    let global_pads = ["C1", "C2", "CLK3", "R", "E1"];
    for pad in res_io.fit.input_pads.values() {
        assert!(
            !global_pads.iter().any(|k| db.specials.get(*k).map(String::as_str) == Some(pad.as_str())),
            "unexpected global pad assignment: {pad}"
        );
    }

    // 3a. Transparent latch with multi-cube CE gates `clk' = clk & ce` and verifies without D=Q self-loop.
    let mut ir_latch = CpldIr::new("latch_multicube_ce");
    let en = ir_latch.intern_signal("en", SignalKind::InputPad).unwrap();
    let ce0 = ir_latch.intern_signal("ce0", SignalKind::InputPad).unwrap();
    let ce1 = ir_latch.intern_signal("ce1", SignalKind::InputPad).unwrap();
    let d = ir_latch.intern_signal("d", SignalKind::InputPad).unwrap();
    for (n, s) in [("en", en), ("ce0", ce0), ("ce1", ce1), ("d", d)] {
        ir_latch.inputs.push((n.to_string(), s));
    }
    let lq = ir_latch.intern_signal("lq", SignalKind::Register).unwrap();
    let ce_or = Sop {
        cubes: vec![
            Cube::tautology().with_lit(ce0, true),
            Cube::tautology().with_lit(ce1, true),
        ],
    };
    ir_latch.registers.push(IrRegister {
        signal: lq,
        kind: StorageKind::Latch,
        data: Sop::var(d, true),
        clk: Sop::var(en, true),
        ce: Some(ce_or),
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir_latch.outputs.push(IrOutput {
        name: "lq".to_string(),
        data: Sop::var(lq, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_latch, &FitterOptions::default())
        .expect("latch with multi-cube CE must gate clk and verify");

    // 3b. Transparent latch with constant-0 CE is rejected cleanly.
    let mut ir_latch0 = CpldIr::new("latch_zero_ce");
    let en0 = ir_latch0.intern_signal("en", SignalKind::InputPad).unwrap();
    let d0 = ir_latch0.intern_signal("d", SignalKind::InputPad).unwrap();
    ir_latch0.inputs.push(("en".to_string(), en0));
    ir_latch0.inputs.push(("d".to_string(), d0));
    let lq0 = ir_latch0.intern_signal("lq", SignalKind::Register).unwrap();
    ir_latch0.registers.push(IrRegister {
        signal: lq0,
        kind: StorageKind::Latch,
        data: Sop::var(d0, true),
        clk: Sop::var(en0, true),
        ce: Some(Sop::zero()),
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir_latch0.outputs.push(IrOutput {
        name: "lq".to_string(),
        data: Sop::var(lq0, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    assert!(compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_latch0, &FitterOptions::default()).is_err());

    // 4. Strict $_SDFF*, $_DFFE_* missing C, invalid/>64-bit $sop WIDTH, and duplicate non-tristate drivers.
    for bad_ty in ["$_SDFFE_PP0_", "$_SDFF_PP0N_", "$_SDFF_PP0_EXTRA"] {
        let j = format!(
            r#"{{"modules":{{"m":{{"ports":{{"c":{{"direction":"input","bits":[2]}},"d":{{"direction":"input","bits":[3]}},"r":{{"direction":"input","bits":[4]}},"e":{{"direction":"input","bits":[5]}},"q":{{"direction":"output","bits":[6]}}}},"cells":{{"f":{{"type":"{bad_ty}","connections":{{"C":[2],"D":[3],"R":[4],"E":[5],"Q":[6]}}}}}}}}}}"#
        );
        assert!(parse_yosys_json(&j, None).is_err(), "{bad_ty} must be rejected");
    }
    let dffe_no_c = r#"{"modules":{"m":{"ports":{"e":{"direction":"input","bits":[2]},"d":{"direction":"input","bits":[3]},"q":{"direction":"output","bits":[4]}},"cells":{"f":{"type":"$_DFFE_PP_","connections":{"E":[2],"D":[3],"Q":[4]}}}}}}"#;
    assert!(parse_yosys_json(dffe_no_c, None).is_err());

    let sop_bad_w = r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2]},"y":{"direction":"output","bits":[3]}},"cells":{"s":{"type":"$sop","parameters":{"WIDTH":"abc","DEPTH":1,"TABLE":"11"},"connections":{"A":[2],"Y":[3]}}}}}}"#;
    assert!(parse_yosys_json(sop_bad_w, None).is_err());
    let sop_wide_w = format!(
        r#"{{"modules":{{"m":{{"ports":{{"a":{{"direction":"input","bits":[2]}},"y":{{"direction":"output","bits":[3]}}}},"cells":{{"s":{{"type":"$sop","parameters":{{"WIDTH":"{}","DEPTH":1,"TABLE":"11"}},"connections":{{"A":[2],"Y":[3]}}}}}}}}}}"#,
        "1".repeat(65)
    );
    assert!(parse_yosys_json(&sop_wide_w, None).is_err());

    let dup_comb = r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2]},"b":{"direction":"input","bits":[3]},"y":{"direction":"output","bits":[4]}},"cells":{"g1":{"type":"$_AND_","connections":{"A":[2],"B":[3],"Y":[4]}},"g2":{"type":"$_OR_","connections":{"A":[2],"B":[3],"Y":[4]}}}}}}"#;
    assert!(parse_yosys_json(dup_comb, None).is_err());
    let dup_seq_comb = r#"{"modules":{"m":{"ports":{"c":{"direction":"input","bits":[2]},"d":{"direction":"input","bits":[3]},"q":{"direction":"output","bits":[4]}},"cells":{"f":{"type":"$_DFF_P_","connections":{"C":[2],"D":[3],"Q":[4]}},"g":{"type":"$_NOT_","connections":{"A":[3],"Y":[4]}}}}}}"#;
    assert!(parse_yosys_json(dup_seq_comb, None).is_err());
}

#[test]
fn round5_driver_conflicts_name_collisions_oe_opt_dos_and_latch_guards() {
    use std::collections::{BTreeMap, BTreeSet};

    use atf15xx_fitter::frontend::pla_tt2::parse_pla_tt2;
    use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;
    use atf15xx_fitter::ir::{CpldIr, Cube, IrNode, IrOutput, IrRegister, SignalKind, Sop, StorageKind};
    use atf15xx_fitter::opt::flatten_critical_paths_for_speed_with_init;
    use atf15xx_fitter::pack::pack_design;
    use atf15xx_fitter::verify::equiv::verify_fitted_bitstream;

    // H1: comb+tbuf, seq+tbuf, input driven by cell, and duplicate input ports on same net.
    let h1_cases = [
        ("comb+tbuf", r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2]},"e":{"direction":"input","bits":[3]},"y":{"direction":"output","bits":[4]}},"cells":{"g":{"type":"$_NOT_","connections":{"A":[2],"Y":[4]}},"t":{"type":"$_TBUF_","connections":{"A":[2],"E":[3],"Y":[4]}}}}}}"#),
        ("seq+tbuf", r#"{"modules":{"m":{"ports":{"c":{"direction":"input","bits":[2]},"d":{"direction":"input","bits":[3]},"e":{"direction":"input","bits":[4]},"y":{"direction":"output","bits":[5]}},"cells":{"f":{"type":"$_DFF_P_","connections":{"C":[2],"D":[3],"Q":[5]}},"t":{"type":"$_TBUF_","connections":{"A":[3],"E":[4],"Y":[5]}}}}}}"#),
        ("input+comb", r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2]},"y":{"direction":"output","bits":[3]}},"cells":{"g":{"type":"$_NOT_","connections":{"A":[2],"Y":[2]}},"h":{"type":"$_BUF_","connections":{"A":[2],"Y":[3]}}}}}}"#),
        ("input+seq", r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2]},"c":{"direction":"input","bits":[3]}},"cells":{"f":{"type":"$_DFF_P_","connections":{"C":[3],"D":[2],"Q":[2]}}}}}}"#),
        ("input+tbuf", r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2]},"e":{"direction":"input","bits":[3]},"y":{"direction":"output","bits":[2]}},"cells":{"t":{"type":"$_TBUF_","connections":{"A":[3],"E":[3],"Y":[2]}}}}}}"#),
        ("dup_input_net", r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2]},"b":{"direction":"input","bits":[2]},"y":{"direction":"output","bits":[3]}},"cells":{"g":{"type":"$_BUF_","connections":{"A":[2],"Y":[3]}}}}}}"#),
        ("bus_scalar_dup_name", r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":[2,3]},"a[0]":{"direction":"input","bits":[4]},"y":{"direction":"output","bits":[5]}},"cells":{"g":{"type":"$_AND_","connections":{"A":[2],"B":[4],"Y":[5]}}}}}}"#),
        ("const_inout", r#"{"modules":{"m":{"ports":{"io":{"direction":"inout","bits":["0"]}},"cells":{}}}}"#),
        ("dff_no_trailing_underscore", r#"{"modules":{"m":{"ports":{"c":{"direction":"input","bits":[2]},"d":{"direction":"input","bits":[3]},"q":{"direction":"output","bits":[4]}},"cells":{"f":{"type":"$_DFF_P","connections":{"C":[2],"D":[3],"Q":[4]}}}}}}"#),
        ("dff_extra_underscores", r#"{"modules":{"m":{"ports":{"c":{"direction":"input","bits":[2]},"d":{"direction":"input","bits":[3]},"q":{"direction":"output","bits":[4]}},"cells":{"f":{"type":"$_DFF_P___","connections":{"C":[2],"D":[3],"Q":[4]}}}}}}"#),
    ];
    for (label, json) in h1_cases {
        assert!(parse_yosys_json(json, None).is_err(), "{label} must be rejected");
    }

    // H2a: `inout io` alongside literal primary `input "io$pad"` keeps distinct signal IDs.
    let h2_json = r#"{
      "modules": {
        "m": {
          "ports": {
            "io":     { "direction": "inout",  "bits": [2] },
            "io$pad": { "direction": "input",  "bits": [3] },
            "en":     { "direction": "input",  "bits": [4] },
            "y":      { "direction": "output", "bits": [5] }
          },
          "cells": {
            "tb": { "type": "$_TBUF_", "connections": { "A": [3], "E": [4], "Y": [2] } },
            "g":  { "type": "$_AND_",  "connections": { "A": [2], "B": [3], "Y": [5] } }
          }
        }
      }
    }"#;
    let ir_h2 = parse_yosys_json(h2_json, None).expect("inout + literal io$pad must parse");
    let lit_sig = ir_h2.inputs.iter().find(|(n, _)| n == "io$pad").unwrap().1;
    let io_fb = ir_h2
        .outputs
        .iter()
        .find(|o| o.name == "io")
        .unwrap()
        .bidir_feedback_sig
        .unwrap();
    assert_ne!(lit_sig, io_fb, "synthetic $pad must never alias primary input 'io$pad'");
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_h2, &FitterOptions::default())
        .expect("inout + literal io$pad compiles and verifies");

    // H2b: .tt2 `.ilb` with both `io.PIN` and literal `io$pad` keeps distinct signal IDs.
    let pla_h2 = ".i 2\n.o 2\n.ilb io.PIN io$pad\n.ob io io.OE\n10 10\n01 01\n.e\n";
    let ir_pla_h2 = parse_pla_tt2(pla_h2, "pla_h2").expect("tt2 io.PIN + io$pad parses");
    let p_lit = ir_pla_h2.inputs.iter().find(|(n, _)| n == "io$pad").unwrap().1;
    let p_fb = ir_pla_h2
        .outputs
        .iter()
        .find(|o| o.name == "io")
        .unwrap()
        .bidir_feedback_sig
        .unwrap();
    assert_ne!(p_lit, p_fb);

    // M1: Output whose non-zero OE simplifies algebraically to 0 during opt still verifies.
    let mut ir_m1 = CpldIr::new("oe_simplifies_to_zero");
    let a = ir_m1.intern_signal("a", SignalKind::InputPad).unwrap();
    let b = ir_m1.intern_signal("b", SignalKind::InputPad).unwrap();
    let c = ir_m1.intern_signal("c", SignalKind::InputPad).unwrap();
    let d = ir_m1.intern_signal("d", SignalKind::InputPad).unwrap();
    let e = ir_m1.intern_signal("e", SignalKind::InputPad).unwrap();
    let f = ir_m1.intern_signal("f", SignalKind::InputPad).unwrap();
    for (n, s) in [("a", a), ("b", b), ("c", c), ("d", d), ("e", e), ("f", f)] {
        ir_m1.inputs.push((n.to_string(), s));
    }
    let n0 = ir_m1.intern_signal("n0", SignalKind::CombNode).unwrap();
    ir_m1.nodes.push(IrNode {
        signal: n0,
        expr: Sop {
            cubes: vec![
                Cube::tautology().with_lit(a, true).with_lit(b, true),
                Cube::tautology().with_lit(c, true).with_lit(d, true),
                Cube::tautology().with_lit(e, true).with_lit(f, true),
            ],
        },
    });
    ir_m1.outputs.push(IrOutput {
        name: "y".to_string(),
        data: Sop::var(a, true),
        direct_reg: None,
        oe: Some(Sop {
            cubes: vec![Cube::tautology()
                .with_lit(n0, false)
                .with_lit(a, true)
                .with_lit(b, true)],
        }),
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    compile_design(
        DeviceFamily::Atf1502As,
        "PLCC44",
        ir_m1.clone(),
        &FitterOptions::default(),
    )
    .expect("oe simplifying to 0 must verify under default options");
    let mut od_opts = FitterOptions::default();
    od_opts.open_drain_default = true;
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_m1, &od_opts)
        .expect("oe simplifying to 0 must verify under open_drain_default");

    // M2: Oversized $sop (> 4096 distinct minterms) and oversized .pla fail fast.
    let mut table = String::with_capacity(4100 * 13 * 2);
    for m in (0..4100usize).rev() {
        for bit in (0..13).rev() {
            table.push_str(if (m >> bit) & 1 == 1 { "10" } else { "01" });
        }
    }
    let big_sop = format!(
        r#"{{"modules":{{"m":{{"ports":{{"a":{{"direction":"input","bits":[2,3,4,5,6,7,8,9,10,11,12,13,14]}},"y":{{"direction":"output","bits":[15]}}}},"cells":{{"s":{{"type":"$sop","parameters":{{"WIDTH":13,"DEPTH":4100,"TABLE":"{table}"}},"connections":{{"A":[2,3,4,5,6,7,8,9,10,11,12,13,14],"Y":[15]}}}}}}}}}}"#
    );
    assert!(parse_yosys_json(&big_sop, None).is_err());

    let mut huge_pla = format!(
        ".i 1\n.o 1024\n.ilb a\n.ob {}\n",
        (0..1024).map(|k| format!("y{k}")).collect::<Vec<_>>().join(" ")
    );
    let zeros = "0".repeat(1024);
    for _ in 0..1025 {
        huge_pla.push('1');
        huge_pla.push(' ');
        huge_pla.push_str(&zeros);
        huge_pla.push('\n');
    }
    huge_pla.push_str(".e\n");
    assert!(parse_pla_tt2(&huge_pla, "huge_pla").is_err());

    // L3: Combinational cycle in .pla/.tt2 rejected.
    assert!(parse_pla_tt2(".i 1\n.o 1\n.ilb a.FB\n.ob a\n1 1\n.e\n", "cyc").is_err());

    // I1a: speed flattening rolls back cleanly when collapsing a node zeroes a Latch's CE.
    let mut ir_flat = CpldIr::new("latch_ce_zero_rollback");
    let la = ir_flat.intern_signal("a", SignalKind::InputPad).unwrap();
    let lb = ir_flat.intern_signal("b", SignalKind::InputPad).unwrap();
    let len = ir_flat.intern_signal("en", SignalKind::InputPad).unwrap();
    let ld = ir_flat.intern_signal("d", SignalKind::InputPad).unwrap();
    for (n, s) in [("a", la), ("b", lb), ("en", len), ("d", ld)] {
        ir_flat.inputs.push((n.to_string(), s));
    }
    let ln = ir_flat.intern_signal("n", SignalKind::CombNode).unwrap();
    ir_flat.nodes.push(IrNode {
        signal: ln,
        expr: Sop {
            cubes: vec![Cube::tautology().with_lit(la, true).with_lit(lb, true)],
        },
    });
    let lq = ir_flat.intern_signal("lq", SignalKind::Register).unwrap();
    ir_flat.registers.push(IrRegister {
        signal: lq,
        kind: StorageKind::Latch,
        data: Sop::var(ld, true),
        clk: Sop::var(len, true),
        ce: Some(Sop {
            cubes: vec![Cube::tautology().with_lit(la, false).with_lit(ln, true)],
        }),
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir_flat.outputs.push(IrOutput {
        name: "lq".to_string(),
        data: Sop::var(lq, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    flatten_critical_paths_for_speed_with_init(&mut ir_flat, 32, &BTreeMap::new(), None)
        .expect("flatten must roll back instead of erroring or corrupting latch");
    assert_eq!(ir_flat.nodes.len(), 1, "node 'n' must remain after rollback");

    // I1b: pack_design rejects Latch with single-cube CE + non-GCLK clock.
    assert!(pack_design(&ir_flat, 32, &BTreeSet::new(), None, None, true).is_err());

    // I1c: verify_fitted_bitstream rejects a Latch bitstream behaving as a D=Q self-loop.
    let mut ir_lv = CpldIr::new("latch_verify");
    let en_v = ir_lv.intern_signal("en", SignalKind::InputPad).unwrap();
    let d_v = ir_lv.intern_signal("d", SignalKind::InputPad).unwrap();
    ir_lv.inputs.push(("en".to_string(), en_v));
    ir_lv.inputs.push(("d".to_string(), d_v));
    let q_v = ir_lv.intern_signal("q", SignalKind::Register).unwrap();
    ir_lv.registers.push(IrRegister {
        signal: q_v,
        kind: StorageKind::Latch,
        data: Sop::var(q_v, true),
        clk: Sop::var(en_v, true),
        ce: None,
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir_lv.outputs.push(IrOutput {
        name: "q".to_string(),
        data: Sop::var(q_v, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    let self_loop_res =
        compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_lv.clone(), &FitterOptions::default())
            .expect("self-loop latch baseline compiles for verifier test");
    ir_lv.registers[0].data = Sop::var(d_v, true);
    let db = ChipDb::get(DeviceFamily::Atf1502As).unwrap();
    assert!(
        verify_fitted_bitstream(
            db,
            &ir_lv,
            &self_loop_res.fit,
            &self_loop_res.fit.fuses,
            &FitterOptions::default(),
        )
        .is_err(),
        "verifier must reject latch D=Q self-loop bitstream"
    );
}

#[test]
fn round6_pla_bidir_dedup_role_conflicts_bounded_or_and_sop_cap() {
    use atf15xx_fitter::frontend::pla_tt2::parse_pla_tt2;
    use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;

    // [H1] Duplicate bidir .ilb columns (`io` and `io.PIN`) must share one `$pad` signal ID.
    let pla_dup_bidir = "\
.i 3
.o 3
.ilb en io io.PIN
.ob io io.OE y
1-- 100
1-- 010
-1- 001
--1 001
.e
";
    let ir_dup = parse_pla_tt2(pla_dup_bidir, "dup_bidir")
        .expect("duplicate bidir .ilb columns should share one $pad signal");
    let io_fb = ir_dup
        .outputs
        .iter()
        .find(|o| o.name == "io")
        .unwrap()
        .bidir_feedback_sig
        .unwrap();
    let y_out = ir_dup.outputs.iter().find(|o| o.name == "y").unwrap();
    assert_eq!(y_out.data.used_vars_mask().count_ones(), 1);
    assert!(y_out.data.used_vars_mask().contains(io_fb));
    compile_design(DeviceFamily::Atf1502As, "PLCC44", ir_dup, &FitterOptions::default())
        .expect("duplicate bidir .ilb columns must compile and verify");

    // [H2] + [I1]: $sop with WIDTH=6, DEPTH=2 (passes DEPTH/TABLE limits) whose input cones
    // expand to 14^3 + 14^3 = 5,488 > 4,096 cubes must fail closed at $sop cube limit.
    let mut ports = String::new();
    let mut cells = String::new();
    for g in 0..6usize {
        let base_a = 2 + g * 14;
        let bits_a: Vec<String> = (base_a..base_a + 7).map(|x| x.to_string()).collect();
        let bits_b: Vec<String> = (base_a + 7..base_a + 14).map(|x| x.to_string()).collect();
        let ynet = 200 + g;
        ports.push_str(&format!(
            r#""pa{g}": {{"direction":"input","bits":[{}]}}, "pb{g}": {{"direction":"input","bits":[{}]}},"#,
            bits_a.join(","),
            bits_b.join(",")
        ));
        cells.push_str(&format!(
            r#""lo{g}": {{"type":"$logic_or","connections":{{"A":[{}],"B":[{}],"Y":[{ynet}]}}}},"#,
            bits_a.join(","),
            bits_b.join(",")
        ));
    }
    // TABLE for WIDTH=6, DEPTH=2: row 0 = bits [0,1,2] all '1' (10), row 1 = bits [3,4,5] all '1' (10).
    let table_sop = "101010000000000000101010";
    let sop_json = format!(
        r#"{{"modules":{{"m":{{"ports":{{{ports}"y":{{"direction":"output","bits":[300]}}}},"cells":{{{cells}"s":{{"type":"$sop","parameters":{{"WIDTH":6,"DEPTH":2,"TABLE":"{table_sop}"}},"connections":{{"A":[200,201,202,203,204,205],"Y":[300]}}}}}}}}}}}}"#
    );
    let sop_err = parse_yosys_json(&sop_json, None).unwrap_err();
    assert!(sop_err.contains("exceeded cube limit"), "unexpected $sop error: {sop_err}");

    // [H2] Bounded $_OR_ rejects 2,744 | 2,744 = 5,488 > 4,096 distinct cubes.
    let or_json = format!(
        r#"{{"modules":{{"m":{{"ports":{{{ports}"y":{{"direction":"output","bits":[300]}}}},"cells":{{{cells}"a01":{{"type":"$_AND_","connections":{{"A":[200],"B":[201],"Y":[210]}}}},"a012":{{"type":"$_AND_","connections":{{"A":[210],"B":[202],"Y":[211]}}}},"a34":{{"type":"$_AND_","connections":{{"A":[203],"B":[204],"Y":[212]}}}},"a345":{{"type":"$_AND_","connections":{{"A":[212],"B":[205],"Y":[213]}}}},"or_top":{{"type":"$_OR_","connections":{{"A":[211],"B":[213],"Y":[300]}}}}}}}}}}}}"#
    );
    let or_err = parse_yosys_json(&or_json, None).unwrap_err();
    assert!(or_err.contains("exceeded cube limit"), "unexpected $_OR_ error: {or_err}");

    // [H2] PLA merge_into rejects duplicate inverted !y columns merging past 4,096 cubes.
    let mut pla_merge = format!(
        ".i 24\n.o 3\n.ilb {}\n.ob !y !y !y\n",
        (0..24).map(|i| format!("x{i}")).collect::<Vec<_>>().join(" ")
    );
    for col in 0..3usize {
        let out = match col {
            0 => "100",
            1 => "010",
            _ => "001",
        };
        for pair in 0..12usize {
            let mut row = vec!['-'; 24];
            let (c0, c1) = match col {
                0 => ('1', '1'),
                1 => ('0', '0'),
                _ => ('1', '0'),
            };
            row[pair * 2] = c0;
            row[pair * 2 + 1] = c1;
            pla_merge.push_str(&row.into_iter().collect::<String>());
            pla_merge.push(' ');
            pla_merge.push_str(out);
            pla_merge.push('\n');
        }
    }
    pla_merge.push_str(".e\n");
    let merge_err = parse_pla_tt2(&pla_merge, "merge_cap").unwrap_err();
    assert!(
        merge_err.contains("exceeded cube limit"),
        "unexpected PLA merge_into error: {merge_err}"
    );

    // [M1] Conflicting .ob column roles rejected.
    let bad_plas = [
        ("reg_d_and_t", ".i 2\n.o 2\n.ilb a b\n.ob q.D q.T\n10 10\n01 01\n.e\n"),
        ("reg_and_comb", ".i 2\n.o 2\n.ilb a b\n.ob q.D q\n10 10\n01 01\n.e\n"),
        ("orphan_clk", ".i 1\n.o 1\n.ilb clk\n.ob q.C\n1 1\n.e\n"),
        ("buried_oe", "#$ NODES n\n.i 2\n.o 2\n.ilb a b\n.ob n n.OE\n10 10\n01 01\n.e\n"),
        // [L1] Orphaned .FB / .Q feedback rejected at parse time.
        ("orphan_fb", ".i 1\n.o 1\n.ilb ghost.FB\n.ob y\n1 1\n.e\n"),
        ("orphan_q", ".i 1\n.o 1\n.ilb ghost.Q\n.ob y\n1 1\n.e\n"),
    ];
    for (label, src) in bad_plas {
        assert!(parse_pla_tt2(src, label).is_err(), "{label} must be rejected");
    }

    // [L3] Constant-bit input port rejected in Yosys JSON.
    let const_in = r#"{"modules":{"m":{"ports":{"a":{"direction":"input","bits":["0"]},"y":{"direction":"output","bits":[2]}},"cells":{"g":{"type":"$_BUF_","connections":{"A":["0"],"Y":[2]}}}}}}"#;
    assert!(parse_yosys_json(const_in, None).is_err());
}

#[test]
fn datasheet_timing_grades_trpa_and_device_variant_headers() {
    use std::collections::BTreeMap;

    use atf15xx_fitter::DeviceVariant;
    use atf15xx_fitter::ir::{CpldIr, IrOutput, SignalKind, Sop};
    use atf15xx_fitter::pnr::FitResult;
    use atf15xx_fitter::timing::analyze_timing;

    let base_fit = FitResult {
        fuses: Vec::new(),
        input_pads: BTreeMap::new(),
        output_pads: BTreeMap::new(),
        register_mcs: BTreeMap::from([(0, 0)]),
        used_macrocells: 1,
        used_product_terms: 1,
        used_foldbacks: 0,
        max_cascade_hops: 0,
        max_comb_levels: 1,
        has_comb_paths: true,
        uses_global_clock: true,
        uses_array_clock: false,
        uses_pterm_ce: false,
        uses_pterm_oe: false,
        uses_pterm_async: false,
        has_array_reg_data: true,
        any_slow_slew_output: false,
        block_stats: Vec::new(),
        pin_summary: Vec::new(),
    };

    for (grade, exp_tpd, exp_tsu, exp_tco, exp_fmax) in [
        (7u8, 7.5, 6.0, 4.5, 125.0),
        (10, 10.0, 7.0, 5.0, 100.0),
        (15, 15.0, 11.0, 9.0, 76.9),
        (20, 20.0, 13.5, 12.0, 66.0),
        (25, 25.0, 20.0, 13.0, 50.0),
    ] {
        let rep = analyze_timing(DeviceFamily::Atf1504As, grade, false, &base_fit);
        assert!((rep.max_tpd_ns - exp_tpd).abs() < 1e-6, "grade -{grade} tPD");
        assert!((rep.max_tsu_ns - exp_tsu).abs() < 1e-6, "grade -{grade} tSU");
        assert!((rep.max_tco_ns - exp_tco).abs() < 1e-6, "grade -{grade} tCO");
        assert!(
            (rep.est_fmax_mhz.unwrap() - exp_fmax).abs() < 0.05,
            "grade -{grade} fCNT: got {:?}",
            rep.est_fmax_mhz
        );
    }

    // Reduced-power mode (-10, tRPA = 11.0 ns) adds tRPA to tLAD, tSEXP, tLAC, tIC, tACL/tACH.
    let mut lp_fit = base_fit.clone();
    lp_fit.used_foldbacks = 1;
    lp_fit.uses_pterm_oe = true;
    lp_fit.uses_pterm_async = true;
    let lp_rep = analyze_timing(DeviceFamily::Atf1504As, 10, true, &lp_fit);
    assert!((lp_rep.max_tpd_ns - 37.0).abs() < 1e-6); // (10+11) + (5+11)
    assert!((lp_rep.max_tzx_ns.unwrap() - 22.5).abs() < 1e-6); // 0.5 + 1 + 5 + 11 + 5
    assert!((lp_rep.max_tclr_ns.unwrap() - 20.5).abs() < 1e-6); // 0.5 + 1 + 5 + 11 + 3
    let lp_simple = analyze_timing(DeviceFamily::Atf1504As, 10, true, &base_fit);
    assert!((lp_simple.max_tpd_ns - 21.0).abs() < 1e-6); // 10 + 11

    let mut aclk_fit = base_fit.clone();
    aclk_fit.uses_global_clock = false;
    aclk_fit.uses_array_clock = true;
    let aclk_rep = analyze_timing(DeviceFamily::Atf1504As, 10, true, &aclk_fit);
    assert!((aclk_rep.max_tco_ns - 21.0).abs() < 1e-6); // tACOP(10) + tRPA(11)
    // Period floor: max(10 + 11, (4+11)+(4+11)) = 30.0 ns -> 33.3 MHz
    assert!((aclk_rep.est_fmax_mhz.unwrap() - (1000.0 / 30.0)).abs() < 1e-6);

    // DeviceVariant helpers and exact part-family labels in JEDEC header and .fit report.
    assert_eq!(DeviceVariant::parse_name("ATF1504AS"), DeviceVariant::As);
    assert_eq!(DeviceVariant::parse_name("ATF1504ASL"), DeviceVariant::Asl);
    assert_eq!(DeviceVariant::parse_name("ATF1504ASV"), DeviceVariant::Asv);
    assert_eq!(DeviceVariant::parse_name("ATF1504ASVL"), DeviceVariant::Asvl);
    assert_eq!(DeviceVariant::As.default_speed_grade(), 10);
    assert_eq!(DeviceVariant::Asl.default_speed_grade(), 25);
    assert_eq!(DeviceVariant::Asv.default_speed_grade(), 15);
    assert_eq!(DeviceVariant::Asvl.default_speed_grade(), 20);
    assert_eq!(DeviceVariant::As.catalog_speed_grades(), &[7, 10]);
    assert_eq!(DeviceVariant::Asl.catalog_speed_grades(), &[25]);
    assert_eq!(DeviceVariant::Asv.catalog_speed_grades(), &[15]);
    assert_eq!(DeviceVariant::Asvl.catalog_speed_grades(), &[20]);

    let mut ir = CpldIr::new("asl_header_check");
    let a = ir.intern_signal("a", SignalKind::InputPad).unwrap();
    ir.inputs.push(("a".to_string(), a));
    ir.outputs.push(IrOutput {
        name: "y".to_string(),
        data: Sop::var(a, true),
        direct_reg: None,
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    let mut opts = FitterOptions::default();
    opts.device_variant = DeviceVariant::Asl;
    opts.speed_grade = DeviceVariant::Asl.default_speed_grade();
    let res = compile_design(DeviceFamily::Atf1504As, "PLCC44", ir, &opts)
        .expect("ATF1504ASL header check compiles");
    assert!(res.jed_text.contains("JEDEC file for: ATF1504ASL PLCC44"));
    assert!(res.fit_report.contains("Device: ATF1504ASL  Package: PLCC44"));
    assert!((res.timing.max_tpd_ns - 25.0).abs() < 1e-6);
}

#[test]
fn round7_minor_hardening_regression() {
    use atf15xx_fitter::frontend::pla_tt2::parse_pla_tt2;
    use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;

    // 1. Unrecognized dotted suffix with base ending in '-' preserves polarity and full label.
    let pla_dash_ext = ".i 1\n.o 1\n.ilb a\n.ob foo-.bar\n1 1\n.e\n";
    let ir_dash = parse_pla_tt2(pla_dash_ext, "dash_ext").expect("foo-.bar should parse");
    assert_eq!(ir_dash.outputs.len(), 1);
    assert_eq!(ir_dash.outputs[0].name, "foo-.bar");
    let a_id = ir_dash.signal_by_name["a"];
    assert_eq!(ir_dash.outputs[0].data, atf15xx_fitter::ir::Sop::var(a_id, true));

    // 2. Implicit clk/CLK fallback only binds to InputPad, not a register named clk.
    let pla_self_clk = ".i 1\n.o 1\n.ilb d\n.ob clk.D\n1 1\n.e\n";
    let ir_clk = parse_pla_tt2(pla_self_clk, "self_clk").expect("clk.D without .C should parse");
    assert_eq!(ir_clk.registers.len(), 1);
    assert!(
        ir_clk.registers[0].clk.is_zero(),
        "register named clk must not implicitly clock itself"
    );

    // 3. Bare/empty signal names in .ob and .ilb are rejected.
    for bad_ob in ["!", "-", ".D", "!.OE"] {
        let pla = format!(".i 1\n.o 1\n.ilb a\n.ob {bad_ob}\n1 1\n.e\n");
        assert!(
            parse_pla_tt2(&pla, "bad_ob").is_err(),
            "expected error for empty .ob target '{bad_ob}'"
        );
    }
    for bad_ilb in [".Q", ".FB", ".PIN", ".IO"] {
        let pla = format!(".i 1\n.o 1\n.ilb {bad_ilb}\n.ob y\n1 1\n.e\n");
        assert!(
            parse_pla_tt2(&pla, "bad_ilb").is_err(),
            "expected error for empty .ilb label '{bad_ilb}'"
        );
    }

    // 4. Malformed JEDEC C fuse checksum fields are rejected.
    assert!(parse_jed("\x02t*\nQF8*\nF0*\nCZZZZ*\n\x030000").is_err());
    assert!(parse_jed("\x02t*\nQF8*\nF0*\nC123*\n\x030000").is_err());

    // 5. Malformed Yosys JSON $sop TABLE length or non-binary alphabet is rejected.
    for bad_tbl in ["1", "101", "1x"] {
        let sop = format!(
            r#"{{"modules":{{"m":{{"ports":{{"a":{{"direction":"input","bits":[2]}},"y":{{"direction":"output","bits":[3]}}}},"cells":{{"s":{{"type":"$sop","parameters":{{"WIDTH":1,"DEPTH":1,"TABLE":"{bad_tbl}"}},"connections":{{"A":[2],"Y":[3]}}}}}}}}}}"#
        );
        assert!(
            parse_yosys_json(&sop, None).is_err(),
            "expected error for malformed $sop TABLE '{bad_tbl}'"
        );
    }
}

#[test]
fn round8_timing_tzx_disabled_oe_and_jed_etx_regression() {
    use std::collections::BTreeMap;

    use atf15xx_fitter::ir::{CpldIr, IrOutput, IrRegister, SignalKind, Sop, StorageKind};
    use atf15xx_fitter::pnr::FitResult;
    use atf15xx_fitter::timing::analyze_timing;

    // 1. max_tzx_ns includes tIN + tUIM + tLAC (+ tRPA) + tZX1/tZX3, and array clock uses fACNT.
    let base_fit = FitResult {
        fuses: Vec::new(),
        input_pads: BTreeMap::new(),
        output_pads: BTreeMap::new(),
        register_mcs: BTreeMap::from([(0, 0)]),
        used_macrocells: 1,
        used_product_terms: 1,
        used_foldbacks: 0,
        max_cascade_hops: 0,
        max_comb_levels: 1,
        has_comb_paths: false,
        uses_global_clock: true,
        uses_array_clock: false,
        uses_pterm_ce: false,
        uses_pterm_oe: true,
        uses_pterm_async: false,
        has_array_reg_data: true,
        any_slow_slew_output: false,
        block_stats: Vec::new(),
        pin_summary: Vec::new(),
    };
    let tzx_fast = analyze_timing(DeviceFamily::Atf1504As, 10, false, &base_fit);
    assert!((tzx_fast.max_tzx_ns.unwrap() - 11.5).abs() < 1e-6); // 0.5 + 1 + 5 + 5

    let mut slow_fit = base_fit.clone();
    slow_fit.any_slow_slew_output = true;
    let tzx_slow = analyze_timing(DeviceFamily::Atf1504As, 10, false, &slow_fit);
    assert!((tzx_slow.max_tzx_ns.unwrap() - 15.5).abs() < 1e-6); // 0.5 + 1 + 5 + 9 (tZX3)

    let mut aclk_20 = base_fit.clone();
    aclk_20.uses_global_clock = false;
    aclk_20.uses_array_clock = true;
    let rep_20 = analyze_timing(DeviceFamily::Atf1504As, 20, false, &aclk_20);
    assert!(
        (rep_20.est_fmax_mhz.unwrap() - 58.8).abs() < 0.05,
        "expected -20 array clock fACNT=58.8 MHz, got {:?}",
        rep_20.est_fmax_mhz
    );

    // 2. Permanently disabled/input-only bidir output (oe == 0) must not yield has_comb_paths or tPD.
    let mut ir = CpldIr::new("disabled_oe_only");
    let clk = ir.intern_signal("clk", SignalKind::InputPad).unwrap();
    let z_pad = ir.intern_signal("z$pad", SignalKind::InputPad).unwrap();
    let q_sig = ir.intern_signal("q", SignalKind::Register).unwrap();
    ir.inputs.push(("clk".to_string(), clk));
    ir.registers.push(IrRegister {
        signal: q_sig,
        kind: StorageKind::Dff,
        data: Sop::var(z_pad, true),
        clk: Sop::var(clk, true),
        ce: None,
        ar: None,
        ap: None,
        init: Some(false),
        fast_input_pad: None,
    });
    ir.outputs.push(IrOutput {
        name: "q".to_string(),
        data: Sop::var(q_sig, true),
        direct_reg: Some(0),
        oe: None,
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    ir.outputs.push(IrOutput {
        name: "z".to_string(),
        data: Sop::zero(),
        direct_reg: None,
        oe: Some(Sop::zero()),
        bidir_feedback_sig: Some(z_pad),
        open_drain: false,
        fast_slew: true,
    });
    let res = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &FitterOptions::default())
        .expect("registered + disabled bidir output compiles");
    assert!(!res.fit.has_comb_paths);
    assert_eq!(res.timing.max_tpd_ns, 0.0);

    // 3. Malformed ETX transmission checksum trailers are rejected; 0000 sentinel is accepted.
    assert!(parse_jed("\x02t*\nQF8*\nF0*\nC0000*\n\x030000").is_ok());
    for bad in [
        "\x02t*\nQF8*\nF0*\nC0000*\n\x03ZZZZ",
        "\x02t*\nQF8*\nF0*\nC0000*\n\x03123",
        "\x02t*\nQF8*\nF0*\nC0000*\n\x0300001",
        "t*\nQF8*\nF0*\n\x031234",
    ] {
        assert!(parse_jed(bad).is_err(), "expected error for bad ETX trailer: {bad:?}");
    }
}

#[test]
fn round9_split_reg_mc_constraint_and_pin_attr_regression() {
    use atf15xx_fitter::chipdb::ChipDb;
    use atf15xx_fitter::frontend::constraints::apply_pin_constraints;
    use atf15xx_fitter::ir::{CpldIr, IrOutput, IrRegister, SignalKind, Sop, StorageKind};

    // 1. Registered output with pt5_conflict (ap + pterm oe) splits into output + buried reg;
    //    constraining `q = MC 1` must lock the output pad to MC1 and let the split reg float.
    let mut ir = CpldIr::new("split_mc_lock");
    let clk = ir.intern_signal("clk", SignalKind::InputPad).unwrap();
    let d = ir.intern_signal("d", SignalKind::InputPad).unwrap();
    let pre = ir.intern_signal("pre", SignalKind::InputPad).unwrap();
    let en = ir.intern_signal("en", SignalKind::InputPad).unwrap();
    let q_sig = ir.intern_signal("q", SignalKind::Register).unwrap();
    ir.inputs.extend([
        ("clk".to_string(), clk),
        ("d".to_string(), d),
        ("pre".to_string(), pre),
        ("en".to_string(), en),
    ]);
    ir.registers.push(IrRegister {
        signal: q_sig,
        kind: StorageKind::Dff,
        data: Sop::var(d, true),
        clk: Sop::var(clk, true),
        ce: None,
        ar: None,
        ap: Some(Sop::var(pre, true)),
        init: Some(false),
        fast_input_pad: None,
    });
    ir.outputs.push(IrOutput {
        name: "q".to_string(),
        data: Sop::var(q_sig, true),
        direct_reg: Some(0),
        oe: Some(Sop::var(en, true)),
        bidir_feedback_sig: None,
        open_drain: false,
        fast_slew: true,
    });
    apply_pin_constraints(&mut ir, "clk = 43\nq = MC 1\n").unwrap();
    let db = ChipDb::get(DeviceFamily::Atf1502As).unwrap();
    let res = compile_design(DeviceFamily::Atf1502As, "PLCC44", ir, &FitterOptions::default())
        .expect("split direct_reg output constrained via MC=1 must compile and verify");
    assert_eq!(db.pad_to_macrocell(&res.fit.output_pads["q"]), Some(0));
    assert_ne!(res.fit.register_mcs[&0], 0);

    // 2. Two distinct outputs constrained to the same macrocell must still conflict under Keep.
    let mut dup_ir = CpldIr::new("dup_mc_conflict");
    let x = dup_ir.intern_signal("x", SignalKind::InputPad).unwrap();
    dup_ir.inputs.push(("x".to_string(), x));
    for name in ["a", "b"] {
        dup_ir.outputs.push(IrOutput {
            name: name.to_string(),
            data: Sop::var(x, true),
            direct_reg: None,
            oe: None,
            bidir_feedback_sig: None,
            open_drain: false,
            fast_slew: true,
        });
    }
    apply_pin_constraints(&mut dup_ir, "a = MC 1\nb = MC 1\n").unwrap();
    assert!(compile_design(DeviceFamily::Atf1502As, "PLCC44", dup_ir, &FitterOptions::default()).is_err());

    // 3. Unrecognized trailing .pin attributes are rejected.
    let mut attr_ir = CpldIr::new("bad_attr");
    let y = attr_ir.intern_signal("y", SignalKind::InputPad).unwrap();
    attr_ir.inputs.push(("y".to_string(), y));
    for bad_line in ["y = 4 OPENDRAIN\n", "y = 4 SLW\n"] {
        assert!(
            apply_pin_constraints(&mut attr_ir, bad_line).is_err(),
            "expected error for invalid .pin attribute line: {bad_line:?}"
        );
    }
}


