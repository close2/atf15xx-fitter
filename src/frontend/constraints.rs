//! Pin and macrocell constraint file (`.pin`) parser.

use crate::ir::CpldIr;

/// Parse a `.pin` constraint file and apply pin/macrocell assignments and pad attributes to `ir`.
///
/// Supported line formats:
/// - `clk = 43` / `clk : 43` / `clk 43`
/// - `PIN 43 = clk`
/// - Optional trailing attributes on the same line: `OPEN_DRAIN`, `SLOW`, `FAST`, `MC=5`
pub fn apply_pin_constraints(ir: &mut CpldIr, content: &str) -> Result<(), String> {
    for (lineno, raw_line) in content.lines().enumerate() {
        let line = raw_line
            .split("//")
            .next()
            .unwrap_or("")
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches(';');
        if line.is_empty() {
            continue;
        }

        let cleaned = line.replace(['=', ':'], " ");
        let tokens: Vec<&str> = cleaned.split_whitespace().collect();
        if tokens.len() < 2 {
            return Err(format!("line {}: invalid pin constraint '{raw_line}'", lineno + 1));
        }

        let (sig_name, pin_token, mut attr_start) = if tokens[0].eq_ignore_ascii_case("PIN") {
            if tokens.len() < 3 {
                return Err(format!("line {}: expected 'PIN <num> <signal>'", lineno + 1));
            }
            (tokens[2], tokens[1], 3)
        } else if tokens[0].chars().all(|c| c.is_ascii_digit()) {
            (tokens[1], tokens[0], 2)
        } else {
            (tokens[0], tokens[1], 2)
        };

        let pin_num_str = pin_token
            .strip_prefix('P')
            .or_else(|| pin_token.strip_prefix('p'))
            .unwrap_or(pin_token);
        if let Ok(pin_num) = pin_num_str.parse::<u16>() {
            ir.pin_constraints.insert(sig_name.to_string(), pin_num);
        } else if pin_token.eq_ignore_ascii_case("MC") {
            let Some(&num_tok) = tokens.get(attr_start) else {
                return Err(format!("line {}: missing macrocell number after MC", lineno + 1));
            };
            let mc_num: usize = num_tok.parse().map_err(|_| {
                format!("line {}: invalid macrocell number '{num_tok}'", lineno + 1)
            })?;
            if mc_num == 0 || mc_num > 256 {
                return Err(format!(
                    "line {}: macrocell number {mc_num} out of range (1..=256)",
                    lineno + 1
                ));
            }
            ir.mc_constraints.insert(sig_name.to_string(), mc_num);
            attr_start += 1;
        } else if pin_token.len() > 2
            && pin_token
                .get(..2)
                .map(|p| p.eq_ignore_ascii_case("MC"))
                .unwrap_or(false)
        {
            let mc_str = &pin_token[2..];
            let mc_num: usize = mc_str.parse().map_err(|_| {
                format!("line {}: invalid macrocell number '{pin_token}'", lineno + 1)
            })?;
            if mc_num == 0 || mc_num > 256 {
                return Err(format!(
                    "line {}: macrocell number {mc_num} out of range (1..=256)",
                    lineno + 1
                ));
            }
            ir.mc_constraints.insert(sig_name.to_string(), mc_num);
        } else {
            return Err(format!(
                "line {}: invalid pin/MC number '{pin_token}'",
                lineno + 1
            ));
        }

        let mut aidx = attr_start;
        while aidx < tokens.len() {
            let attr = tokens[aidx];
            if attr.eq_ignore_ascii_case("OPEN_DRAIN") || attr.eq_ignore_ascii_case("OD") {
                for out in &mut ir.outputs {
                    if out.name == sig_name {
                        out.open_drain = true;
                    }
                }
            } else if attr.eq_ignore_ascii_case("SLOW") {
                ir.fast_slew_overrides.insert(sig_name.to_string(), false);
                for out in &mut ir.outputs {
                    if out.name == sig_name {
                        out.fast_slew = false;
                    }
                }
            } else if attr.eq_ignore_ascii_case("FAST") {
                ir.fast_slew_overrides.insert(sig_name.to_string(), true);
                for out in &mut ir.outputs {
                    if out.name == sig_name {
                        out.fast_slew = true;
                    }
                }
            } else if attr.eq_ignore_ascii_case("MC") {
                let Some(&num_tok) = tokens.get(aidx + 1) else {
                    return Err(format!("line {}: missing macrocell number after MC", lineno + 1));
                };
                let mc_num: usize = num_tok.parse().map_err(|_| {
                    format!("line {}: invalid macrocell number '{num_tok}'", lineno + 1)
                })?;
                if mc_num == 0 || mc_num > 256 {
                    return Err(format!(
                        "line {}: macrocell number {mc_num} out of range (1..=256)",
                        lineno + 1
                    ));
                }
                ir.mc_constraints.insert(sig_name.to_string(), mc_num);
                aidx += 1;
            } else if attr.len() > 2
                && attr
                    .get(..2)
                    .map(|p| p.eq_ignore_ascii_case("MC"))
                    .unwrap_or(false)
            {
                let mc_s = &attr[2..];
                let mc_num: usize = mc_s.parse().map_err(|_| {
                    format!("line {}: invalid macrocell attribute '{attr}'", lineno + 1)
                })?;
                if mc_num == 0 || mc_num > 256 {
                    return Err(format!(
                        "line {}: macrocell number {mc_num} out of range (1..=256)",
                        lineno + 1
                    ));
                }
                ir.mc_constraints.insert(sig_name.to_string(), mc_num);
            } else {
                return Err(format!(
                    "line {}: unrecognized pin constraint attribute '{attr}'",
                    lineno + 1
                ));
            }
            aidx += 1;
        }
    }
    Ok(())
}
