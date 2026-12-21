//! Hierarchical pin-net structural graph built directly from
//! `svlang::ElaboratedDesign` + `svlang::ExprBinder` without flattening instance
//! boundaries or requiring `sv-netlist` lowering.

pub mod builder;
pub mod bus_group;
pub mod ctrl_cone;
mod expr_summary;
pub(crate) mod expr_walk;
pub mod feedthrough;
mod ft_alias;
mod ft_classify;
pub(crate) mod stmt_clamp;
pub(crate) mod stmt_walk;

use std::collections::HashMap;

pub use bus_group::{
    group_crossings, map_range_list_offset, split_crossing_group_by_cuts, CrossingGroup,
};
pub use ctrl_cone::{trace_ctrl_cone, CtrlCone, CtrlRoot, Polarity};
pub use feedthrough::{extract_crossings, CrossingEdge, FeedthroughKind, FeedthroughRoute};

/// Dense index identifying a [`CellNode`] in [`StructuralGraph::cells`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellId(pub u32);

/// Dense index identifying a [`PinNode`] in [`StructuralGraph::pins`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PinId(pub u32);

/// Dense index identifying a [`NetSegment`] in [`StructuralGraph::nets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NetSegId(pub u32);

/// Dense index identifying a [`CrossingEdge`] in an extracted crossing list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EdgeId(pub u32);

/// Dense index identifying a [`CrossingGroup`] in a coalesced crossing group list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId(pub u32);

/// Inclusive 0-based physical bit range `[lo ..= hi]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BitRange {
    /// Lowest physical bit index (inclusive).
    pub lo: u32,
    /// Highest physical bit index (inclusive).
    pub hi: u32,
}

impl BitRange {
    /// Returns the full physical bit range `[0 ..= width - 1]` for a `width`-bit vector.
    pub fn full(width: u32) -> Self {
        Self {
            lo: 0,
            hi: width.saturating_sub(1),
        }
    }

    /// Returns the number of bits covered by this range (`hi - lo + 1`, or `0` if inverted).
    pub fn width(self) -> u32 {
        if self.hi >= self.lo {
            self.hi - self.lo + 1
        } else {
            0
        }
    }

    /// Returns `true` if `self` and `other` share at least one physical bit.
    pub fn overlaps(self, other: Self) -> bool {
        self.lo <= other.hi && other.lo <= self.hi
    }

    /// Returns the overlapping sub-range of `self` and `other`, if non-empty.
    pub fn intersect(self, other: Self) -> Option<Self> {
        self.overlaps(other).then(|| Self {
            lo: self.lo.max(other.lo),
            hi: self.hi.min(other.hi),
        })
    }
}

/// Inline RTL isolation clamp gate recognized on a continuous assignment or comb mux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InlineClampInfo {
    /// Net carrying the isolation enable / clamp control signal.
    pub ctrl_net: NetSegId,
    /// Physical bit range on `ctrl_net` acting as the clamp control.
    pub ctrl_range: BitRange,
    /// `true` if `ctrl == 1` clamps output; `false` if `ctrl == 0` clamps output.
    pub active_high: bool,
    /// `false` if clamped to `0`; `true` if clamped to `1`.
    pub clamp_one: bool,
    /// Underlying data net passing through when the clamp is inactive.
    pub data_net: NetSegId,
    /// Physical bit range on `data_net` gated by the clamp.
    pub data_range: BitRange,
}

/// Lightweight operator classification for feedthrough and control-cone polarity analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprOpSummary {
    /// Direct wire/buffer pass-through preserving logical polarity.
    Identity,
    /// Unary logical/bitwise inversion flipping polarity.
    Invert,
    /// Constant driver classified by all-zeros vs all-ones bit pattern.
    Const {
        /// `true` when every bit of the constant is `0`.
        is_zero: bool,
        /// `true` when every bit of the constant is `1`.
        is_all_ones: bool,
    },
    /// Monotone unate gate (`and`/`or` non-inverting, `nand`/`nor` inverting).
    UnateGate {
        /// `true` for inverting unate gates (`nand`, `nor`).
        is_inverting: bool,
    },
    /// Multiplexer / conditional expression (`sel ? a : b`).
    Mux {
        /// Resolved select net and bit range when identifiable.
        sel: Option<(NetSegId, BitRange)>,
        /// Constant branch direction when one arm is constant (`Some(true)` for non-inverting select).
        sel_const_true: Option<bool>,
    },
    /// General non-unate or multi-input combinational logic.
    Comb,
    /// Sequential element boundary (flip-flop or latch).
    Seq,
}

