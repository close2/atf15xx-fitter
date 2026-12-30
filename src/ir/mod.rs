//! Canonical intermediate representation (`CpldIr`) and bit-parallel ternary cube algebra.

use std::collections::BTreeMap;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Not};

/// Maximum number of signals supported in a single `CpldIr` (sufficient for ATF1508AS).
pub const MAX_SIGNALS: usize = 256;

/// 256-bit variable bitmask over `CpldIr::signals` (`0..256`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct VarMask(pub [u128; 2]);

impl VarMask {
    pub const ZERO: Self = Self([0, 0]);
    pub const MAX: Self = Self([u128::MAX, u128::MAX]);

    pub const fn is_empty(self) -> bool {
        self.0[0] == 0 && self.0[1] == 0
    }

    pub const fn bit(v: usize) -> Self {
        assert!(v < MAX_SIGNALS, "signal index exceeds MAX_SIGNALS");
        if v < 128 {
            Self([1u128 << v, 0])
        } else {
            Self([0, 1u128 << (v - 128)])
        }
    }

    pub const fn contains(self, v: usize) -> bool {
        assert!(v < MAX_SIGNALS, "signal index exceeds MAX_SIGNALS");
        if v < 128 {
            ((self.0[0] >> v) & 1) != 0
        } else {
            ((self.0[1] >> (v - 128)) & 1) != 0
        }
    }

    pub fn set(&mut self, v: usize, val: bool) {
        assert!(v < MAX_SIGNALS, "signal index {v} exceeds MAX_SIGNALS ({MAX_SIGNALS})");
        let (word, shift) = if v < 128 { (0, v) } else { (1, v - 128) };
        let b = 1u128 << shift;
        if val {
            self.0[word] |= b;
        } else {
            self.0[word] &= !b;
        }
    }

    pub const fn count_ones(self) -> u32 {
        self.0[0].count_ones() + self.0[1].count_ones()
    }

    pub const fn first_var(self) -> Option<usize> {
        if self.0[0] != 0 {
            Some(self.0[0].trailing_zeros() as usize)
        } else if self.0[1] != 0 {
            Some(128 + self.0[1].trailing_zeros() as usize)
        } else {
            None
        }
    }

    pub fn pop_first(&mut self) -> Option<usize> {
        if self.0[0] != 0 {
            let v = self.0[0].trailing_zeros() as usize;
            self.0[0] &= self.0[0] - 1;
            Some(v)
        } else if self.0[1] != 0 {
            let v = self.0[1].trailing_zeros() as usize;
            self.0[1] &= self.0[1] - 1;
            Some(128 + v)
        } else {
            None
        }
    }
}

impl BitAnd for VarMask {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self([self.0[0] & rhs.0[0], self.0[1] & rhs.0[1]])
    }
}

impl BitAndAssign for VarMask {
    fn bitand_assign(&mut self, rhs: Self) {
        self.0[0] &= rhs.0[0];
        self.0[1] &= rhs.0[1];
    }
}

impl BitOr for VarMask {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self([self.0[0] | rhs.0[0], self.0[1] | rhs.0[1]])
    }
}

impl BitOrAssign for VarMask {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0[0] |= rhs.0[0];
        self.0[1] |= rhs.0[1];
    }
}

impl BitXor for VarMask {
    type Output = Self;
    fn bitxor(self, rhs: Self) -> Self {
        Self([self.0[0] ^ rhs.0[0], self.0[1] ^ rhs.0[1]])
    }
}

impl BitXorAssign for VarMask {
    fn bitxor_assign(&mut self, rhs: Self) {
        self.0[0] ^= rhs.0[0];
        self.0[1] ^= rhs.0[1];
    }
}

impl Not for VarMask {
    type Output = Self;
    fn not(self) -> Self {
        Self([!self.0[0], !self.0[1]])
    }
}

/// Bit-parallel ternary cube supporting up to 256 input variables.
///
/// For input index `v` (`0..256`):
/// - `pos` bit `v` = literal `x_v` (`1`) required
/// - `neg` bit `v` = literal `~x_v` (`0`) required
/// - neither set = don't-care (`-`)
/// - both set = contradictory / empty cube (`false`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Cube {
    pub pos: VarMask,
    pub neg: VarMask,
}

impl Cube {
    pub const fn tautology() -> Self {
        Self {
            pos: VarMask::ZERO,
            neg: VarMask::ZERO,
        }
    }

    pub const fn is_contradiction(&self) -> bool {
        (self.pos.0[0] & self.neg.0[0]) != 0 || (self.pos.0[1] & self.neg.0[1]) != 0
    }

    pub const fn is_tautology(&self) -> bool {
        self.pos.is_empty() && self.neg.is_empty()
    }

    pub const fn literal_count(&self) -> u32 {
        self.pos.count_ones() + self.neg.count_ones()
    }

    pub const fn used_vars_mask(&self) -> VarMask {
        VarMask([
            self.pos.0[0] | self.neg.0[0],
            self.pos.0[1] | self.neg.0[1],
        ])
    }

    pub fn with_lit(mut self, var: usize, polarity: bool) -> Self {
        assert!(var < MAX_SIGNALS, "signal index {var} exceeds MAX_SIGNALS ({MAX_SIGNALS})");
        if polarity {
            self.pos.set(var, true);
        } else {
            self.neg.set(var, true);
        }
        self
    }

    pub fn get_lit(&self, var: usize) -> Option<bool> {
        if self.pos.contains(var) {
            Some(true)
        } else if self.neg.contains(var) {
            Some(false)
        } else {
            None
        }
    }

