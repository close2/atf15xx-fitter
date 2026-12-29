//!Canonical intermediate representation (`CpldIr`) and bit-parallel ternary cube algebra.

use std::collections::BTreeMap;

/// Bit-parallel ternary cube supporting up to 128 input variables.
///
/// For input index `v` (`0..128`):
/// - `pos_mask` bit `v` = literal `x_v` (`1`) required
/// - `neg_mask` bit `v` = literal `~x_v` (`0`) required
/// - neither set = don't-care (`-`)
/// - both set = contradictory / empty cube (`false`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Cube {
    pub pos: u128,
    pub neg: u128,
}

impl Cube {
    pub const fn tautology() -> Self {
        Self { pos: 0, neg: 0 }
    }

    pub const fn is_contradiction(&self) -> bool {
        (self.pos & self.neg) != 0
    }

    pub const fn is_tautology(&self) -> bool {
        self.pos == 0 && self.neg == 0
    }

    pub const fn literal_count(&self) -> u32 {
        self.pos.count_ones() + self.neg.count_ones()
    }

    pub const fn used_vars_mask(&self) -> u128 {
        self.pos | self.neg
    }

    pub fn with_lit(mut self, var: usize, polarity: bool) -> Self {
        debug_assert!(var < 128);
        if polarity {
            self.pos |= 1u128 << var;
        } else {
            self.neg |= 1u128 << var;
        }
        self
    }

    pub fn get_lit(&self, var: usize) -> Option<bool> {
        let bit = 1u128 << var;
        if (self.pos & bit) != 0 {
            Some(true)
        } else if (self.neg & bit) != 0 {
            Some(false)
        } else {
            None
        }
    }

    /// True if `self` covers (contains) `other` (`other => self`), i.e., `self`'s literals are a subset of `other`'s.
    pub const fn covers(&self, other: &Self) -> bool {
        (self.pos & other.pos) == self.pos && (self.neg & other.neg) == self.neg
    }

    /// Conjunction (AND) of two cubes.
    pub const fn intersect(&self, other: &Self) -> Option<Self> {
        let c = Self {
            pos: self.pos | other.pos,
            neg: self.neg | other.neg,
        };
        if c.is_contradiction() {
            None
        } else {
            Some(c)
        }
    }

    /// Hamming distance in opposing literals; returns the single differing variable if distance == 1
    /// and the rest of the cube masks match identically (`A*x + A*~x = A`).
    pub const fn merge_distance_one(&self, other: &Self) -> Option<Self> {
        let diff_pos = self.pos ^ other.pos;
        let diff_neg = self.neg ^ other.neg;
        if diff_pos == diff_neg && diff_pos.count_ones() == 1 {
            Some(Self {
                pos: self.pos & !diff_pos,
                neg: self.neg & !diff_neg,
            })
        } else {
            None
        }
    }

    /// Consensus of two cubes opposing on exactly one variable (`x*A + ~x*B => A*B`).
    pub const fn consensus(&self, other: &Self) -> Option<Self> {
        let oppose = (self.pos & other.neg) | (self.neg & other.pos);
        if oppose.count_ones() != 1 {
            return None;
        }
        let c = Self {
            pos: (self.pos | other.pos) & !oppose,
            neg: (self.neg | other.neg) & !oppose,
        };
        if c.is_contradiction() {
            None
        } else {
            Some(c)
        }
    }

    /// Evaluate cube under an assignment bitmask (`bit v` = value of variable `v`).
    pub const fn eval(&self, assignment: u128) -> bool {
        if self.is_contradiction() {
            return false;
        }
        (assignment & self.pos) == self.pos && (!assignment & self.neg) == self.neg
    }
}

/// Sum-of-products (SOP) Boolean expression over `CpldIr::signals`.
///
/// Empty `cubes` = constant `0` (`false`); containing `Cube::tautology()` = constant `1` (`true`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Sop {
    pub cubes: Vec<Cube>,
}

impl Sop {
    pub fn zero() -> Self {
        Self { cubes: Vec::new() }
    }

    pub fn one() -> Self {
        Self {
            cubes: vec![Cube::tautology()],
        }
    }

    pub fn var(v: usize, polarity: bool) -> Self {
        Self {
            cubes: vec![Cube::tautology().with_lit(v, polarity)],
        }
    }

    pub fn is_zero(&self) -> bool {
        self.cubes.is_empty()
    }

    pub fn is_one(&self) -> bool {
        self.cubes.iter().any(|c| c.is_tautology())
    }

    pub fn used_vars_mask(&self) -> u128 {
        self.cubes
            .iter()
            .fold(0u128, |acc, c| acc | c.used_vars_mask())
    }