/// Origin of a driver edge onto a [`NetSegment`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverOrigin {
    /// Driven externally as a top-level primary input port.
    PrimaryInput(PinId),
    /// Driven into a child cell from its parent across an input port pin.
    ParentPort(PinId),
    /// Driven onto a parent net by a child cell's output or inout pin.
    ChildPin(PinId),
    /// Continuous `assign` statement or net declaration initializer.
    Assign,
    /// Combinational procedural block (`always_comb` or combinational `always`).
    AlwaysComb,
    /// Edge-triggered sequential procedural block (`always_ff` or clocked `always`).
    AlwaysFf,
    /// Level-sensitive latch procedural block (`always_latch` or inferred latch).
    AlwaysLatch,
    /// Verilog gate primitive instantiation (e.g. `"buf"`, `"not"`, `"and"`).
    Gate(String),
    /// User-defined primitive (UDP) instantiation.
    Udp(String),
    /// Bidirectional `alias` statement connecting two net segments.
    NetAlias,
    /// Hardwired `supply0` / `supply1` power rail net.
    Supply,
    /// Undriven or abstract black-box cell output driver.
    Blackbox,
}

/// Directed driver edge recording one source contributing to a bit slice of a [`NetSegment`].
#[derive(Debug, Clone)]
pub struct DriverEdge {
    /// Physical bit range on the owning net written by this driver.
    pub dst_range: BitRange,
    /// Primary source net segment when the driver is a single-source or select-driven edge.
    pub src_net: Option<NetSegId>,
    /// Physical bit range read from `src_net`.
    pub src_range: Option<BitRange>,
    /// Structural construct that created this driver.
    pub origin: DriverOrigin,
    /// Summarized operator polarity/classification of the driving expression.
    pub op: ExprOpSummary,
    /// Additional net slices read by a compound driving expression.
    pub extra_deps: Vec<(NetSegId, BitRange)>,
    /// Per-dependency operator summaries aligned with `extra_deps`.
    pub dep_ops: Vec<ExprOpSummary>,
    /// Recognized inline isolation clamp pattern, if present.
    pub inline_clamp: Option<InlineClampInfo>,
    /// Source location of the driving construct.
    pub loc: svlang::Loc,
}

/// Directed fanout load edge recording a consumer reading a bit slice of a [`NetSegment`].
#[derive(Debug, Clone)]
pub struct LoadEdge {
    /// Physical bit range read from the owning net.
    pub src_range: BitRange,
    /// Destination net segment driven by this load, if internal to a cell.
    pub dst_net: Option<NetSegId>,
    /// Destination child/leaf pin driven by this load, if crossing a cell boundary.
    pub dst_pin: Option<PinId>,
    /// Physical bit range written on the destination net or pin.
    pub dst_range: BitRange,
    /// Summarized operator classification applied along this load hop.
    pub op: ExprOpSummary,
    /// Source location of the consuming expression or port connection.
    pub loc: svlang::Loc,
}

