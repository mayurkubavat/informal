//! What the session and the front end exchange: the request for a compile
//! or a model, the design as found (diagnostics, hierarchy, signals,
//! properties) and the lowered model.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Byte- and line/column-addressed source range inside a single file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSpan {
    /// Path of the source file containing this span.
    pub file: String,
    /// 1-based starting line number.
    pub start_line: u32,
    /// 1-based starting column number (in bytes).
    pub start_column: u32,
    /// 1-based ending line number.
    pub end_line: u32,
    /// 1-based ending column number (in bytes).
    pub end_column: u32,
    /// 0-based UTF-8 byte offset of the span start.
    pub start_offset: u32,
    /// 0-based UTF-8 byte offset of the span end.
    pub end_offset: u32,
}

/// Single actual argument passed to a preprocessor macro invocation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroArgInfo {
    /// Normalized text of the macro argument.
    pub text: String,
    /// 1-based line number where the argument starts.
    pub line: u32,
    /// 1-based column number where the argument starts.
    pub column: u32,
}

/// Top-level preprocessor macro call site responsible for an expanded RTL item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroCallSite {
    /// Invoked macro identifier (without leading backtick).
    pub macro_name: String,
    /// Path of the source file containing the macro invocation.
    pub file: String,
    /// 1-based line number of the invocation.
    pub line: u32,
    /// 1-based column number of the invocation.
    pub column: u32,
    /// Full source span covering the invocation and its argument list.
    pub span: SourceSpan,
    /// Collapsed single-line invocation text when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_text: Option<String>,
    /// Parsed positional macro arguments at the call site.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<MacroArgInfo>,
}

/// Compiler error or warning emitted during SystemVerilog parsing or elaboration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnostic {
    /// Severity string: `"error"` or `"warning"`.
    pub severity: String,
    /// Human-readable diagnostic message.
    pub message: String,
    /// Source file path, if associated with a location.
    #[serde(default)]
    pub file: Option<String>,
    /// 1-based line number, if associated with a location.
    #[serde(default)]
    pub line: Option<u32>,
    /// 1-based column number, if associated with a location.
    #[serde(default)]
    pub column: Option<u32>,
    /// Full source span when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
    /// Originating macro call site when the diagnostic points into a macro expansion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macro_call: Option<MacroCallSite>,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.file, self.line) {
            (Some(file), Some(line)) => write!(
                f,
                "{file}:{line}:{}: {}: {}",
                self.column.unwrap_or(0),
                self.severity,
                self.message
            ),
            _ => write!(f, "{}: {}", self.severity, self.message),
        }
    }
}

/// Elaborated module or interface instance in a [`Design`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Instance {
    /// Dot-separated hierarchical instance path (e.g. `top.u_core`).
    pub path: String,
    /// Name of the instantiated module or interface definition.
    pub module: String,
}

/// Elaborated signal, port, parameter, or enum constant in a [`Design`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Signal {
    /// Dot-separated full hierarchical signal path.
    pub path: String,
    /// Packed bit width (`0` for unsized/non-integral symbols).
    pub width: u64,
    /// Parameters and enum values.
    #[serde(default)]
    pub constant: bool,
}

/// One instance in the design browser's tree: where it is, what it
/// instantiates, its ports and named signals, and its child instances.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Scope {
    /// Hierarchical path, e.g. `fifo.u_wp`.
    pub path: String,
    /// Instance name (the last part of the path; the module name for a top).
    pub name: String,
    /// Module or interface definition name instantiated by this scope.
    pub module: String,
    /// Ports first (declaration order), then variables, nets and
    /// parameters as declared.
    pub signals: Vec<ScopeSignal>,
    /// Direct child module instances below this scope.
    pub children: Vec<Scope>,
}

/// A port or named signal of a [`Scope`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScopeSignal {
    /// Name relative to the scope (`g[0].x` inside a generate block).
    pub name: String,
    /// Packed bit width of the signal.
    pub width: u64,
    /// `port`, `variable`, `net` or `parameter`.
    pub kind: String,
    /// Ports only: `input`, `output`, `inout` or `ref`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
}

impl Scope {
    /// This scope and every scope below it, depth first.
    pub fn walk(&self) -> Vec<&Scope> {
        let mut out = vec![self];
        for c in &self.children {
            out.extend(c.walk());
        }
        out
    }
}

