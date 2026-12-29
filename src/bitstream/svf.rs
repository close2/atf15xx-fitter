//! JTAG SVF (.svf) programming vector generator and parser for ATF15xxAS CPLDs.

use std::collections::BTreeMap;
use std::fmt::Write;

use crate::DeviceFamily;

const INSTR_IDCODE: u16 = 0x059;
const INSTR_ISC_CONFIG: u16 = 0x280;
const INSTR_ISC_READ: u16 = 0x28c;
const INSTR_ISC_DATA: u16 = 0x290;
const INSTR_ISC_PROGRAM_ERASE: u16 = 0x29e;
const INSTR_ISC_ADDRESS: u16 = 0x2a1;
const INSTR_ISC_LATCH_ERASE: u16 = 0x2b3;
const INSTR_ISC_UNKNOWN: u16 = 0x2bf;

impl DeviceFamily {
    pub const fn jtag_idcode(self) -> u32 {
        match self {
            Self::Atf1502As => 0x0150_203f,
            Self::Atf1504As => 0x0150_403f,
            Self::Atf1508As => 0x0150_803f,
        }
    }

    pub const fn fuse_count(self) -> usize {
        match self {
            Self::Atf1502As => 16808,
            Self::Atf1504As => 34192,
            Self::Atf1508As => 74136,
        }
    }

    pub fn svf_row_width(self, svf_row: u16) -> Option<usize> {
        match (self, svf_row) {
            (_, 256) => Some(32),
            (_, 512) => Some(4),
            (_, 768) => Some(16),
            (Self::Atf1502As, 0..=107 | 128..=228) => Some(86),
            (Self::Atf1504As, 0..=107 | 128..=232) => Some(166),
            (Self::Atf1508As, 0..=107 | 128..=250) => Some(326),
            _ => None,
        }
    }

    pub fn jed_to_svf_coords(self, jed_index: usize) -> Option<(u16, u16)> {
        match self {
            Self::Atf1502As => match jed_index {
                0..7680 => Some((12 + (jed_index % 96) as u16, 79 - (jed_index / 96) as u16)),
                7680..15360 => Some((
                    128 + ((jed_index - 7680) % 96) as u16,
                    79 - ((jed_index - 7680) / 96) as u16,
                )),
                15360..16320 => Some((
                    ((jed_index - 15360) / 80) as u16,
                    79 - ((jed_index - 15360) % 80) as u16,
                )),
                16320..16720 => Some((
                    224 + ((jed_index - 16320) % 5) as u16,
                    79 - ((jed_index - 16320) / 5) as u16,
                )),
                16720..16750 => Some((
                    224 + ((jed_index - 16320) % 5) as u16,
                    85 + 80 - ((jed_index - 16320) / 5) as u16,
                )),
                16750..16782 => Some((256, 31 - (jed_index - 16750) as u16)),
                16782..16786 => Some((512, 3 - (jed_index - 16782) as u16)),
                16786..16802 => Some((768, 15 - (jed_index - 16786) as u16)),
                _ => None,
            },
            Self::Atf1504As => match jed_index {
                0..15360 => Some((12 + (jed_index % 96) as u16, 165 - (jed_index / 96) as u16)),
                15360..30720 => Some((
                    128 + ((jed_index - 15360) % 96) as u16,
                    165 - ((jed_index - 15360) / 96) as u16,
                )),
                30720..32640 => Some((
                    ((jed_index - 30720) / 160) as u16,
                    165 - ((jed_index - 30720) % 160) as u16,
                )),
                32640..34134 => Some((
                    224 + ((jed_index - 32640) % 9) as u16,
                    165 - ((jed_index - 32640) / 9) as u16,
                )),
                34134..34166 => Some((256, 31 - (jed_index - 34134) as u16)),
                34166..34170 => Some((512, 3 - (jed_index - 34166) as u16)),
                34170..34186 => Some((768, 15 - (jed_index - 34170) as u16)),
                _ => None,
            },
            Self::Atf1508As => match jed_index {
                0..30720 => Some((12 + (jed_index % 96) as u16, 325 - (jed_index / 96) as u16)),
                30720..61440 => Some((
                    128 + ((jed_index - 30720) % 96) as u16,
                    325 - ((jed_index - 30720) / 96) as u16,
                )),
                61440..65280 => Some((
                    ((jed_index - 61440) / 320) as u16,
                    325 - ((jed_index - 61440) % 320) as u16,
                )),
                65280..74082 => Some((
                    224 + ((jed_index - 65280) % 27) as u16,
                    325 - ((jed_index - 65280) / 27) as u16,
                )),
                74082..74114 => Some((256, 31 - (jed_index - 74082) as u16)),
                74114..74118 => Some((512, 3 - (jed_index - 74114) as u16)),
                74118..74134 => Some((768, 15 - (jed_index - 74118) as u16)),
                _ => None,
            },
        }
    }
}