/// Single decomposed bit-slice binding connecting a child [`PinNode`] to its parent scope.
#[derive(Debug, Clone)]
pub struct PinConnBinding {
    /// Physical bit range on the child pin covered by this binding.
    pub pin_range: BitRange,
    /// Parent net directly connected to this slice, if the port expression is a direct net ref.
    pub parent_net: Option<NetSegId>,
    /// Physical bit range on `parent_net` (or matching `pin_range` for compound expressions).
    pub parent_range: BitRange,
    /// Summarized operator classification of the port connection expression.
    pub expr_op: ExprOpSummary,
    /// All parent net slices referenced by the port connection expression.
    pub expr_deps: Vec<(NetSegId, BitRange)>,
    /// Per-dependency operator summaries aligned with `expr_deps`.
    pub dep_ops: Vec<ExprOpSummary>,
    /// Recognized inline isolation clamp embedded directly in the port expression, if any.
    pub inline_clamp: Option<InlineClampInfo>,
    /// Source location of the port connection.
    pub loc: svlang::Loc,
}

/// Sequential storage element (flip-flop or latch) discovered inside a [`CellNode`].
#[derive(Debug, Clone)]
pub struct SeqElement {
    /// Net segment representing the sequential state variable.
    pub net: NetSegId,
    /// Physical bit range written sequentially.
    pub range: BitRange,
    /// Dot-separated hierarchical SystemVerilog path of the register.
    pub full_path: String,
    /// Slash-separated UPF-normalized path relative to the top cell.
    pub upf_path: String,
    /// `true` for a level-sensitive latch; `false` for an edge-triggered flip-flop.
    pub is_latch: bool,
    /// Clock net segment from the sensitivity list, when known.
    pub clock: Option<NetSegId>,
    /// Asynchronous reset net segment from the sensitivity list, when present.
    pub async_reset: Option<NetSegId>,
    /// Physical bit range of `async_reset` used in the sensitivity list.
    pub async_reset_range: Option<BitRange>,
    /// Polarity of the async reset (`Some(true)` for `posedge`, `Some(false)` for `negedge`).
    pub async_reset_active_high: Option<bool>,
    /// Source location of the sequential procedural block or leaf cell instance.
    pub loc: svlang::Loc,
}

/// Hierarchical module, interface, checker, or leaf cell instance in [`StructuralGraph`].
#[derive(Debug, Clone)]
pub struct CellNode {
    /// Dense arena ID of this cell.
    pub id: CellId,
    /// Corresponding `svlang::InstanceId`, or `None` for fast-path Liberty/gate cells.
    pub inst_id: Option<svlang::InstanceId>,
    /// Parent cell ID, or `None` for a top-level root instance.
    pub parent: Option<CellId>,
    /// Direct child cell IDs instantiated inside this cell.
    pub children: Vec<CellId>,
    /// Normalized leaf instance name (escaped backslash stripped).
    pub name: String,
    /// Raw instance name as written in the RTL/netlist source.
    pub raw_name: String,
    /// Dot-separated full SystemVerilog hierarchical path.
    pub path: String,
    /// Slash-separated UPF-normalized path (empty string for top root).
    pub upf_path: String,
    /// Instantiated module, interface, or Liberty cell definition name.
    pub module: String,
    /// `true` if this cell is a top-level root instance.
    pub is_top: bool,
    /// `true` if this cell is a SystemVerilog `interface` instance.
    pub is_interface: bool,
    /// `true` if this cell is a SystemVerilog `checker` instance.
    pub is_checker: bool,
    /// `true` if this cell is an unresolved black-box stub or Liberty leaf cell.
    pub is_blackbox: bool,
    /// `true` if this cell was attached via a SystemVerilog `bind` directive.
    pub is_bound: bool,
    /// Port pins belonging to this cell.
    pub pins: Vec<PinId>,
    /// Internal net segments declared in this cell.
    pub nets: Vec<NetSegId>,
    /// Edge-triggered flip-flops owned by this cell.
    pub flops: Vec<SeqElement>,
    /// Level-sensitive latches owned by this cell.
    pub latches: Vec<SeqElement>,
    /// Source location of the cell instantiation or top module declaration.
    pub loc: svlang::Loc,
}

