//! Canonical version-neutral Power Intent IR for IEEE 1801 UPF (1.0–4.0)
//! and Cadence CPF (1.1–2.0).

pub mod diag;
pub mod domain;
pub mod glob;
pub mod path;
pub mod state;
pub mod strategy;
pub mod supply;

pub use diag::{DiagSeverity, UpfDiag, UpfLoc};
pub use domain::{DeferredOp, DesignAttribute, InterfaceCellRule, PortAttribute, PowerDomain};
pub(crate) use glob::{
    closed_bracket_kind, escape_sv_escaped_backslashes_for_glob, has_unescaped_glob_wildcards,
    unescape_rtl_brackets,
};
pub use glob::{escape_glob, escape_glob_brackets, escape_rtl_brackets, glob, is_glob_char_class};
pub(crate) use path::{
    has_hier_sep, is_glob_escaped_bracket_at, last_hier_segment, push_norm_segments,
    scan_sv_escaped_ident_end, split_handle_dot, split_hier_segments, split_parent_leaf,
    strip_sv_escapes_in_glob, strip_sv_escapes_in_path, trim_hier_path,
};
pub use path::{normalize_scope, qualify_name, qualify_ref, qualify_signal_ref, split_tcl_list};
pub use state::{
    parse_uv_scalar, strip_outer_braces, IllegalStateCombination, PowerStateDef, PstRow, PstTable,
    SimState, SupplyRailState, UpfVersion, VoltageSpec,
};
pub use strategy::{
    AppliesTo, ClampValue, InrushLimitRule, IsolationStrategy, LevelShifterStrategy, LsRule,
    PowerSwitchDef, RepeaterStrategy, RetentionStrategy, Sense, SimCorruptionControl,
    StrategyLocation, SwitchStateExpr,
};
pub use supply::{
    PortStateDef, SupplyDirection, SupplyEquivalence, SupplyNet, SupplyPort, SupplySet,
};

use serde::{Deserialize, Serialize};

/// Microvolts per Volt (`1 V = 1_000_000 uV`).
pub const UV_PER_VOLT: i64 = 1_000_000;

/// Default voltage comparison tolerance in microvolts (`1 mV = 1_000 uV`).
pub const DEFAULT_VOLTAGE_TOL_UV: i64 = 1_000;

/// Typed index into [`PowerIntent::supply_ports`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SupplyPortId(pub u32);

/// Typed index into [`PowerIntent::supply_nets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SupplyNetId(pub u32);

/// Typed index into [`PowerIntent::supply_sets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SupplySetId(pub u32);

/// Typed index into [`PowerIntent::domains`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PowerDomainId(pub u32);

/// Typed index into [`PowerIntent::power_switches`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PowerSwitchId(pub u32);

/// Typed index into [`PowerIntent::isolation_strategies`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct IsoId(pub u32);

/// Typed index into [`PowerIntent::level_shifter_strategies`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LsId(pub u32);

/// Typed index into [`PowerIntent::retention_strategies`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RetId(pub u32);

/// Typed index into [`PowerIntent::pst_tables`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PstId(pub u32);

/// Version-neutral canonical Power Intent IR produced by `upf` and `cpf`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerIntent {
    /// Declared UPF or CPF dialect version, if specified.
    pub upf_version: Option<UpfVersion>,
    /// Top-level design module name (`set_design_top`), if declared.
    pub design_top: Option<String>,
    /// Active hierarchy separator character (default `'/'`).
    pub hierarchy_separator: char,
    /// Whether implicit supply sets are synthesized for legacy UPF 1.0 domains.
    pub create_implicit_supply_sets: bool,
    /// Paths of all UPF/CPF files loaded into this intent.
    pub loaded_files: Vec<String>,
    /// All declared supply ports.
    pub supply_ports: Vec<SupplyPort>,
    /// All declared supply nets.
    pub supply_nets: Vec<SupplyNet>,
    /// All declared or implicit supply sets.
    pub supply_sets: Vec<SupplySet>,
    /// Supply net/set equivalence declarations (`set_equivalent`).
    pub equivalences: Vec<SupplyEquivalence>,
    /// All declared power domains.
    pub domains: Vec<PowerDomain>,
    /// All `add_power_state` definitions.
    pub power_states: Vec<PowerStateDef>,
    /// Explicitly illegal multi-domain state combinations.
    pub illegal_combinations: Vec<IllegalStateCombination>,
    /// Power State Tables (`create_pst`).
    pub pst_tables: Vec<PstTable>,
    /// Isolation strategies (`set_isolation`).
    pub isolation_strategies: Vec<IsolationStrategy>,
    /// Level-shifter strategies (`set_level_shifter`).
    pub level_shifter_strategies: Vec<LevelShifterStrategy>,
    /// State-retention strategies (`set_retention`).
    pub retention_strategies: Vec<RetentionStrategy>,
    /// Power switch definitions (`create_power_switch`).
    pub power_switches: Vec<PowerSwitchDef>,
    /// Port attribute directives (`set_port_attributes`).
    pub port_attributes: Vec<PortAttribute>,
    /// Repeater strategies (`set_repeater`).
    pub repeater_strategies: Vec<RepeaterStrategy>,
    /// Design attribute directives (`set_design_attributes`).
    pub design_attributes: Vec<DesignAttribute>,
    /// Interface cell mapping rules (`use_interface_cell`).
    pub interface_cells: Vec<InterfaceCellRule>,
    /// Simulation corruption control directives (`sim_corruption_control`).
    #[serde(default)]
    pub sim_corruption_controls: Vec<SimCorruptionControl>,
    /// Power-switch inrush current limit rules (`set_inrush_limit`).
    #[serde(default)]
    pub inrush_limits: Vec<InrushLimitRule>,
    /// Deferred order-independent operations resolved in phase 2.
    pub deferred_ops: Vec<DeferredOp>,
    /// Diagnostics collected during parsing and resolution.
    pub diagnostics: Vec<UpfDiag>,
}

impl Default for PowerIntent {
    fn default() -> Self {
        Self {
            upf_version: None,
            design_top: None,
            hierarchy_separator: '/',
            create_implicit_supply_sets: true,
            loaded_files: Vec::new(),
            supply_ports: Vec::new(),
            supply_nets: Vec::new(),
            supply_sets: Vec::new(),
            equivalences: Vec::new(),
            domains: Vec::new(),
            power_states: Vec::new(),
            illegal_combinations: Vec::new(),
            pst_tables: Vec::new(),
            isolation_strategies: Vec::new(),
            level_shifter_strategies: Vec::new(),
            retention_strategies: Vec::new(),
            power_switches: Vec::new(),
            port_attributes: Vec::new(),
            repeater_strategies: Vec::new(),
            design_attributes: Vec::new(),
            interface_cells: Vec::new(),
            sim_corruption_controls: Vec::new(),
            inrush_limits: Vec::new(),
            deferred_ops: Vec::new(),
            diagnostics: Vec::new(),
        }
    }
}