/// What the front end found in a design.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Design {
    /// `true` iff compilation and elaboration succeeded without error diagnostics.
    pub ok: bool,
    /// All error and warning diagnostics produced during elaboration.
    pub diagnostics: Vec<Diagnostic>,
    /// Top-level module instance names selected or inferred during elaboration.
    #[serde(default)]
    pub tops: Vec<String>,
    /// Flat list of all elaborated module and non-root interface instances.
    #[serde(default)]
    pub instances: Vec<Instance>,
    /// Flat list of all elaborated signals, ports, parameters, and enum constants.
    #[serde(default)]
    pub signals: Vec<Signal>,
    /// The instance tree with each scope's ports and signals (the app's
    /// Design browser). One root per top instance.
    #[serde(default)]
    pub hierarchy: Vec<Scope>,
    /// The properties written in the RTL: concurrent properties and
    /// procedural immediate assertions and covers (empty when the design
    /// cannot be lowered: see `not_lowered`).
    #[serde(default)]
    pub properties: Vec<RtlProperty>,
    /// Why the design has no model, when it compiles and does not lower:
    /// one line for each construct the front end does not model.
    #[serde(default)]
    pub not_lowered: Vec<String>,
    /// What the design holds, counted on its netlist as elaborated (before
    /// black boxes, cut points and properties): `None` when it does not
    /// lower.
    #[serde(default)]
    pub stats: Option<DesignStats>,
    /// Non-signal names visible to properties bound in an instance scope:
    /// `<inst>.<name>` for functions, tasks, `let`, named sequences/properties,
    /// typedefs, and imported package items, plus `$pkg:<pkg>` and
    /// `$pkg:<pkg>::<item>` for package-qualified references.
    #[serde(default, skip_serializing)]
    pub scope_names: Vec<String>,
}

/// Counts of a design's netlist (`get_design_info`): every number is
/// counted on svlang's netlist, none estimated.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DesignStats {
    /// Total elaborated instances (including the top module).
    pub instances: usize,
    /// Count of distinct module definitions instantiated in the design.
    pub modules: usize,
    /// Primary input count of the top module (aggregate ports counted per member).
    pub inputs: usize,
    /// Total primary input bit width.
    pub input_bits: u64,
    /// Primary output count of the top module (aggregate ports counted per member).
    pub outputs: usize,
    /// Total primary output bit width.
    pub output_bits: u64,
    /// Edge-triggered register (flip-flop) count.
    pub flops: usize,
    /// Total bit width across all flip-flops.
    pub flop_bits: u64,
    /// Level-sensitive latch count.
    pub latches: usize,
    /// Total bit width across all latches.
    pub latch_bits: u64,
    /// Unpacked arrays kept as memories, as declared.
    pub memories: Vec<MemoryInfo>,
    /// Clock signals the registers and memory write ports use, with the
    /// edges and how many registers (or write ports) on each.
    pub clocks: Vec<ClockInfo>,
    /// Asynchronous resets of registers.
    pub resets: Vec<ResetInfo>,
    /// Signal bit ranges nothing drives (free in the model).
    pub undriven: usize,
}

/// Summary of an unpacked array lowered as a memory in [`DesignStats`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryInfo {
    /// Hierarchical name of the memory array.
    pub name: String,
    /// Number of addressable words (depth).
    pub words: u64,
    /// Bit width of each word.
    pub width: u32,
}

/// Summary of a clock signal driving sequential state in [`DesignStats`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClockInfo {
    /// Hierarchical name of the clock signal.
    pub signal: String,
    /// `posedge` and/or `negedge`.
    pub edges: Vec<String>,
    /// Registers and memory write ports on it.
    pub registers: usize,
}

/// Summary of an asynchronous reset signal in [`DesignStats`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResetInfo {
    /// Hierarchical name of the asynchronous reset signal.
    pub signal: String,
    /// `true` for active-high reset; `false` for active-low reset.
    pub active_high: bool,
    /// Number of registers controlled by this asynchronous reset.
    pub registers: usize,
}