/// Module port or leaf-cell pin attached to a [`CellNode`].
#[derive(Debug, Clone)]
pub struct PinNode {
    /// Dense arena ID of this pin.
    pub id: PinId,
    /// Owning cell ID.
    pub cell: CellId,
    /// Elaborated `svlang::SymbolId` for RTL ports, or `None` for stubs/Liberty pins.
    pub symbol: Option<svlang::SymbolId>,
    /// Normalized pin name.
    pub name: String,
    /// Slash-separated UPF path (`<cell_upf>/<pin_name>`).
    pub upf_path: String,
    /// Packed bit width of the pin.
    pub width: u32,
    /// Declared packed `(left, right)` bounds, if any.
    pub packed_bounds: Option<(i128, i128)>,
    /// Port direction (`Input`, `Output`, `Inout`, `Ref`), or `None` for undirected stubs.
    pub dir: Option<svlang::PortDir>,
    /// Backing internal net segment inside the owning cell, when present.
    pub internal_net: Option<NetSegId>,
    /// Decomposed external bindings connecting this pin to parent-scope nets.
    pub external_conns: Vec<PinConnBinding>,
    /// `true` if the pin was left unconnected at its instantiation site.
    pub unconnected: bool,
    /// Source location of the port declaration or stub connection.
    pub loc: svlang::Loc,
}

/// Structural classification of a [`NetSegment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetSegKind {
    /// Backing net of a module port with its declared direction.
    Port(svlang::PortDir),
    /// Combinational wire or tri-state net.
    Wire,
    /// SystemVerilog `logic` / `bit` variable.
    Var,
    /// Sequential register driven by an edge-triggered block.
    Reg,
    /// Level-sensitive latch variable.
    Latch,
    /// Hardwired `supply0` (ground) net.
    Supply0,
    /// Hardwired `supply1` (power) net.
    Supply1,
    /// Large unpacked array represented as a single memory net segment.
    Memory,
    /// Synthesized net for an unelaborated black-box stub port.
    BlackboxStub,
}

/// Net or variable segment declared within a single [`CellNode`].
#[derive(Debug, Clone)]
pub struct NetSegment {
    /// Dense arena ID of this net segment.
    pub id: NetSegId,
    /// Owning hierarchical cell ID.
    pub cell: CellId,
    /// Elaborated `svlang::SymbolId` when built from `svlang::ElaboratedDesign`.
    pub symbol: Option<svlang::SymbolId>,
    /// Cell-relative net name (may include generate/struct/array suffixes).
    pub name: String,
    /// Dot-separated full hierarchical SystemVerilog path.
    pub full_path: String,
    /// Slash-separated UPF-normalized path relative to the top cell.
    pub upf_path: String,
    /// Packed physical bit width (at least `1`).
    pub width: u32,
    /// Declared packed `(left, right)` bounds when available.
    pub packed_bounds: Option<(i128, i128)>,
    /// Structural net segment kind.
    pub kind: NetSegKind,
    /// `true` if any bit of this net is driven by a flip-flop or latch.
    pub is_seq_state: bool,
    /// All driver edges writing into bits of this net.
    pub drivers: Vec<DriverEdge>,
    /// All fanout load edges reading bits of this net.
    pub loads: Vec<LoadEdge>,
    /// Source location of the net declaration.
    pub loc: svlang::Loc,
}

/// Arena-backed hierarchical pin-net structural graph built from `ElaboratedDesign`.
#[derive(Debug, Clone)]
pub struct StructuralGraph {
    /// Source file table indexed by `svlang::Loc::file`.
    pub files: Vec<String>,
    /// Normalized names of the selected top-level modules/instances.
    pub top_names: Vec<String>,
    /// Root cell IDs corresponding to `top_names`.
    pub tops: Vec<CellId>,
    /// Arena of all hierarchical and leaf cells.
    pub cells: Vec<CellNode>,
    /// Arena of all cell port pins.
    pub pins: Vec<PinNode>,
    /// Arena of all net segments across all cells.
    pub nets: Vec<NetSegment>,
    /// Lookup index from dot-separated SV cell path to [`CellId`].
    pub cell_by_path: HashMap<String, CellId>,
    /// Lookup index from UPF-normalized cell path to [`CellId`].
    pub cell_by_upf: HashMap<String, CellId>,
    /// Lookup index from dot-separated SV net path to [`NetSegId`].
    pub net_by_path: HashMap<String, NetSegId>,
    /// Lookup index from UPF-normalized net path to [`NetSegId`].
    pub net_by_upf: HashMap<String, NetSegId>,
    /// Lookup index from `svlang::SymbolId` to its root [`NetSegId`].
    pub sym_to_net: HashMap<svlang::SymbolId, NetSegId>,
    /// Lookup index from UPF-normalized pin path to [`PinId`].
    pub pin_by_upf: HashMap<String, PinId>,
    /// Lookup index from `svlang::InstanceId` to [`CellId`].
    pub inst_to_cell: HashMap<svlang::InstanceId, CellId>,
}

