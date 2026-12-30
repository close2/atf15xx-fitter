use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use atf15xx_fitter::frontend::constraints::apply_pin_constraints;
use atf15xx_fitter::frontend::pla_tt2::parse_pla_tt2;
use atf15xx_fitter::frontend::yosys_json::parse_yosys_json;
use atf15xx_fitter::ir::{FitterOptions, PreassignMode};
use atf15xx_fitter::{DeviceFamily, DeviceVariant, compile_design};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputFormat {
    Auto,
    YosysJson,
    PlaTt2,
}

fn print_usage() {
    eprintln!(
        "atf15xx-fitter {} — Open-source fitter for Microchip/Atmel ATF15xx CPLDs\n\
         \n\
         Usage:\n\
         \x20 atf15xx-fitter -i <input.json|input.tt2|input.pla> -d <ATF1502AS|ATF1504AS|ATF1508AS> -p <PACKAGE> -o <out.jed> [options]\n\
         \n\
         Modern & Legacy fit15xx-Compatible Options:\n\
         \x20 -i, --input <FILE>          Input Yosys JSON (.json) or Berkeley PLA / CUPL (.tt2, .pla)\n\
         \x20 -o, --output <FILE>         Output JEDEC file (.jed) [default: <input_stem>.jed]\n\
         \x20 --svf <FILE>                Optional JTAG SVF output (.svf)\n\
         \x20 --report <FILE>             Optional fitter report output (.fit) [default: <output_stem>.fit]\n\
         \x20 -d, --tech <DEVICE>         Target device (ATF1502AS/ASL, ATF1504AS/ASL/ASV/ASVL, ATF1508AS/ASL, ...)\n\
         \x20 -p, --device, -dev <PKG>    Target package or CUPL mnemonic (PLCC44, TQFP44, PLCC68, PLCC84, PQFP100, TQFP100, PQFP160, p1502c44, ...)\n\
         \x20 --pins <FILE.pin>           Optional pin constraint file (.pin)\n\
         \x20 --top <MODULE>              Top module name for multi-module Yosys JSON\n\
         \x20 -ifmt, --format <FMT>       Input format: auto, json, tt2, pla\n\
         \x20 -preassign <MODE>           Pin constraint handling: keep (default), try, ignore\n\
         \x20 -tpd, --speed <GRADE>       Speed grade in ns: 7, 10, 15, 20, 25 (defaults per variant: AS=10, ASL=25, ASV=15, ASVL=20)\n\
         \x20 -O, --opt <area|speed>      Optimization goal: area (default) or speed\n\
         \x20 --optimize-speed            Spend spare macrocells to flatten critical paths into parallel cascades\n\
         \x20 --low-power <on|off>        Enable macrocell reduced-power mode (adds tRPA; default: off)\n\
         \x20 --jtag <on|off>             Reserve JTAG ISP pins (default: on)\n\
         \x20 --pin-keeper <on|off>       Enable bus-keeper termination (default: off)\n\
         \x20 --power-reset <on|off>      Enable large power-on reset hysteresis (default: off)\n\
         \x20 --power-up-reset <0|1|auto> Default register power-up state when not initialized in source (default: auto)\n\
         \x20 -str, -strategy <KEY=VAL>   Legacy Atmel strategy option (JTAG=off, low_power=on, pin_keep=on, output_fast=off, ...)\n\
         \x20 -h, --help                  Show this help message\n\
         \x20 -V, --version               Show version",
        env!("CARGO_PKG_VERSION")
    );
}

fn parse_on_off(val: &str) -> Result<bool, String> {
    match val.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        other => Err(format!("expected on/off, got '{other}'")),
    }
}

fn validate_speed_grade(g: u8) -> Result<u8, String> {
    match g {
        5 | 7 | 10 | 12 | 15 | 20 | 25 => Ok(g),
        other => Err(format!(
            "unsupported speed grade '{other}' (expected 5, 7, 10, 12, 15, 20, or 25)"
        )),
    }
}

fn parse_power_up_reset(val: &str) -> Result<Option<bool>, String> {
    match val.trim().to_ascii_lowercase().as_str() {
        "0" | "gnd" | "low" => Ok(Some(false)),
        "1" | "vcc" | "high" => Ok(Some(true)),
        "auto" | "none" | "x" => Ok(None),
        other => Err(format!("expected 0, 1, or auto, got '{other}'")),
    }
}