    pub fn eval(&self, assignment: u128) -> bool {
        self.cubes.iter().any(|c| c.eval(assignment))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalKind {
    /// External input pin (or bidirectional pin's pad readback).
    InputPad,
    /// Combinational intermediate/buried node or output driver source.
    CombNode,
    /// Registered / latched state bit (`MC.FF`).
    Register,
}

#[derive(Debug, Clone)]
pub struct IrSignal {
    pub id: usize,
    pub name: String,
    pub kind: SignalKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageKind {
    Dff,
    Tff,
    Latch,
}

#[derive(Debug, Clone)]
pub struct IrRegister {
    /// Signal ID (`SignalKind::Register`) representing `Q`.
    pub signal: usize,
    pub kind: StorageKind,
    /// Data (`D`) or toggle (`T`) SOP cone.
    pub data: Sop,
    /// Clock (for FF) or gate-enable (for Latch) SOP cone.
    pub clk: Sop,
    /// Optional clock-enable SOP cone (default constant `1`).
    pub ce: Option<Sop>,
    /// Optional active-high asynchronous reset (`AR -> Q = 0`).
    pub ar: Option<Sop>,
    /// Optional active-high asynchronous preset (`AS -> Q = 1`).
    pub ap: Option<Sop>,
    /// Power-up / initial state (`false` = `0`, `true` = `1`).
    pub init: bool,
    /// True if `D` comes directly from an input pad (eligible for fast input path).
    pub fast_input_pad: Option<String>,
}

#[derive(Debug, Clone)]
pub struct IrOutput {
    pub name: String,
    /// Signal or combinational SOP driving the pin (`IO.A`), OR direct register `Q` signal.
    pub data: Sop,
    /// If this output directly exposes a register `Q` without extra logic, its `IrRegister` index.
    pub direct_reg: Option<usize>,
    /// Output enable (`None` = permanently enabled `VCC`, `Some(zero)` = disabled, `Some(sop)` = tri-state).
    pub oe: Option<Sop>,
    /// If bidirectional, the `SignalKind::InputPad` signal ID reading the physical pad.
    pub bidir_feedback_sig: Option<usize>,
    pub open_drain: bool,
    pub fast_slew: bool,
}

#[derive(Debug, Clone)]
pub struct IrNode {
    /// Signal ID (`SignalKind::CombNode`).
    pub signal: usize,
    pub expr: Sop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreassignMode {
    Keep,
    Try,
    Ignore,
}

#[derive(Debug, Clone)]
pub struct FitterOptions {
    pub preassign: PreassignMode,
    pub jtag_enabled: bool,
    pub pin_keeper: bool,
    pub low_power: bool,
    pub fast_slew_default: bool,
    pub open_drain_default: bool,
    pub security: bool,
    pub speed_grade: u8,
    pub ues_ascii: Option<[u8; 2]>,
}

impl Default for FitterOptions {
    fn default() -> Self {
        Self {
            preassign: PreassignMode::Keep,
            jtag_enabled: true,
            pin_keeper: false,
            low_power: false,
            fast_slew_default: true,
            open_drain_default: false,
            security: false,
            speed_grade: 10,
            ues_ascii: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CpldIr {
    pub design_name: String,
    /// Universe of signals referenced by `Cube` variable indices `0..signals.len()`.
    pub signals: Vec<IrSignal>,
    pub signal_by_name: BTreeMap<String, usize>,
    /// Pure external input signals `(name, sig_id)`.
    pub inputs: Vec<(String, usize)>,
    /// Intermediate combinational nodes.
    pub nodes: Vec<IrNode>,
    /// Sequential storage elements.
    pub registers: Vec<IrRegister>,
    /// External output / bidirectional pins.
    pub outputs: Vec<IrOutput>,
    /// Physical pin constraints: `port_name -> physical_pin_number`.
    pub pin_constraints: BTreeMap<String, u16>,
    /// Optional macrocell placement hints/locks: `signal_or_port_name -> 1-based MC number`.
    pub mc_constraints: BTreeMap<String, usize>,
}

impl CpldIr {
    pub fn new(design_name: impl Into<String>) -> Self {
        Self {
            design_name: design_name.into(),
            ..Default::default()
        }
    }

    pub fn intern_signal(&mut self, name: &str, kind: SignalKind) -> Result<usize, String> {
        if let Some(&id) = self.signal_by_name.get(name) {
            return Ok(id);
        }
        let id = self.signals.len();
        if id >= 128 {
            return Err(format!(
                "design exceeds 128 primary/state variables (adding '{name}'); flatten intermediate nodes first"
            ));
        }
        self.signals.push(IrSignal {
            id,
            name: name.to_string(),
            kind,
        });
        self.signal_by_name.insert(name.to_string(), id);
        Ok(id)
    }
}