impl StructuralGraph {
    /// Builds a hierarchical [`StructuralGraph`] directly from `ElaboratedDesign`.
    pub fn build(
        trees: &[svlang::Tree],
        design: &svlang::ElaboratedDesign,
        top: Option<&str>,
    ) -> Self {
        builder::build_structural_graph(trees, design, top)
    }

    /// Borrows the [`CellNode`] for `id`.
    pub fn cell(&self, id: CellId) -> &CellNode {
        &self.cells[id.0 as usize]
    }

    /// Borrows the [`PinNode`] for `id`.
    pub fn pin(&self, id: PinId) -> &PinNode {
        &self.pins[id.0 as usize]
    }

    /// Borrows the [`NetSegment`] for `id`.
    pub fn net(&self, id: NetSegId) -> &NetSegment {
        &self.nets[id.0 as usize]
    }

    /// Formats a `Loc` as `"file:line"`.
    pub fn format_loc(&self, loc: svlang::Loc) -> Option<String> {
        let file = self.files.get(loc.file as usize)?;
        if file.is_empty() || loc.line == 0 {
            None
        } else {
            Some(format!("{file}:{}", loc.line))
        }
    }

    /// Looks up a cell by UPF path (`/` or `.` separated, with optional leading `/` or top name).
    pub fn lookup_cell_by_upf(&self, raw: &str) -> Option<CellId> {
        let norm = normalize_query_path(raw);
        self.cell_by_upf
            .get(&norm)
            .or_else(|| self.cell_by_path.get(&norm))
            .copied()
            .or_else(|| {
                for t in &self.top_names {
                    let prefixed = if norm.is_empty() {
                        t.clone()
                    } else {
                        format!("{t}/{norm}")
                    };
                    if let Some(&id) = self.cell_by_upf.get(&prefixed) {
                        return Some(id);
                    }
                    if let Some(stripped) = norm.strip_prefix(&format!("{t}/")) {
                        if let Some(&id) = self.cell_by_upf.get(stripped) {
                            return Some(id);
                        }
                    }
                }
                None
            })
    }

    /// Looks up a net segment by UPF or SV path.
    pub fn lookup_net_by_upf(&self, raw: &str) -> Option<NetSegId> {
        let norm = normalize_query_path(raw);
        self.net_by_upf
            .get(&norm)
            .or_else(|| self.net_by_path.get(&norm))
            .copied()
            .or_else(|| {
                for t in &self.top_names {
                    let prefixed = format!("{t}/{norm}");
                    if let Some(&id) = self.net_by_upf.get(&prefixed) {
                        return Some(id);
                    }
                    if let Some(stripped) = norm.strip_prefix(&format!("{t}/")) {
                        if let Some(&id) = self.net_by_upf.get(stripped) {
                            return Some(id);
                        }
                    }
                }
                None
            })
    }

    /// Looks up a pin by UPF path.
    pub fn lookup_pin_by_upf(&self, raw: &str) -> Option<PinId> {
        let norm = normalize_query_path(raw);
        self.pin_by_upf.get(&norm).copied().or_else(|| {
            for t in &self.top_names {
                if let Some(stripped) = norm.strip_prefix(&format!("{t}/")) {
                    if let Some(&id) = self.pin_by_upf.get(stripped) {
                        return Some(id);
                    }
                }
            }
            None
        })
    }