fn parse_preassign(val: &str) -> Result<PreassignMode, String> {
    match val.trim().to_ascii_lowercase().as_str() {
        "keep" => Ok(PreassignMode::Keep),
        "try" => Ok(PreassignMode::Try),
        "ignore" => Ok(PreassignMode::Ignore),
        other => Err(format!("expected keep/try/ignore, got '{other}'")),
    }
}

fn apply_strategy_kv(
    key: &str,
    val: &str,
    opts: &mut FitterOptions,
    fmt: &mut InputFormat,
    pin_file: &mut Option<PathBuf>,
    explicit_speed_grade: &mut bool,
) -> Result<(), String> {
    match key.trim().to_ascii_lowercase().as_str() {
        "jtag" => opts.jtag_enabled = parse_on_off(val)?,
        "pin_keep" | "pin-keeper" | "pinkeep" => opts.pin_keeper = parse_on_off(val)?,
        "mc_power" | "low_power" => opts.low_power = parse_on_off(val)?,
        "open_collector" | "open_drain" => opts.open_drain_default = parse_on_off(val)?,
        "output_fast" => opts.fast_slew_default = parse_on_off(val)?,
        "security" => opts.security = parse_on_off(val)?,
        "preassign" => opts.preassign = parse_preassign(val)?,
        "tpd" => {
            let g = val
                .trim()
                .parse::<u8>()
                .map_err(|_| format!("invalid tPD speed grade '{val}'"))?;
            opts.speed_grade = validate_speed_grade(g)?;
            *explicit_speed_grade = true;
        }
        "power_reset" => opts.power_reset_hysteresis = parse_on_off(val)?,
        "power_up_reset" => opts.power_up_reset = parse_power_up_reset(val)?,
        "ues" => {
            let b = val.as_bytes();
            if !b.is_empty() {
                opts.ues_ascii = Some([b[0], b.get(1).copied().unwrap_or(b' ')]);
            }
        }
        "ifmt" => match val.trim().to_ascii_lowercase().as_str() {
            "json" => *fmt = InputFormat::YosysJson,
            "tt" | "tt2" | "pla" => *fmt = InputFormat::PlaTt2,
            "edif" => {
                return Err(
                    "EDIF input is not supported directly; emit Yosys JSON (`write_json`) or `.tt2` instead"
                        .to_string(),
                );
            }
            other => return Err(format!("unknown input format '{other}'")),
        },
        "pinfile" => *pin_file = Some(PathBuf::from(val.trim())),
        "optimize_speed" | "opt_speed" | "speed_opt" => opts.optimize_speed = parse_on_off(val)?,
        "optimize" => match val.trim().to_ascii_lowercase().as_str() {
            "speed" => opts.optimize_speed = true,
            "area" => opts.optimize_speed = false,
            _ => {}
        },
        // Benign legacy optimization hints accepted for drop-in script compatibility
        "xor_synthesis" | "foldback_logic" | "cascade_logic" | "logic_doubling"
        | "push_gate" | "latch_synthesis" | "soft_buffer" | "fast_inlatch"
        | "tdi_pullup" | "tms_pullup" | "gclk_itd" | "verilog_sim" | "vhdl_sim" | "out_edif"
        | "lib" | "debug" => {}
        _ => {}
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        return Ok(());
    }

    let mut input_path: Option<PathBuf> = None;
    let mut output_jed: Option<PathBuf> = None;
    let mut output_svf: Option<PathBuf> = None;
    let mut output_fit: Option<PathBuf> = None;
    let mut pin_file: Option<PathBuf> = None;
    let mut tech_arg: Option<String> = None;
    let mut pkg_arg: Option<String> = None;
    let mut top_module: Option<String> = None;
    let mut fmt = InputFormat::Auto;
    let mut opts = FitterOptions::default();
    let mut explicit_speed_grade = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        // Support `--opt=val`
        if let Some((flag, inline_val)) = a.split_once('=') {
            if flag.starts_with('-') {
                if flag == "-O" || flag.eq_ignore_ascii_case("--opt") {
                    opts.optimize_speed = match inline_val.trim().to_ascii_lowercase().as_str() {
                        "speed" => true,
                        "area" => false,
                        other => return Err(format!("expected area or speed for {flag}, got '{other}'")),
                    };
                    i += 1;
                    continue;
                }
                let norm = flag.to_ascii_lowercase();
                match norm.as_str() {
                    "-i" | "--input" => input_path = Some(PathBuf::from(inline_val)),
                    "-o" | "--output" => output_jed = Some(PathBuf::from(inline_val)),
                    "--svf" => output_svf = Some(PathBuf::from(inline_val)),
                    "--report" => output_fit = Some(PathBuf::from(inline_val)),
                    "--pins" => pin_file = Some(PathBuf::from(inline_val)),
                    "--top" => top_module = Some(inline_val.to_string()),
                    "-d" | "--tech" | "-tech" | "--device-family" => {
                        tech_arg = Some(inline_val.to_string());
                    }
                    "-p" | "--package" | "-device" | "--device" | "-dev" => {
                        pkg_arg = Some(inline_val.to_string());
                    }
                    "-preassign" | "--preassign" => opts.preassign = parse_preassign(inline_val)?,
                    "-tpd" | "--speed" => {
                        let g: u8 = inline_val
                            .parse()
                            .map_err(|_| format!("invalid speed grade '{inline_val}'"))?;
                        opts.speed_grade = validate_speed_grade(g)?;
                        explicit_speed_grade = true;
                    }
                    "--optimize-speed" | "--opt-speed" => {
                        opts.optimize_speed = parse_on_off(inline_val)?;
                    }
                    "--low-power" => {
                        opts.low_power = parse_on_off(inline_val)?;
                    }
                    "--jtag" => opts.jtag_enabled = parse_on_off(inline_val)?,
                    "--pin-keeper" => opts.pin_keeper = parse_on_off(inline_val)?,
                    "--power-reset" => opts.power_reset_hysteresis = parse_on_off(inline_val)?,
                    "--power-up-reset" => opts.power_up_reset = parse_power_up_reset(inline_val)?,
                    "-ifmt" | "--format" => {
                        apply_strategy_kv(
                            "ifmt",
                            inline_val,
                            &mut opts,
                            &mut fmt,
                            &mut pin_file,
                            &mut explicit_speed_grade,
                        )?;
                    }
                    _ => return Err(format!("unrecognized option '{a}'")),
                }
                i += 1;
                continue;
            }
        }

        if a == "-O" || a.eq_ignore_ascii_case("--opt") {
            i += 1;
            let v = args.get(i).ok_or_else(|| format!("missing argument for {a}"))?;
            opts.optimize_speed = match v.trim().to_ascii_lowercase().as_str() {
                "speed" => true,
                "area" => false,
                other => return Err(format!("expected area or speed for {a}, got '{other}'")),
            };
            i += 1;
            continue;
        }

        match a.to_ascii_lowercase().as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(());
            }
            "-v" | "--version" => {
                println!("atf15xx-fitter {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "fit" => {
                i += 1;
                continue;
            }
            "-cupl" => {
                i += 1;
                continue;
            }
            "-i" | "--input" => {
                i += 1;
                input_path = Some(PathBuf::from(args.get(i).ok_or("missing argument for -i")?));
            }
            "-o" | "--output" => {
                i += 1;
                output_jed = Some(PathBuf::from(args.get(i).ok_or("missing argument for -o")?));
            }
            "--svf" => {
                i += 1;
                output_svf = Some(PathBuf::from(
                    args.get(i).ok_or("missing argument for --svf")?,
                ));
            }
            "--report" => {
                i += 1;
                output_fit = Some(PathBuf::from(
                    args.get(i).ok_or("missing argument for --report")?,
                ));
            }
            "--pins" => {
                i += 1;
                pin_file = Some(PathBuf::from(
                    args.get(i).ok_or("missing argument for --pins")?,
                ));
            }
            "--top" => {
                i += 1;
                top_module = Some(args.get(i).ok_or("missing argument for --top")?.clone());
            }
            "-d" | "--tech" | "-tech" | "--device-family" => {
                i += 1;
                tech_arg = Some(args.get(i).ok_or("missing argument for -tech/-d")?.clone());
            }
            "-p" | "--package" | "-device" | "--device" | "-dev" => {
                i += 1;
                pkg_arg = Some(
                    args.get(i)
                        .ok_or("missing argument for -device/-p")?
                        .clone(),
                );
            }
            "-ifmt" | "--format" => {
                i += 1;
                let v = args.get(i).ok_or("missing argument for -ifmt/--format")?;
                apply_strategy_kv(
                    "ifmt",
                    v,
                    &mut opts,
                    &mut fmt,
                    &mut pin_file,
                    &mut explicit_speed_grade,
                )?;
            }
            "-preassign" | "--preassign" => {
                i += 1;
                let v = args.get(i).ok_or("missing argument for -preassign")?;
                opts.preassign = parse_preassign(v)?;
            }
            "-tpd" | "--speed" => {
                i += 1;
                let v = args.get(i).ok_or("missing argument for -tpd/--speed")?;
                let g: u8 = v
                    .parse()
                    .map_err(|_| format!("invalid speed grade '{v}'"))?;
                opts.speed_grade = validate_speed_grade(g)?;
                explicit_speed_grade = true;
            }
            "--optimize-speed" | "--opt-speed" => {
                opts.optimize_speed = true;
            }
            "--low-power" => {
                i += 1;
                opts.low_power =
                    parse_on_off(args.get(i).ok_or("missing argument for --low-power")?)?;
            }
            "--jtag" => {
                i += 1;
                opts.jtag_enabled = parse_on_off(args.get(i).ok_or("missing argument for --jtag")?)?;
            }
            "--pin-keeper" => {
                i += 1;
                opts.pin_keeper =
                    parse_on_off(args.get(i).ok_or("missing argument for --pin-keeper")?)?;
            }
            "--power-reset" => {
                i += 1;
                opts.power_reset_hysteresis =
                    parse_on_off(args.get(i).ok_or("missing argument for --power-reset")?)?;
            }
            "--power-up-reset" => {
                i += 1;
                opts.power_up_reset = parse_power_up_reset(
                    args.get(i).ok_or("missing argument for --power-up-reset")?,
                )?;
            }
            "-lib" => {
                // Skip legacy `-lib aprim.lib` argument
                i += 1;
            }
            "-str" | "-strategy" | "--strategy" => {
                i += 1;
                let first = args.get(i).ok_or("missing argument after -strategy")?;
                if let Some((k, v)) = first.split_once('=') {
                    let val = if v.is_empty() {
                        i += 1;
                        args.get(i).ok_or("missing value after '=' in -strategy")?.as_str()
                    } else {
                        v
                    };
                    apply_strategy_kv(
                        k,
                        val,
                        &mut opts,
                        &mut fmt,
                        &mut pin_file,
                        &mut explicit_speed_grade,
                    )?;
                } else {
                    let key = first.clone();
                    if i + 1 < args.len() && args[i + 1] == "=" {
                        i += 2;
                        let val = args.get(i).ok_or("missing value after '=' in -strategy")?;
                        apply_strategy_kv(
                            &key,
                            val,
                            &mut opts,
                            &mut fmt,
                            &mut pin_file,
                            &mut explicit_speed_grade,
                        )?;
                    } else if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                        i += 1;
                        let val = args[i].trim_start_matches('=');
                        apply_strategy_kv(
                            &key,
                            val,
                            &mut opts,
                            &mut fmt,
                            &mut pin_file,
                            &mut explicit_speed_grade,
                        )?;
                    } else {
                        apply_strategy_kv(
                            &key,
                            "on",
                            &mut opts,
                            &mut fmt,
                            &mut pin_file,
                            &mut explicit_speed_grade,
                        )?;
                    }
                }
            }
            _ if !a.starts_with('-') && input_path.is_none() => {
                input_path = Some(PathBuf::from(a));
            }
            _ => return Err(format!("unrecognized argument '{a}'")),
        }
        i += 1;
    }

    let mut in_path = input_path.ok_or("missing input file (pass `-i <file>`)")?;
    if !in_path.exists() && in_path.extension().is_none() {
        let try_tt2 = in_path.with_extension("tt2");
        let try_json = in_path.with_extension("json");
        if try_tt2.exists() {
            in_path = try_tt2;
        } else if try_json.exists() {
            in_path = try_json;
        }
    }

    // Resolve device family, variant & package (remember legacy `-dev p1502c44` encodes BOTH!)
    let family = if let Some(ref t) = tech_arg {
        DeviceFamily::parse_name(t).ok_or_else(|| {
            format!("unsupported device family '{t}' (expected ATF1502AS, ATF1504AS, or ATF1508AS)")
        })?
    } else if let Some(ref p) = pkg_arg {
        DeviceFamily::parse_name(p).unwrap_or(DeviceFamily::Atf1502As)
    } else {
        DeviceFamily::Atf1502As
    };
    opts.device_variant =
        DeviceVariant::parse_name(tech_arg.as_deref().or(pkg_arg.as_deref()).unwrap_or(""));
    if !explicit_speed_grade {
        opts.speed_grade = opts.device_variant.default_speed_grade();
    } else if !opts
        .device_variant
        .catalog_speed_grades()
        .contains(&opts.speed_grade)
    {
        let listed = opts
            .device_variant
            .catalog_speed_grades()
            .iter()
            .map(|g| format!("-{g}"))
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!(
            "warning: speed grade -{} is not a standard datasheet grade for {} (listed grades: {listed})",
            opts.speed_grade,
            family.variant_name(opts.device_variant)
        );
    }

    let package = pkg_arg.unwrap_or_else(|| match family {
        DeviceFamily::Atf1502As | DeviceFamily::Atf1504As => "PLCC44".to_string(),
        DeviceFamily::Atf1508As => "PLCC84".to_string(),
    });

    let raw_content = fs::read_to_string(&in_path)
        .map_err(|e| format!("failed to read '{}': {e}", in_path.display()))?;
    let stem = in_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("design");

    let resolved_fmt = match fmt {
        InputFormat::Auto => {
            let ext = in_path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "json" || raw_content.trim_start().starts_with('{') {
                InputFormat::YosysJson
            } else {
                InputFormat::PlaTt2
            }
        }
        other => other,
    };

    let mut ir = match resolved_fmt {
        InputFormat::YosysJson => parse_yosys_json(&raw_content, top_module.as_deref())?,
        InputFormat::PlaTt2 | InputFormat::Auto => parse_pla_tt2(&raw_content, stem)?,
    };

    // Auto-discover `<stem>.pin` if `--pins` wasn't explicitly set and file exists alongside input
    let auto_pin = in_path.with_extension("pin");
    let eff_pin_file = pin_file.or_else(|| if auto_pin.exists() { Some(auto_pin) } else { None });
    if let Some(ref pf) = eff_pin_file {
        let pin_txt = fs::read_to_string(pf)
            .map_err(|e| format!("failed to read pin file '{}': {e}", pf.display()))?;
        apply_pin_constraints(&mut ir, &pin_txt)?;
    }

    let artifacts = compile_design(family, &package, ir, &opts)?;

    let jed_out = output_jed.unwrap_or_else(|| in_path.with_extension("jed"));
    fs::write(&jed_out, &artifacts.jed_text)
        .map_err(|e| format!("failed to write '{}': {e}", jed_out.display()))?;

    let fit_out = output_fit.unwrap_or_else(|| {
        let cand = Path::new(&jed_out).with_extension("fit");
        if cand == jed_out {
            PathBuf::from(format!("{}.report", jed_out.display()))
        } else {
            cand
        }
    });
    fs::write(&fit_out, &artifacts.fit_report)
        .map_err(|e| format!("failed to write '{}': {e}", fit_out.display()))?;

    if let Some(ref svf_out) = output_svf {
        fs::write(svf_out, &artifacts.svf_text)
            .map_err(|e| format!("failed to write '{}': {e}", svf_out.display()))?;
    }

    println!("{}", artifacts.fit_report);
    println!("Wrote JEDEC fuse map to {}", jed_out.display());
    if let Some(ref svf_out) = output_svf {
        println!("Wrote JTAG SVF vectors to {}", svf_out.display());
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        process::exit(1);
    }
}