impl Design {
    /// Iterates over all diagnostics with `"error"` severity.
    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| d.severity == "error")
    }

    /// Names a property expression in the top module's scope uses that the
    /// design does not declare. Dotted names are checked by their first
    /// part (struct members, interface signals).
    pub fn unknown_names(&self, top: &str, expr: &str) -> Vec<String> {
        const SKIP: &[&str] = &[
            "posedge",
            "negedge",
            "edge",
            "disable",
            "iff",
            "implies",
            "or",
            "and",
            "not",
            "if",
            "else",
            "case",
            "endcase",
            "default",
            "inside",
            "dist",
            "throughout",
            "within",
            "intersect",
            "first_match",
            "until",
            "until_with",
            "s_until",
            "s_until_with",
            "s_eventually",
            "eventually",
            "nexttime",
            "s_nexttime",
            "always",
            "s_always",
            "strong",
            "weak",
            "accept_on",
            "reject_on",
            "sync_accept_on",
            "sync_reject_on",
            "signed",
            "unsigned",
            "type",
            "let",
            "const",
            "logic",
            "bit",
            "byte",
            "shortint",
            "int",
            "longint",
            "integer",
        ];
        let prefix = format!("{top}.");
        // Signals, plus instance names (the start of a hierarchical name),
        // plus functions/sequences/properties/typedefs/imports in `top`,
        // plus `top` itself for root-qualified XMRs (`top.u_sub.sig`).
        let mut known: std::collections::HashSet<&str> =
            self.top_signals(top).into_iter().map(|(n, _)| n).collect();
        if !top.is_empty() {
            known.insert(top);
        }
        known.extend(
            self.instances
                .iter()
                .filter_map(|i| i.path.strip_prefix(&prefix))
                .filter_map(|n| n.split(['.', '[']).next())
                .filter(|n| !n.is_empty()),
        );
        known.extend(
            self.signals
                .iter()
                .filter_map(|s| s.path.strip_prefix(&prefix))
                .filter_map(|n| n.split(['.', '[']).next())
                .filter(|n| !n.is_empty()),
        );
        known.extend(
            self.scope_names
                .iter()
                .filter_map(|s| s.strip_prefix(&prefix))
                .filter(|n| !n.contains('.')),
        );
        known.extend(
            self.scope_names
                .iter()
                .filter_map(|s| s.strip_prefix("$pkg:"))
                .filter(|n| !n.contains("::")),
        );
        let pkg_items: std::collections::HashSet<&str> = self
            .scope_names
            .iter()
            .filter_map(|s| s.strip_prefix("$pkg:"))
            .filter(|n| n.contains("::"))
            .collect();
        let b = expr.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        let mut prev_ident: Option<&str> = None;
        while i < b.len() {
            let c = b[i];
            if c.is_ascii_alphabetic() || c == b'_' {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$')
                {
                    i += 1;
                }
                let prev = if start > 0 { b[start - 1] } else { b' ' };
                let is_pkg_qual = start >= 2 && b[start - 2] == b':' && b[start - 1] == b':';
                let word = &expr[start..i];
                if is_pkg_qual {
                    if let Some(pkg) = prev_ident {
                        let key = format!("{pkg}::{word}");
                        if !pkg_items.contains(key.as_str()) && !out.iter().any(|w| w == &key) {
                            out.push(key);
                        }
                    }
                } else {
                    // `$past`, `4'd9`, `.member`, and digits glued to a base.
                    let skip = prev == b'$'
                        || prev == b'\''
                        || prev == b'.'
                        || prev.is_ascii_digit()
                        || SKIP.contains(&word);
                    if !skip && !known.contains(word) && !out.iter().any(|w| w == word) {
                        out.push(word.to_string());
                    }
                }
                prev_ident = Some(word);
            } else {
                if c != b':' {
                    prev_ident = None;
                }
                i += 1;
            }
        }
        out
    }

    /// Signals of the top instance, by their local name.
    pub fn top_signals(&self, top: &str) -> Vec<(&str, u64)> {
        let prefix = format!("{top}.");
        self.signals
            .iter()
            .filter_map(|s| {
                s.path
                    .strip_prefix(&prefix)
                    .filter(|n| !n.contains('.'))
                    .map(|n| (n, s.width))
            })
            .collect()
    }
}