    /// Extracts raw domain-crossing edges using `domain_of(cell_id)`.
    pub fn extract_crossings(
        &self,
        domain_of: &dyn Fn(CellId) -> Option<u32>,
    ) -> Vec<CrossingEdge> {
        feedthrough::extract_crossings(self, domain_of)
    }

    /// Coalesces bit/slice crossing edges into bus-level [`CrossingGroup`]s.
    pub fn group_crossings(&self, edges: &[CrossingEdge]) -> Vec<CrossingGroup> {
        bus_group::group_crossings(self, edges)
    }

    /// Traces backward control cone from `(start_net, start_range)` with 4-valued parity lattice.
    pub fn trace_ctrl_cone(
        &self,
        start_net: NetSegId,
        start_range: BitRange,
        max_depth: usize,
    ) -> CtrlCone {
        ctrl_cone::trace_ctrl_cone(self, start_net, start_range, max_depth)
    }

    /// Returns `(net_id, net_range, route_dst_subrange)` for `start_net` and any pre-combinational
    /// pure-wire alias nets reachable before any combinational/buffered hop on a feedthrough route.
    pub fn pre_comb_nets_for_route(
        &self,
        start_net: NetSegId,
        start_range: BitRange,
        reaching_nets: &[(NetSegId, BitRange)],
    ) -> Vec<(NetSegId, BitRange, BitRange)> {
        ft_alias::collect_pre_comb_nets(self, start_net, start_range, reaching_nets)
    }
}

/// Normalizes a single SystemVerilog leaf identifier (stripping leading `\` and
/// collapsing whitespace before trailing `[...]` array/bit indices).
pub fn normalize_sv_leaf(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('\\') {
        if let Some(brk) = rest.rfind('[') {
            let head = rest[..brk].trim_end();
            let tail = &rest[brk..];
            format!("{head}{tail}")
        } else {
            rest.trim_end().to_string()
        }
    } else {
        trimmed.to_string()
    }
}

/// Splits a hierarchical path on `/` or `.` while preserving SV escaped tokens `\... `.
pub fn normalize_query_path(raw: &str) -> String {
    let s = raw.trim().trim_matches('/');
    if s.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' || bytes[i] == b'.' {
            i += 1;
            continue;
        }
        if bytes[i] == b'\\' {
            let start = i;
            i += 1;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            // Include optional trailing `[idx]` after whitespace if separated by space.
            let mut end = i;
            while end < bytes.len() && bytes[end].is_ascii_whitespace() {
                end += 1;
            }
            let slice_end = if end < bytes.len() && bytes[end] == b'[' {
                if let Some(close) = s[end..].find(']') {
                    i = end + close + 1;
                    i
                } else {
                    i = end;
                    i
                }
            } else {
                i = end;
                i
            };
            let leaf = normalize_sv_leaf(&s[start..slice_end]);
            if !leaf.is_empty() {
                parts.push(leaf);
            }
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b'/' && bytes[i] != b'.' {
                i += 1;
            }
            let leaf = normalize_sv_leaf(&s[start..i]);
            if !leaf.is_empty() {
                parts.push(leaf);
            }
        }
    }
    parts.join("/")
}

/// Formats a physical bit range using declared `packed_bounds` if present.
pub fn format_bit_range(
    base: &str,
    width: u32,
    packed_bounds: Option<(i128, i128)>,
    range: BitRange,
) -> String {
    if width <= 1 || (range.lo == 0 && range.hi + 1 >= width) {
        return base.to_string();
    }
    let (lo_sv, hi_sv) = match packed_bounds {
        Some((left, right)) => {
            if left >= right {
                (right + range.lo as i128, right + range.hi as i128)
            } else {
                (right - range.lo as i128, right - range.hi as i128)
            }
        }
        None => (range.lo as i128, range.hi as i128),
    };
    if range.lo == range.hi {
        format!("{base}[{lo_sv}]")
    } else {
        format!("{base}[{hi_sv}:{lo_sv}]")
    }
}
