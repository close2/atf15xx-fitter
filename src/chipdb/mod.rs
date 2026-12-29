//! Chip database for ATF15xxAS CPLDs loaded from embedded 0BSD Project Bureau tables.

use std::collections::BTreeMap;
use std::io::Read;
use std::sync::OnceLock;

use flate2::read::GzDecoder;
use serde::Deserialize;

use crate::DeviceFamily;
use crate::bitstream::jedec::parse_jed;

static DB_1502AS: OnceLock<ChipDb> = OnceLock::new();
static DB_1504AS: OnceLock<ChipDb> = OnceLock::new();
static DB_1508AS: OnceLock<ChipDb> = OnceLock::new();

const RAW_1502AS_GZ: &[u8] = include_bytes!("../../data/atf1502as.json.gz");
const RAW_1504AS_GZ: &[u8] = include_bytes!("../../data/atf1504as.json.gz");
const RAW_1508AS_GZ: &[u8] = include_bytes!("../../data/atf1508as.json.gz");

const TPL_1502AS_JED: &str = include_str!("../../data/atf1502as_template.jed");
const TPL_1504AS_JED: &str = include_str!("../../data/atf1504as_template.jed");
const TPL_1508AS_JED: &str = include_str!("../../data/atf1508as_template.jed");

/// Signal source capable of feeding UIM switches, GOE muxes, or GCLK muxes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SignalSource {
    /// Pad input signal (e.g., `"M1"`, `"C1"`, `"C2"`, `"E1"`, `"R"`).
    Pad(String),
    /// Internal feedback from macrocell `0..N` (`MC{id+1}_FB`).
    MacrocellFb(usize),
}

impl SignalSource {
    pub fn to_db_net_name(&self) -> String {
        match self {
            Self::Pad(p) => format!("{p}_PAD"),
            Self::MacrocellFb(mc_idx) => format!("MC{}_FB", mc_idx + 1),
        }
    }