/// Initial value policy for non-resettable / uninitialized registers
/// (`reset -non_resettable_regs 0|1|x`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NonResettableRegs {
    /// Leave non-resettable registers unconstrained (`Init::Free`, formal default).
    #[default]
    X,
    /// Initialize non-resettable registers and unknown initializer bits to `0`.
    Zero,
    /// Initialize non-resettable registers and unknown initializer bits to `1`.
    One,
}

impl NonResettableRegs {
    /// Parses a `reset -non_resettable_regs` value (`0`, `1`, or `x`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "0" => Ok(Self::Zero),
            "1" => Ok(Self::One),
            "x" | "X" => Ok(Self::X),
            other => Err(format!(
                "reset -non_resettable_regs: expected `0`, `1`, or `x` (got `{other}`)"
            )),
        }
    }

    /// Returns the canonical flag value string (`"0"`, `"1"`, or `"x"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X => "x",
            Self::Zero => "0",
            Self::One => "1",
        }
    }

    /// Returns `true` when this is the default unconstrained (`X`) policy.
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::X)
    }
}

/// What to compile, and for a model how.
#[derive(Debug, Clone, Default)]
pub struct Request {
    /// Ordered list of SystemVerilog source files to compile.
    pub files: Vec<PathBuf>,
    /// Preprocessor macro definitions `(name, optional_value)`.
    pub defines: Vec<(String, Option<String>)>,
    /// Preprocessor `` `include `` search directories.
    pub incdirs: Vec<PathBuf>,
    /// Library search directories (`-y`).
    pub library_dirs: Vec<PathBuf>,
    /// Library source files (`-v`).
    pub library_files: Vec<PathBuf>,
    /// Library filename extensions for `-y` lookups (`+libext+`).
    pub library_exts: Vec<String>,
    /// Explicit top-level module name, or `None` to infer a unique top.
    pub top: Option<String>,
    /// Top-level parameter overrides `(name, value_expr)`.
    pub params: Vec<(String, String)>,
    /// Model only: append the named-output section for traces (see
    /// [`TRACE_MARKER`]).
    pub trace_outputs: bool,
    /// Model only: cut points (`stopat`), as full hierarchical paths from
    /// the top module (`top.u_core.sig`). Each named signal is cut from its
    /// drivers and is a free value on every step.
    pub cut_points: Vec<String>,
    /// Model only: black boxes by module definition name. A boxed instance
    /// keeps its ports; nothing inside it is lowered and its outputs are free.
    pub black_box_modules: Vec<String>,
    /// Model only: black boxes by full hierarchical instance path from the
    /// top module (`top.u_core.u_mem`).
    pub black_box_instances: Vec<String>,
    /// Model only: write each cover as a `bad` line that is reached when
    /// the cover is hit. The session does, and tells covers from assertions
    /// by [`Lowered::properties`].
    pub cover_targets: bool,
    /// Model only: the declared clocks, each a top-level input of the top
    /// module: its name, the model steps it stays at one level, and the
    /// steps its wave is moved later. A design on one edge of one clock
    /// ignores them.
    pub clocks: Vec<(String, u32, u32)>,
    /// Model only: properties given by command, which the front end binds
    /// in the top module's scope and compiles: the name of the check, and
    /// the whole directive (`assert property (@(posedge clk) req |->
    /// ##[1:3] gnt)`). Each comes back in [`Lowered::properties`] under its
    /// name.
    pub properties: Vec<(String, String)>,
    /// Model only: the "in reset" condition, an expression in the top
    /// module's scope (`!rst_n`). The model holds it true at the start of
    /// every trace and false after: for the first model step when one step
    /// is a clock cycle, and for [`Self::tick`]'s steps when the model
    /// drives the clocks. Attempts of a property that start in reset are
    /// not checked.
    pub reset: Option<String>,
    /// Model only: initial value policy for non-resettable / uninitialized
    /// registers (`reset -non_resettable_regs 0|1|x`). Defaults to `X`
    /// (unconstrained `Init::Free`).
    pub non_resettable_regs: NonResettableRegs,
    /// Model only: the reset's length for a model that drives the clocks
    /// (a design on both clock edges, several clocks or computed clocks).
    pub tick: TickReset,
    /// Leave out the immediate assertions in `initial` blocks that check a
    /// signal at time zero (OpenTitan's `ASSERT_INIT_NET`), which are
    /// otherwise not supported. Only those checks are not made; the
    /// design's behaviour is the same. Off unless the user asks.
    pub skip_initial_checks: bool,
    /// Formally verify immediate assertions/assumptions/covers inside `initial`
    /// blocks at cycle 0 (`set_lowering verify_initial_checks on`) by gating
    /// them with a time-0 one-shot state (`init=1, next=0`).
    pub verify_initial_checks: bool,
    /// Lower `$isunknown(x)` as 0, since the model has no unknown value;
    /// it is otherwise not supported. A check such as `assert
    /// (!$isunknown(x))` then always holds and says nothing about the
    /// design. Off unless the user asks.
    pub isunknown_is_false: bool,
    /// When `true` (`set_lowering strict_case_eq on`), reject all 4-state
    /// `===`/`!==` comparisons instead of lowering known-operand comparisons
    /// (such as `disable iff (rst !== 1'b0)`) to 2-state `eq`/`neq`.
    pub strict_case_eq: bool,
    /// Model only: lower X and Z constant bits (`'x`, out-of-range array
    /// reads) as 0 instead of fresh free `<prefix>_x_<n>` inputs, matching
    /// synthesis refinement (e.g. CIRCT) and Verilator `--x-assign 0`.
    pub x_is_zero: bool,
    /// Model only: beside each named assertion with an antecedent, a cover
    /// target `<name>:precondition` of an attempt that is checked (the
    /// antecedent matches, past the first ticks, `disable iff` off), with
    /// the assertion's clock and reset: unreachable means its proof is
    /// vacuous (docs/vacuity.md). Written as `bad` lines with
    /// [`Self::cover_targets`].
    pub precondition_covers: bool,
    /// Model only: beside each named assertion with an antecedent, a cover
    /// target `<name>:witness` of a checked attempt where the consequent
    /// holds (`elaborate -create_related_covers {witness}`).
    pub witness_covers: bool,
    /// Model only: box variable-by-variable multipliers/dividers of width
    /// `>= W` (`elaborate -bbox_mul W`).
    pub bbox_mul_width: Option<u32>,
    /// Model only: box memories with `>= N` words (`elaborate -bbox_a N`).
    pub bbox_array_words: Option<usize>,
    /// Model only: synthesize branch true/false covers (`check_cov`).
    pub branch_covers: bool,
    /// Model only: synthesize register rise/fall toggle covers (`check_cov`).
    pub toggle_covers: bool,
    /// Model only: synthesize tri-state bus multi-driver contention assertions.
    pub tristate_contention_checks: bool,
    /// Model only: synthesize non-pulled internal tri-state bus floating assertions.
    pub tristate_floating_checks: bool,
}

