//! JEDEC JESD3-C (.jed) fuse map parser and writer.

use std::fmt::Write;

const MAX_JED_FUSES: usize = 1_000_000;

fn sanitize_jed_text(s: &str) -> String {
    s.chars()
        .filter(|&c| c.is_ascii() && ((c >= '\x20' && c != '\x7f') || c == '\n' || c == '\r'))
        .map(|c| if c == '*' { '_' } else { c })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JedecFile {
    pub design_spec: String,
    pub notes: Vec<String>,
    pub fuses: Vec<u8>,
    pub fuse_checksum: Option<u16>,
    pub transmission_checksum: Option<u16>,
}

impl JedecFile {
    pub fn new(design_spec: impl Into<String>, fuses: Vec<u8>) -> Self {
        let csum = compute_fuse_checksum(&fuses);
        Self {
            design_spec: design_spec.into(),
            notes: Vec::new(),
            fuses,
            fuse_checksum: Some(csum),
            transmission_checksum: None,
        }
    }

    pub fn to_jed_string(&self) -> String {
        let mut body = String::with_capacity(self.fuses.len() + 1024);
        let clean_spec = sanitize_jed_text(&self.design_spec);
        body.push('\x02');
        body.push_str(&clean_spec);
        if !clean_spec.ends_with('\n') {
            body.push('\n');
        }
        body.push_str("*\n");
        let _ = writeln!(body, "QF{}* F0*", self.fuses.len());
        for note in &self.notes {
            let clean_note = sanitize_jed_text(note);
            let _ = writeln!(body, "N {}*", clean_note);
        }
        for (chunk_idx, chunk) in self.fuses.chunks(64).enumerate() {
            let start = chunk_idx * 64;
            let _ = write!(body, "L{:05} ", start);
            for &bit in chunk {
                body.push(if bit != 0 { '1' } else { '0' });
            }
            body.push_str("*\n");
        }
        let fuse_csum = compute_fuse_checksum(&self.fuses);
        let _ = writeln!(body, "C{:04X}*", fuse_csum);
        body.push('\x03');

        let tx_csum: u16 = body.as_bytes().iter().fold(0u16, |acc, &b| acc.wrapping_add(b as u16));
        let _ = writeln!(body, "{:04X}", tx_csum);
        body
    }
}

/// Compute JESD3-C 16-bit fuse checksum (little-endian bit packing per byte).
pub fn compute_fuse_checksum(fuses: &[u8]) -> u16 {
    let mut sum: u16 = 0;
    for chunk in fuses.chunks(8) {
        let mut byte_val: u16 = 0;
        for (k, &bit) in chunk.iter().enumerate() {
            if bit != 0 {
                byte_val |= 1u16 << k;
            }
        }
        sum = sum.wrapping_add(byte_val);
    }
    sum
}

/// Parse a JESD3-C (.jed) file into a `JedecFile`.
pub fn parse_jed(input: &str) -> Result<JedecFile, String> {
    let bytes = input.as_bytes();
    let (start_idx, design_spec, mut field_pos) = if let Some(stx) = bytes.iter().position(|&b| b == 0x02) {
        let after_stx = &input[stx + 1..];
        if let Some(star) = after_stx.find('*') {
            (
                Some(stx),
                after_stx[..star].trim().to_string(),
                stx + 1 + star + 1,
            )
        } else {
            (Some(stx), String::new(), stx + 1)
        }
    } else if let Some(star) = input.find('*') {
        (None, input[..star].trim().to_string(), star + 1)
    } else {
        return Err("missing '*' field terminators in JEDEC file".to_string());
    };

    let etx_pos = bytes[field_pos..]
        .iter()
        .position(|&b| b == 0x03)
        .map(|p| field_pos + p);
    let fields_end = etx_pos.unwrap_or(input.len());

    let mut fuse_count: Option<usize> = None;
    let mut default_state: u8 = 0;
    let mut default_applied = false;
    let mut fuses: Vec<u8> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut fuse_checksum: Option<u16> = None;

    while field_pos < fields_end {
        let rest = &input[field_pos..fields_end];
        let trimmed = rest.trim_start();
        if trimmed.is_empty() {
            break;
        }
        let consumed_ws = rest.len() - trimmed.len();
        field_pos += consumed_ws;

        let field_slice = &input[field_pos..fields_end];
        let Some(star_rel) = field_slice.find('*') else {
            // Trailing checksum line like " 0000" without ETX (as in some template files)
            break;
        };
        let raw_field = field_slice[..star_rel].trim();
        field_pos += star_rel + 1;

        if raw_field.is_empty() {
            continue;
        }

        if let Some(num_str) = raw_field.strip_prefix("QF") {
            let count: usize = num_str
                .trim()
                .parse()
                .map_err(|_| format!("invalid QF field: {raw_field}"))?;
            if count > MAX_JED_FUSES {
                return Err(format!(
                    "QF fuse count {count} exceeds limit ({MAX_JED_FUSES})"
                ));
            }
            fuse_count = Some(count);
            fuses = vec![default_state; count];
        } else if let Some(f_str) = raw_field.strip_prefix('F') {
            if f_str == "0" || f_str == "1" {
                default_state = if f_str == "1" { 1 } else { 0 };
                if !default_applied && !fuses.is_empty() {
                    fuses.fill(default_state);
                    default_applied = true;
                }
            }
        } else if let Some(l_body) = raw_field.strip_prefix('L') {
            default_applied = true;
            let l_trim = l_body.trim_start();
            let split_idx = l_trim
                .find(|c: char| !c.is_ascii_digit())
                .ok_or_else(|| format!("malformed L field: {raw_field}"))?;
            let addr: usize = l_trim[..split_idx]
                .parse()
                .map_err(|_| format!("invalid L address: {raw_field}"))?;
            let bit_chars = &l_trim[split_idx..];
            let mut offset = addr;
            for ch in bit_chars.chars() {
                if ch == '0' || ch == '1' {
                    if offset >= fuses.len() {
                        return Err(format!(
                            "fuse index {offset} exceeds QF count {}",
                            fuses.len()
                        ));
                    }
                    fuses[offset] = if ch == '1' { 1 } else { 0 };
                    offset += 1;
                } else if !ch.is_ascii_whitespace() {
                    return Err(format!("invalid fuse character '{ch}' in L field"));
                }
            }
        } else if let Some(n_body) = raw_field.strip_prefix('N') {
            notes.push(n_body.trim().to_string());
        } else if let Some(c_body) = raw_field.strip_prefix('C') {
            let hex = c_body.trim();
            if hex.len() != 4 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!("invalid C checksum: {raw_field}"));
            }
            let parsed = u16::from_str_radix(hex, 16)
                .map_err(|_| format!("invalid C checksum: {raw_field}"))?;
            fuse_checksum = Some(parsed);
        }
    }

    if fuse_count.is_none() {
        return Err("missing QF fuse count in JEDEC file".to_string());
    }

    if let Some(expected_c) = fuse_checksum {
        let actual_c = compute_fuse_checksum(&fuses);
        if expected_c != actual_c {
            return Err(format!(
                "JEDEC fuse checksum mismatch: file has C{expected_c:04X}, computed C{actual_c:04X}"
            ));
        }
    }

    let mut transmission_checksum = None;
    if let Some(etx) = etx_pos {
        let trailer = input[etx + 1..].trim();
        if !trailer.is_empty() {
            let trailer_bytes = trailer.as_bytes();
            if trailer_bytes.len() != 4 || !trailer_bytes.iter().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!(
                    "invalid JEDEC ETX transmission checksum: '{trailer}'"
                ));
            }
            let tx_val = u16::from_str_radix(trailer, 16).map_err(|_| {
                format!("invalid JEDEC ETX transmission checksum: '{trailer}'")
            })?;
            transmission_checksum = Some(tx_val);
            if tx_val != 0 {
                let Some(stx) = start_idx else {
                    return Err(
                        "JEDEC non-zero ETX transmission checksum requires STX (0x02)".to_string(),
                    );
                };
                let computed_tx: u16 = bytes[stx..=etx]
                    .iter()
                    .fold(0u16, |acc, &b| acc.wrapping_add(b as u16));
                if computed_tx != tx_val {
                    return Err(format!(
                        "JEDEC transmission checksum mismatch: file has {tx_val:04X}, computed {computed_tx:04X}"
                    ));
                }
            }
        }
    }

    Ok(JedecFile {
        design_spec,
        notes,
        fuses,
        fuse_checksum,
        transmission_checksum,
    })
}