    pub fn from_db_net_name(name: &str) -> Option<Self> {
        if let Some(pad) = name.strip_suffix("_PAD") {
            Some(Self::Pad(pad.to_string()))
        } else if let Some(rest) = name.strip_prefix("MC").and_then(|s| s.strip_suffix("_FB")) {
            let num: usize = rest.parse().ok()?;
            if num >= 1 {
                Some(Self::MacrocellFb(num - 1))
            } else {
                None
            }
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct FuseField {
    pub fuses: Vec<usize>,
    pub values: BTreeMap<String, u32>,
}

impl FuseField {
    pub fn raw_value(&self, fuse_buf: &[u8]) -> u32 {
        let mut v = 0u32;
        for (i, &fidx) in self.fuses.iter().enumerate() {
            if fuse_buf[fidx] != 0 {
                v |= 1u32 << i;
            }
        }
        v
    }

    pub fn decode<'a>(&'a self, fuse_buf: &[u8]) -> Option<&'a str> {
        let raw = self.raw_value(fuse_buf);
        self.values
            .iter()
            .find_map(|(k, &v)| if v == raw { Some(k.as_str()) } else { None })
    }

    pub fn encode(&self, fuse_buf: &mut [u8], value_name: &str) -> Result<(), String> {
        let &code = self.values.get(value_name).ok_or_else(|| {
            format!(
                "unknown fuse value '{value_name}' (valid: {:?})",
                self.values.keys().collect::<Vec<_>>()
            )
        })?;
        for (i, &fidx) in self.fuses.iter().enumerate() {
            fuse_buf[fidx] = ((code >> i) & 1) as u8;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct BlockInfo {
    pub index: usize,
    pub name: String,
    /// 0-based macrocell indices (`0..16`, `16..32`, ...).
    pub macrocells: Vec<usize>,
    /// 40 indices into `ChipDb::switches`.
    pub switches: Vec<usize>,
    /// Foldback column offset (0..96) within each product term for local MC `0..16`.
    pub flb_col: [usize; 16],
    /// True (`_P`) column offset (0..96) within each product term for local UIM slot `0..40`.
    pub uim_pos_col: [usize; 40],
    /// Complement (`_N`) column offset (0..96) within each product term for local UIM slot `0..40`.
    pub uim_neg_col: [usize; 40],
    /// 40-bit connectivity mask (`bit j` = local UIM slot `j` can mux this `SignalSource`).
    pub source_uim_mask: BTreeMap<SignalSource, u64>,
}

#[derive(Debug, Clone)]
pub struct MacrocellInfo {
    pub index: usize,
    pub number: usize,
    pub name: String,
    pub block_idx: usize,
    pub local_idx: usize,
    pub pad: String,
    /// Fuse ranges `[start, end)` (each 96 fuses) for `PT1..PT5` (`index 0..5`).
    pub pterm_ranges: [(usize, usize); 5],
    pub options: BTreeMap<String, FuseField>,
}

#[derive(Debug, Clone)]
pub struct UimSwitchInfo {
    pub index: usize,
    pub name: String,
    pub block_idx: usize,
    pub local_slot: usize,
    pub mux: FuseField,
}

#[derive(Debug, Clone)]
pub struct GlobalNetMux {
    pub name: String,
    pub invert: FuseField,
    pub mux: Option<FuseField>,
}

#[derive(Debug, Clone)]
pub struct DeviceConfigFields {
    pub pin_opts: BTreeMap<String, BTreeMap<String, FuseField>>,
    pub options: BTreeMap<String, FuseField>,
}

#[derive(Debug, Clone)]
pub struct ChipDb {
    pub family: DeviceFamily,
    pub fuse_count: usize,
    pub template_fuses: Vec<u8>,
    pub ranges: BTreeMap<String, (usize, usize)>,
    pub blocks: Vec<BlockInfo>,
    pub macrocells: Vec<MacrocellInfo>,
    pub switches: Vec<UimSwitchInfo>,
    pub gclr: GlobalNetMux,
    pub gclk: [GlobalNetMux; 3],
    pub goe: [GlobalNetMux; 6],
    pub config: DeviceConfigFields,
    pub user_bytes: Vec<FuseField>,
    /// `package_name -> (pad_name -> pin_number)`
    pub packages: BTreeMap<String, BTreeMap<String, u16>>,
    pub specials: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawBlock {
    macrocells: Vec<String>,
    switches: Vec<String>,
    pterm_points: BTreeMap<String, usize>,
}

#[derive(Deserialize)]
struct RawSwitch {
    block: String,
    mux: FuseField,
}

#[derive(Deserialize)]
struct RawDb {
    ranges: BTreeMap<String, [usize; 2]>,
    blocks: BTreeMap<String, RawBlock>,
    macrocells: BTreeMap<String, serde_json::Value>,
    switches: BTreeMap<String, RawSwitch>,
    globals: BTreeMap<String, BTreeMap<String, FuseField>>,
    config: serde_json::Value,
    user: Vec<FuseField>,
    pins: BTreeMap<String, BTreeMap<String, String>>,
    specials: BTreeMap<String, String>,
}

impl ChipDb {
    pub fn get(family: DeviceFamily) -> Result<&'static ChipDb, String> {
        match family {
            DeviceFamily::Atf1502As => {
                Ok(DB_1502AS.get_or_init(|| Self::load_embedded(
                    DeviceFamily::Atf1502As,
                    RAW_1502AS_GZ,
                    TPL_1502AS_JED,
                )))
            }
            DeviceFamily::Atf1504As => {
                Ok(DB_1504AS.get_or_init(|| Self::load_embedded(
                    DeviceFamily::Atf1504As,
                    RAW_1504AS_GZ,
                    TPL_1504AS_JED,
                )))
            }
            DeviceFamily::Atf1508As => {
                Ok(DB_1508AS.get_or_init(|| Self::load_embedded(
                    DeviceFamily::Atf1508As,
                    RAW_1508AS_GZ,
                    TPL_1508AS_JED,
                )))
            }
        }
    }

    pub fn init_fuse_buffer(&self) -> Vec<u8> {
        self.template_fuses.clone()
    }

    pub fn resolve_package_name<'a>(&'a self, pkg_query: &str) -> Option<&'a str> {
        let upper = pkg_query.trim().to_ascii_uppercase();
        // Direct match first
        for k in self.packages.keys() {
            if k.eq_ignore_ascii_case(&upper) {
                return Some(k.as_str());
            }
        }
        // Legacy Atmel device mnemonics like p1502c44 / p1502t44 / f1504plcc84 / c44 / t44 / j84 / q100 / a100
        let normalized = if upper.contains("PLCC44") || upper.ends_with("C44") || upper.ends_with("J44") {
            "PLCC44"
        } else if upper.contains("TQFP44") || upper.ends_with("T44") || upper.ends_with("A44") {
            "TQFP44"
        } else if upper.contains("PLCC68") || upper.ends_with("C68") || upper.ends_with("J68") {
            "PLCC68"
        } else if upper.contains("PLCC84") || upper.ends_with("C84") || upper.ends_with("J84") {
            "PLCC84"
        } else if upper.contains("TQFP100") || upper.ends_with("T100") || upper.ends_with("A100") {
            "TQFP100"
        } else if upper.contains("PQFP100") || upper.ends_with("Q100") {
            "PQFP100"
        } else if upper.contains("PQFP160") || upper.ends_with("Q160") {
            "PQFP160"
        } else {
            return None;
        };
        self.packages.get_key_value(normalized).map(|(k, _)| k.as_str())
    }

    pub fn pin_to_pad<'a>(&'a self, package: &str, pin: u16) -> Option<&'a str> {
        let pkg_map = self.packages.get(package)?;
        pkg_map
            .iter()
            .find_map(|(pad, &p)| if p == pin { Some(pad.as_str()) } else { None })
    }

