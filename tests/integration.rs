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
    for fam in [DeviceFamily::Atf1502As, DeviceFamily::Atf1504As] {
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