    /// True if `self` covers (contains) `other` (`other => self`), i.e., `self`'s literals are a subset of `other`'s.
    pub const fn covers(&self, other: &Self) -> bool {
        (self.pos.0[0] & other.pos.0[0]) == self.pos.0[0]
            && (self.pos.0[1] & other.pos.0[1]) == self.pos.0[1]
            && (self.neg.0[0] & other.neg.0[0]) == self.neg.0[0]
            && (self.neg.0[1] & other.neg.0[1]) == self.neg.0[1]
    }

    /// Conjunction (AND) of two cubes.
    pub const fn intersect(&self, other: &Self) -> Option<Self> {
        let c = Self {
            pos: VarMask([
                self.pos.0[0] | other.pos.0[0],
                self.pos.0[1] | other.pos.0[1],
            ]),
            neg: VarMask([
                self.neg.0[0] | other.neg.0[0],
                self.neg.0[1] | other.neg.0[1],
            ]),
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
        let dp0 = self.pos.0[0] ^ other.pos.0[0];
        let dp1 = self.pos.0[1] ^ other.pos.0[1];
        let dn0 = self.neg.0[0] ^ other.neg.0[0];
        let dn1 = self.neg.0[1] ^ other.neg.0[1];
        if dp0 == dn0 && dp1 == dn1 && (dp0.count_ones() + dp1.count_ones()) == 1 {
            Some(Self {
                pos: VarMask([self.pos.0[0] & !dp0, self.pos.0[1] & !dp1]),
                neg: VarMask([self.neg.0[0] & !dn0, self.neg.0[1] & !dn1]),
            })
        } else {
            None
        }
    }

    /// Consensus of two cubes opposing on exactly one variable (`x*A + ~x*B => A*B`).
    pub const fn consensus(&self, other: &Self) -> Option<Self> {
        let op0 = (self.pos.0[0] & other.neg.0[0]) | (self.neg.0[0] & other.pos.0[0]);
        let op1 = (self.pos.0[1] & other.neg.0[1]) | (self.neg.0[1] & other.pos.0[1]);
        if (op0.count_ones() + op1.count_ones()) != 1 {
            return None;
        }
        let c = Self {
            pos: VarMask([
                (self.pos.0[0] | other.pos.0[0]) & !op0,
                (self.pos.0[1] | other.pos.0[1]) & !op1,
            ]),
            neg: VarMask([
                (self.neg.0[0] | other.neg.0[0]) & !op0,
                (self.neg.0[1] | other.neg.0[1]) & !op1,
            ]),
        };
        if c.is_contradiction() {
            None
        } else {
            Some(c)
        }
    }

    /// Evaluate cube under an assignment bitmask (`bit v` = value of variable `v`).
    pub const fn eval(&self, assignment: VarMask) -> bool {
        if self.is_contradiction() {
            return false;
        }
        (assignment.0[0] & self.pos.0[0]) == self.pos.0[0]
            && (assignment.0[1] & self.pos.0[1]) == self.pos.0[1]
            && (!assignment.0[0] & self.neg.0[0]) == self.neg.0[0]
            && (!assignment.0[1] & self.neg.0[1]) == self.neg.0[1]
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

    pub fn used_vars_mask(&self) -> VarMask {
        self.cubes
            .iter()
            .fold(VarMask::ZERO, |acc, c| acc | c.used_vars_mask())
    }

    pub fn eval(&self, assignment: VarMask) -> bool {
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
    /// Power-up / initial state (`None` = don't-care / `x`, `Some(false)` = `0`, `Some(true)` = `1`).
    pub init: Option<bool>,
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
    pub device_variant: crate::DeviceVariant,
    pub ues_ascii: Option<[u8; 2]>,
    pub optimize_speed: bool,
    /// Optional default power-up state applied to registers whose `init` is `None`.
    pub power_up_reset: Option<bool>,
    /// Power-on reset hysteresis (`false` = `"small"`, `true` = `"large"`).
    pub power_reset_hysteresis: bool,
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
            device_variant: crate::DeviceVariant::As,
            ues_ascii: None,
            optimize_speed: false,
            power_up_reset: None,
            power_reset_hysteresis: false,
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
    /// Explicit per-pin slew-rate overrides from `.pin` (`true` = `FAST`, `false` = `SLOW`).
    pub fast_slew_overrides: BTreeMap<String, bool>,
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
            if self.signals[id].kind != kind {
                return Err(format!(
                    "signal '{name}' kind conflict ({:?} vs {:?})",
                    self.signals[id].kind, kind
                ));
            }
            return Ok(id);
        }
        let id = self.signals.len();
        if id >= MAX_SIGNALS {
            return Err(format!(
                "design exceeds {MAX_SIGNALS} primary/state variables (adding '{name}'); flatten intermediate nodes first"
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

    pub fn intern_unique_signal(
        &mut self,
        base_name: &str,
        kind: SignalKind,
        suffix_hint: u64,
    ) -> Result<usize, String> {
        if !self.signal_by_name.contains_key(base_name) {
            return self.intern_signal(base_name, kind);
        }
        let cand = format!("{base_name}${suffix_hint}");
        if !self.signal_by_name.contains_key(&cand) {
            return self.intern_signal(&cand, kind);
        }
        let mut k = 0usize;
        loop {
            let next = format!("{base_name}${suffix_hint}_{k}");
            if !self.signal_by_name.contains_key(&next) {
                return self.intern_signal(&next, kind);
            }
            k += 1;
        }
    }
}