    pub fn pad_to_macrocell(&self, pad: &str) -> Option<usize> {
        self.macrocells
            .iter()
            .find_map(|mc| if mc.pad == pad { Some(mc.index) } else { None })
    }

    pub fn is_jtag_pad(&self, pad: &str) -> bool {
        ["TDI", "TMS", "TCK", "TDO"]
            .iter()
            .any(|k| self.specials.get(*k).map(|s| s.as_str()) == Some(pad))
    }

    fn load_embedded(family: DeviceFamily, gz_bytes: &[u8], tpl_jed: &str) -> Self {
        let mut decoder = GzDecoder::new(gz_bytes);
        let mut json_str = String::new();
        decoder
            .read_to_string(&mut json_str)
            .expect("failed to decompress embedded chipdb");
        let raw: RawDb = serde_json::from_str(&json_str).expect("failed to parse embedded chipdb");
        let parsed_tpl = parse_jed(tpl_jed).expect("failed to parse embedded template JED");

        let ranges: BTreeMap<String, (usize, usize)> = raw
            .ranges
            .into_iter()
            .map(|(k, v)| (k, (v[0], v[1])))
            .collect();
        let fuse_count = ranges["reserved"].1;
        assert_eq!(parsed_tpl.fuses.len(), fuse_count);

        let block_names: Vec<String> = raw.blocks.keys().cloned().collect();
        let block_name_to_idx: BTreeMap<String, usize> = block_names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i))
            .collect();

        let num_mcs = raw.macrocells.len();
        let mut macrocells = Vec::with_capacity(num_mcs);
        for mc_num in 1..=num_mcs {
            let mc_name = format!("MC{mc_num}");
            let val = raw
                .macrocells
                .get(&mc_name)
                .unwrap_or_else(|| panic!("missing {mc_name}"));
            let obj = val.as_object().unwrap();
            let block_str = obj["block"].as_str().unwrap();
            let block_idx = block_name_to_idx[block_str];
            let pad = obj["pad"].as_str().unwrap().to_string();
            let pt_obj = obj["pterm_ranges"].as_object().unwrap();
            let mut pterm_ranges = [(0usize, 0usize); 5];
            for p in 0..5 {
                let key = format!("PT{}", p + 1);
                let arr = pt_obj[&key].as_array().unwrap();
                pterm_ranges[p] = (
                    arr[0].as_u64().unwrap() as usize,
                    arr[1].as_u64().unwrap() as usize,
                );
            }
            let mut options = BTreeMap::new();
            for (k, v) in obj {
                if matches!(k.as_str(), "block" | "pad" | "pterm_ranges") {
                    continue;
                }
                let ff: FuseField = serde_json::from_value(v.clone()).unwrap();
                options.insert(k.clone(), ff);
            }
            macrocells.push(MacrocellInfo {
                index: mc_num - 1,
                number: mc_num,
                name: mc_name,
                block_idx,
                local_idx: (mc_num - 1) % 16,
                pad,
                pterm_ranges,
                options,
            });
        }

        let num_sw = raw.switches.len();
        let mut switches = Vec::with_capacity(num_sw);
        let mut sw_name_to_idx = BTreeMap::new();
        for sw_num in 1..=num_sw {
            let sw_name = format!("UIM{sw_num}");
            let rsw = raw
                .switches
                .get(&sw_name)
                .unwrap_or_else(|| panic!("missing {sw_name}"));
            let block_idx = block_name_to_idx[&rsw.block];
            let idx = sw_num - 1;
            sw_name_to_idx.insert(sw_name.clone(), idx);
            switches.push(UimSwitchInfo {
                index: idx,
                name: sw_name,
                block_idx,
                local_slot: 0, // populated per block below
                mux: rsw.mux.clone(),
            });
        }

        let mut blocks = Vec::with_capacity(block_names.len());
        for (b_idx, b_name) in block_names.iter().enumerate() {
            let rb = &raw.blocks[b_name];
            let mc_indices: Vec<usize> = rb
                .macrocells
                .iter()
                .map(|m| m.strip_prefix("MC").unwrap().parse::<usize>().unwrap() - 1)
                .collect();
            assert_eq!(mc_indices.len(), 16);

            let sw_indices: Vec<usize> = rb.switches.iter().map(|s| sw_name_to_idx[s]).collect();
            assert_eq!(sw_indices.len(), 40);

            let mut flb_col = [0usize; 16];
            for (local_i, &mc_idx) in mc_indices.iter().enumerate() {
                let key = format!("MC{}_FLB", mc_idx + 1);
                flb_col[local_i] = rb.pterm_points[&key];
            }

            let mut uim_pos_col = [0usize; 40];
            let mut uim_neg_col = [0usize; 40];
            let mut source_uim_mask: BTreeMap<SignalSource, u64> = BTreeMap::new();

            for (slot, &sw_idx) in sw_indices.iter().enumerate() {
                switches[sw_idx].local_slot = slot;
                let sw_name = &switches[sw_idx].name;
                uim_pos_col[slot] = rb.pterm_points[&format!("{sw_name}_P")];
                uim_neg_col[slot] = rb.pterm_points[&format!("{sw_name}_N")];

                for net_name in switches[sw_idx].mux.values.keys() {
                    if let Some(src) = SignalSource::from_db_net_name(net_name) {
                        *source_uim_mask.entry(src).or_insert(0) |= 1u64 << slot;
                    }
                }
            }

            blocks.push(BlockInfo {
                index: b_idx,
                name: b_name.clone(),
                macrocells: mc_indices,
                switches: sw_indices,
                flb_col,
                uim_pos_col,
                uim_neg_col,
                source_uim_mask,
            });
        }

        let gclr = GlobalNetMux {
            name: "GCLR".to_string(),
            invert: raw.globals["GCLR"]["invert"].clone(),
            mux: None,
        };
        let gclk = std::array::from_fn(|i| {
            let name = format!("GCLK{}", i + 1);
            let g = &raw.globals[&name];
            GlobalNetMux {
                name,
                invert: g["invert"].clone(),
                mux: g.get("mux").cloned(),
            }
        });
        let goe = std::array::from_fn(|i| {
            let name = format!("GOE{}", i + 1);
            let g = &raw.globals[&name];
            GlobalNetMux {
                name,
                invert: g["invert"].clone(),
                mux: g.get("mux").cloned(),
            }
        });

        let cfg_obj = raw.config.as_object().unwrap();
        let mut pin_opts = BTreeMap::new();
        let mut cfg_options = BTreeMap::new();
        for (k, v) in cfg_obj {
            if k == "pins" {
                let pmap: BTreeMap<String, BTreeMap<String, FuseField>> =
                    serde_json::from_value(v.clone()).unwrap();
                pin_opts = pmap;
            } else {
                let ff: FuseField = serde_json::from_value(v.clone()).unwrap();
                cfg_options.insert(k.clone(), ff);
            }
        }

        let packages: BTreeMap<String, BTreeMap<String, u16>> = raw
            .pins
            .into_iter()
            .map(|(pkg, pmap)| {
                let parsed = pmap
                    .into_iter()
                    .map(|(pad, pstr)| (pad, pstr.parse::<u16>().unwrap()))
                    .collect();
                (pkg, parsed)
            })
            .collect();

        ChipDb {
            family,
            fuse_count,
            template_fuses: parsed_tpl.fuses,
            ranges,
            blocks,
            macrocells,
            switches,
            gclr,
            gclk,
            goe,
            config: DeviceConfigFields {
                pin_opts,
                options: cfg_options,
            },
            user_bytes: raw.user,
            packages,
            specials: raw.specials,
        }
    }
}