/// How long the reset lasts in a model that drives the clocks, where one
/// model step is half a period of the fastest clock.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReset {
    /// Model steps the reset is held for.
    pub steps: u32,
    /// Clock cycles left out of the properties on a clock and edge with no
    /// entry in [`Self::by_clock`].
    pub cycles: u32,
    /// For a declared clock and edge (clock input, rising edge?): how many
    /// of its edges fall in the reset, so that a property on it skips
    /// exactly the attempts that start there.
    pub by_clock: Vec<(String, bool, u32)>,
}

/// A property in a model: one written in the RTL (`assert property`,
/// `assume property`, `cover property` inside a module), or one given by
/// command.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtlProperty {
    /// Full hierarchical name (`top.u_fifo.a_no_overflow`), also the name of
    /// its `bad` line in the model (assertions and covers).
    pub name: String,
    /// `assert`, `assume` or `cover`.
    pub kind: String,
    /// Why it is not in the model, when it uses an operator the front end
    /// does not compile yet.
    pub unsupported: Option<String>,
    /// Why it is not in the model, when it does not bind in the design (a
    /// property given by command that names an unknown signal, say).
    #[serde(default)]
    pub error: Option<String>,
    /// A liveness property (`req |-> s_eventually gnt`, `s_until`, `s_eventually [m:n]`,
    /// `strong(seq)`): has a `justice` target line in the model.
    #[serde(default)]
    pub liveness: bool,
    /// `true` when the property carries a safety check (`bad` or `constraint` line
    /// in the model). For dual-obligation properties (`s_until`, `s_eventually [m:n]`,
    /// `strong(seq)`), both `safety` and `liveness` are `true`.
    #[serde(default)]
    pub safety: bool,
    /// `true` when the RTL concurrent property has an enclosing procedural enabling
    /// condition (`if`/`case` inside an `always` block, IEEE 1800-2023 §16.14.6).
    #[serde(default)]
    pub has_proc_enable: bool,
    /// The property as written in the RTL: what stands between the
    /// parentheses of `assert property ( ... )`, on one line. `None` when
    /// it cannot be read from the source (code from a macro, say).
    #[serde(default)]
    pub text: Option<String>,
    /// Source file where the RTL property is declared, if available.
    pub file: Option<String>,
    /// 1-based line number where the RTL property is declared, if available.
    pub line: Option<u32>,
    /// Statement source span in `file`, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<SourceSpan>,
    /// Originating macro call site if the property was expanded from a macro.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub macro_call: Option<MacroCallSite>,
}