fn bits_to_hex_msb(bits: &[u8]) -> String {
    let hex_len = bits.len().div_ceil(4);
    let mut out = String::with_capacity(hex_len);
    for nib_idx in (0..hex_len).rev() {
        let base = nib_idx * 4;
        let mut nib = 0u8;
        for k in 0..4 {
            if base + k < bits.len() && bits[base + k] != 0 {
                nib |= 1u8 << k;
            }
        }
        let ch = char::from_digit(nib as u32, 16).unwrap();
        out.push(ch);
    }
    out
}

fn full_mask_hex(width: usize) -> String {
    let ones = vec![1u8; width];
    bits_to_hex_msb(&ones)
}

/// Convert a JEDEC fuse array into SVF rows.
pub fn jed_to_svf_rows(family: DeviceFamily, fuses: &[u8]) -> Result<BTreeMap<u16, Vec<u8>>, String> {
    if fuses.len() != family.fuse_count() {
        return Err(format!(
            "expected {} fuses for {:?}, got {}",
            family.fuse_count(),
            family,
            fuses.len()
        ));
    }
    let mut rows: BTreeMap<u16, Vec<u8>> = BTreeMap::new();
    for (jed_idx, &bit) in fuses.iter().enumerate() {
        let Some((row, col)) = family.jed_to_svf_coords(jed_idx) else {
            continue;
        };
        let width = family
            .svf_row_width(row)
            .ok_or_else(|| format!("unknown SVF row width for row {row}"))?;
        let entry = rows.entry(row).or_insert_with(|| vec![1u8; width]);
        entry[col as usize] = if bit != 0 { 1 } else { 0 };
    }
    Ok(rows)
}