/// The comment line that starts [`crate::lower`]'s trace section: `output` lines
/// naming the combinational nets. Text before it is exactly the model
/// without [`Request::trace_outputs`], which is what engines get.
pub const TRACE_MARKER: &str = "; informal-trace-outputs";

/// Split a lowered model at [`TRACE_MARKER`]: (engine model, trace section).
pub fn split_trace(btor2: &str) -> (&str, &str) {
    match btor2.find(TRACE_MARKER) {
        Some(i) => btor2.split_at(i),
        None => (btor2, ""),
    }
}

/// One emitted Btor2 node representing an X source or symbolic constant state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Btor2XSource {
    /// Emitted Btor2 node ID (`1`-based).
    pub node: u32,
    /// Exact emitted Btor2 symbol name.
    pub symbol: String,
    /// Bit width of the Btor2 node.
    pub width: u32,
}

/// Structured manifest of X sources emitted into [`Lowered::btor2`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Btor2XSources {
    /// Uninitialized Btor2 `state` nodes (registers and latches with no known `init`).
    #[serde(default)]
    pub uninit_states: Vec<Btor2XSource>,
    /// Free Btor2 `input` nodes synthesized for `x`/`z` bits in constants (`<prefix>_x_<n>`).
    #[serde(default)]
    pub x_const_inputs: Vec<Btor2XSource>,
    /// Free Btor2 `input` nodes synthesized for plain undriven slices (`<sig>_undriven`).
    #[serde(default)]
    pub undriven_inputs: Vec<Btor2XSource>,
}

impl Btor2XSources {
    /// Returns `true` when there are no uninitialized states, X-constant inputs,
    /// or plain undriven inputs.
    pub fn is_empty(&self) -> bool {
        self.uninit_states.is_empty()
            && self.x_const_inputs.is_empty()
            && self.undriven_inputs.is_empty()
    }
}

/// A design lowered to Btor2.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Lowered {
    /// When false, `errors` says why: a compile error, or a construct the
    /// front end does not model (never a guess, decision D13).
    pub ok: bool,
    /// Fatal compilation or lowering errors explaining why `ok` is `false`.
    pub errors: Vec<String>,
    /// Non-fatal informational notes emitted during lowering and property compilation.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Serialized Btor2 model text (optionally followed by [`TRACE_MARKER`] outputs).
    #[serde(default)]
    pub btor2: String,
    /// The concurrent properties written in the RTL, then those given in
    /// [`Request::properties`].
    #[serde(default)]
    pub properties: Vec<RtlProperty>,
    /// The design uses both edges of its clock, several clocks or computed
    /// clocks, so the model drives the clocks and one model step is half a
    /// period of the fastest one.
    #[serde(default)]
    pub half_cycle: bool,
    /// Structured manifest of uninitialized states, X-constant inputs, and undriven inputs
    /// emitted in [`Self::btor2`].
    #[serde(default)]
    pub x_sources: Btor2XSources,
    /// Deterministic symbolic constant `state` nodes (`(* anyconst *)`, `next(s) == s`, no `init`)
    /// emitted in [`Self::btor2`], kept separate from genuine uninitialized 4-state RTL flops/latches.
    #[serde(default)]
    pub anyconst_states: Vec<Btor2XSource>,
}