/// Generate a complete JTAG ISC `.svf` file for OpenOCD / standard SVF players.
///
/// Orders operations safely: programs all main/arming/UES rows first, verifies them while
/// JTAG pins and readback are still active, and programs row 512 (`jtag_pin_func` /
/// `read_protection`) last.
pub fn generate_svf(family: DeviceFamily, fuses: &[u8], comment: &str) -> Result<String, String> {
    let rows = jed_to_svf_rows(family, fuses)?;
    let mut out = String::with_capacity(rows.len() * 240 + 512);

    for line in comment.split(['\n', '\r']) {
        let clean: String = line
            .chars()
            .filter(|&c| c.is_ascii() && c >= '\x20' && c != '\x7f')
            .collect();
        if !clean.is_empty() {
            let _ = writeln!(out, "// {clean}");
        }
    }
    out.push_str(
        "TRST ABSENT;\n\
         ENDIR IDLE;\n\
         ENDDR IDLE;\n\
         HDR 0;\n\
         HIR 0;\n\
         TDR 0;\n\
         TIR 0;\n\
         STATE RESET;\n",
    );

    let _ = writeln!(out, "// Check IDCODE");
    let _ = writeln!(out, "SIR 10 TDI ({INSTR_IDCODE:03x});");
    let _ = writeln!(
        out,
        "SDR 32 TDI (ffffffff)\n\tTDO ({:08x})\n\tMASK (ffffffff);",
        family.jtag_idcode()
    );

    let _ = writeln!(out, "// ISC enable");
    let _ = writeln!(out, "SIR 10 TDI ({INSTR_ISC_CONFIG:03x});");
    let _ = writeln!(out, "SDR 10 TDI (1b9);");
    let _ = writeln!(out, "STATE IDLE;");

    let _ = writeln!(out, "// ISC erase");
    let _ = writeln!(out, "SIR 10 TDI ({INSTR_ISC_LATCH_ERASE:03x});");
    let _ = writeln!(out, "SIR 10 TDI ({INSTR_ISC_PROGRAM_ERASE:03x});");
    let _ = writeln!(out, "RUNTEST IDLE 210E-3 SEC;");
    let _ = writeln!(out, "SIR 10 TDI ({INSTR_ISC_UNKNOWN:03x});");

    let emit_prog = |buf: &mut String, address: u16, data: &[u8]| {
        let hex = bits_to_hex_msb(data);
        let _ = writeln!(buf, "// ISC program word {address}");
        let _ = writeln!(buf, "SIR 10 TDI ({INSTR_ISC_ADDRESS:03x});");
        let _ = writeln!(buf, "SDR 11 TDI ({address:03x});");
        let _ = writeln!(
            buf,
            "SIR 10 TDI ({:03x});",
            INSTR_ISC_DATA | (address >> 8)
        );
        let _ = writeln!(buf, "SDR {} TDI ({hex});", data.len());
        let _ = writeln!(buf, "SIR 10 TDI ({INSTR_ISC_PROGRAM_ERASE:03x});");
        let _ = writeln!(buf, "RUNTEST IDLE 30E-3 SEC;");
        let _ = writeln!(buf, "SIR 10 TDI ({INSTR_ISC_UNKNOWN:03x});");
    };

    let emit_verify = |buf: &mut String, address: u16, data: &[u8]| {
        let hex = bits_to_hex_msb(data);
        let mask = full_mask_hex(data.len());
        let _ = writeln!(buf, "// ISC verify word {address}");
        let _ = writeln!(buf, "SIR 10 TDI ({INSTR_ISC_ADDRESS:03x});");
        let _ = writeln!(buf, "SDR 11 TDI ({address:03x});");
        let _ = writeln!(buf, "SIR 10 TDI ({INSTR_ISC_READ:03x});");
        let _ = writeln!(buf, "RUNTEST IDLE 20E-3 SEC;");
        let _ = writeln!(
            buf,
            "SIR 10 TDI ({:03x});",
            INSTR_ISC_DATA | (address >> 8)
        );
        let _ = writeln!(
            buf,
            "SDR {} TDI ({hex})\n\tTDO ({hex})\n\tMASK ({mask});",
            data.len()
        );
    };

    // Program all rows except 512 (lock/JTAG mux) first, with 256 (arming_switch) after core rows
    for (&row, data) in &rows {
        if row != 512 && row != 256 {
            emit_prog(&mut out, row, data);
        }
    }
    if let Some(arm_data) = rows.get(&256) {
        emit_prog(&mut out, 256, arm_data);
    }

    // Verify all non-512 rows before potentially disabling JTAG / readback in row 512
    for (&row, data) in &rows {
        if row != 512 {
            emit_verify(&mut out, row, data);
        }
    }

    // Program row 512 last; verify row 512 only if both JTAG and readback remain enabled (all 1s)
    if let Some(lock_data) = rows.get(&512) {
        emit_prog(&mut out, 512, lock_data);
        if lock_data.iter().all(|&b| b != 0) {
            emit_verify(&mut out, 512, lock_data);
        }
    }

    let _ = writeln!(out, "// ISC disable");
    let _ = writeln!(out, "SIR 10 TDI ({INSTR_ISC_CONFIG:03x});");
    let _ = writeln!(out, "SDR 10 TDI (000);");
    let _ = writeln!(out, "STATE IDLE;");

    Ok(out)
}
