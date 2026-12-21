//! Isolation, level-shifter, retention, power-switch, and repeater strategies.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::diag::UpfLoc;
use super::{IsoId, LsId, PowerSwitchId, RetId};

/// Port direction filter (`-applies_to`) for strategies and port attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AppliesTo {
    /// Applies only to input ports of the domain/elements.
    Inputs,
    /// Applies only to output ports of the domain/elements.
    Outputs,
    /// Applies to both inputs and outputs.
    Both,
}

impl AppliesTo {
    /// Parses a UPF `-applies_to` value (`inputs`, `outputs`, `both`).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "inputs" | "input" => Ok(Self::Inputs),
            "outputs" | "output" => Ok(Self::Outputs),
            "both" => Ok(Self::Both),
            _ => Err(format!("invalid -applies_to `{s}`")),
        }
    }
}

/// Isolation clamp value (`-clamp_value`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ClampValue {
    /// Clamp to logic `0`.
    Zero,
    /// Clamp to logic `1`.
    One,
    /// Hold previous value using an isolation latch.
    Latch,
    /// Any clamp value is permitted (`any`).
    Any,
    /// High-impedance (`z`) clamp.
    Z,
}

impl ClampValue {
    /// Parses a UPF/CPF clamp value token.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "0" | "zero" | "low" => Ok(Self::Zero),
            "1" | "one" | "high" => Ok(Self::One),
            "latch" | "hold" => Ok(Self::Latch),
            "any" => Ok(Self::Any),
            "z" | "tristate" => Ok(Self::Z),
            _ => Err(format!("invalid clamp_value `{s}`")),
        }
    }
}

/// Active level or edge sense of a control signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Sense {
    /// Active-high level (`high` / `1`).
    High,
    /// Active-low level (`low` / `0`).
    Low,
    /// Rising-edge triggered (`posedge`).
    Posedge,
    /// Falling-edge triggered (`negedge`).
    Negedge,
}

impl Sense {
    /// Parses a UPF/CPF control sense token.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "high" | "1" | "active_high" => Ok(Self::High),
            "low" | "0" | "active_low" => Ok(Self::Low),
            "posedge" => Ok(Self::Posedge),
            "negedge" => Ok(Self::Negedge),
            _ => Err(format!("invalid sense `{s}`")),
        }
    }
}

/// Physical/logical placement location (`-location`) for isolation or level-shifter cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StrategyLocation {
    /// Inside the strategy's own domain (`self`).
    Self_,
    /// In the enclosing parent scope (`parent`).
    Parent,
    /// In a sibling domain (`sibling`).
    Sibling,
    /// At each fanout sink (`fanout`).
    Fanout,
    /// Tool-selected placement (`automatic`).
    Automatic,
    /// Other/remote domain (`other`).
    Other,
}

impl StrategyLocation {
    /// Parses a UPF/CPF `-location` token.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "self" => Ok(Self::Self_),
            "parent" => Ok(Self::Parent),
            "sibling" => Ok(Self::Sibling),
            "fanout" => Ok(Self::Fanout),
            "automatic" => Ok(Self::Automatic),
            "other" => Ok(Self::Other),
            _ => Err(format!("invalid -location `{s}`")),
        }
    }
}

/// Voltage shifting direction (`-rule`) for a level-shifter strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LsRule {
    /// Shift from a lower voltage domain to a higher voltage domain.
    LowToHigh,
    /// Shift from a higher voltage domain to a lower voltage domain.
    HighToLow,
    /// Shift in either voltage direction (`both`).
    Both,
}

impl LsRule {
    /// Parses a UPF `-rule` token (`low_to_high`, `high_to_low`, `both`).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low_to_high" => Ok(Self::LowToHigh),
            "high_to_low" => Ok(Self::HighToLow),
            "both" => Ok(Self::Both),
            _ => Err(format!("invalid level-shifter -rule `{s}`")),
        }
    }
}

/// Isolation strategy (`set_isolation` / CPF `create_isolation_rule`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationStrategy {
    /// Unique identifier within [`super::PowerIntent::isolation_strategies`].
    pub id: IsoId,
    /// Scope-qualified strategy name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Owning power domain name.
    pub domain: String,
    /// Port direction filter (`-applies_to`).
    pub applies_to: Option<AppliesTo>,
    /// Optional clamp filter (`-applies_to_clamp`).
    pub applies_to_clamp: Option<ClampValue>,
    /// Included design element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Excluded design element patterns (`-exclude_elements`).
    pub exclude_elements: Vec<String>,
    /// Source supply set/domain filter (`-source`).
    pub source_filter: Option<String>,
    /// Sink supply set/domain filter (`-sink`).
    pub sink_filter: Option<String>,
    /// Whether `-diff_supply_only` was requested.
    pub diff_supply_only: bool,
    /// Whether `-no_isolation` exempts matching crossings.
    pub no_isolation: bool,
    /// Whether `-force_isolation` mandates isolation even on equivalent supplies.
    pub force_isolation: bool,
    /// Required clamp value (`-clamp_value`).
    pub clamp_value: Option<ClampValue>,
    /// Isolation cell supply set (`-isolation_supply_set`).
    pub isolation_supply_set: Option<String>,
    /// Legacy isolation power net (`-isolation_power_net`).
    pub isolation_power_net: Option<String>,
    /// Legacy isolation ground net (`-isolation_ground_net`).
    pub isolation_ground_net: Option<String>,
    /// Isolation enable control signal (`-isolation_signal`).
    pub isolation_signal: Option<String>,
    /// Active sense of `isolation_signal`.
    pub isolation_sense: Option<Sense>,
    /// Scope where `isolation_signal` is resolved (when distinct from `scope`).
    #[serde(default)]
    pub ctrl_scope: Option<String>,
    /// Target placement location (`-location`).
    pub location: Option<StrategyLocation>,
    /// Mapped isolation Liberty cell names.
    pub mapped_cells: Vec<String>,
    /// Mapped library model name, if any.
    pub mapped_lib_model: Option<String>,
    /// Declaration order used for UPF precedence tie-breaking.
    pub precedence_order: u32,
    /// True if created/modified via `-update`.
    pub update: bool,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}

/// Level-shifter strategy (`set_level_shifter` / CPF `create_level_shifter_rule`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelShifterStrategy {
    /// Unique identifier within [`super::PowerIntent::level_shifter_strategies`].
    pub id: LsId,
    /// Scope-qualified strategy name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Owning power domain name.
    pub domain: String,
    /// Port direction filter (`-applies_to`).
    pub applies_to: Option<AppliesTo>,
    /// Allowed shifting direction (`-rule`).
    pub rule: Option<LsRule>,
    /// Voltage difference threshold in microvolts (`-threshold`).
    pub threshold_uv: Option<i64>,
    /// Included design element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Excluded design element patterns (`-exclude_elements`).
    pub exclude_elements: Vec<String>,
    /// Source supply set/domain filter (`-source`).
    pub source_filter: Option<String>,
    /// Sink supply set/domain filter (`-sink`).
    pub sink_filter: Option<String>,
    /// Whether `-no_shift` exempts matching crossings.
    pub no_shift: bool,
    /// Whether `-force_shift` mandates shifting even within threshold.
    pub force_shift: bool,
    /// Target placement location (`-location`).
    pub location: Option<StrategyLocation>,
    /// Input supply set (`-input_supply_set`).
    pub input_supply_set: Option<String>,
    /// Output supply set (`-output_supply_set`).
    pub output_supply_set: Option<String>,
    /// Internal supply set (`-internal_supply_set`).
    pub internal_supply_set: Option<String>,
    /// Mapped level-shifter Liberty cell names.
    pub mapped_cells: Vec<String>,
    /// Declaration order used for UPF precedence tie-breaking.
    pub precedence_order: u32,
    /// True if created/modified via `-update`.
    pub update: bool,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}

/// State-retention strategy (`set_retention` / CPF `create_state_retention_rule`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionStrategy {
    /// Unique identifier within [`super::PowerIntent::retention_strategies`].
    pub id: RetId,
    /// Scope-qualified strategy name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Owning power domain name.
    pub domain: String,
    /// Included sequential element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Excluded element patterns (`-exclude_elements`).
    pub exclude_elements: Vec<String>,
    /// Whether `-no_retention` exempts matching elements.
    pub no_retention: bool,
    /// Backup retention supply set (`-retention_supply_set`).
    pub retention_supply_set: Option<String>,
    /// Legacy retention power net (`-retention_power_net`).
    pub retention_power_net: Option<String>,
    /// Legacy retention ground net (`-retention_ground_net`).
    pub retention_ground_net: Option<String>,
    /// State-save control signal (`-save_signal`).
    pub save_signal: Option<String>,
    /// Active sense of `save_signal`.
    pub save_sense: Option<Sense>,
    /// Boolean save enable condition (`-save_condition`).
    pub save_condition: Option<String>,
    /// Scope for resolving `save_signal`.
    #[serde(default)]
    pub save_scope: Option<String>,
    /// Scope for resolving `save_condition`.
    #[serde(default)]
    pub save_cond_scope: Option<String>,
    /// State-restore control signal (`-restore_signal`).
    pub restore_signal: Option<String>,
    /// Active sense of `restore_signal`.
    pub restore_sense: Option<Sense>,
    /// Boolean restore enable condition (`-restore_condition`).
    pub restore_condition: Option<String>,
    /// Scope for resolving `restore_signal`.
    #[serde(default)]
    pub restore_scope: Option<String>,
    /// Scope for resolving `restore_condition`.
    #[serde(default)]
    pub restore_cond_scope: Option<String>,
    /// Retention mode condition (`-retention_condition`).
    pub retention_condition: Option<String>,
    /// Scope for resolving `retention_condition`.
    #[serde(default)]
    pub retention_cond_scope: Option<String>,
    /// Whether `-use_retention_as_primary` is set.
    pub use_retention_as_primary: bool,
    /// Mapped retention Liberty cell names.
    pub mapped_cells: Vec<String>,
    /// Mapped library model name, if any.
    pub mapped_lib_model: Option<String>,
    /// Declaration order used for UPF precedence tie-breaking.
    pub precedence_order: u32,
    /// True if created/modified via `-update`.
    pub update: bool,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}

/// Named power-switch state predicate (`-on_state`, `-off_state`, `-error_state`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwitchStateExpr {
    /// State name.
    pub state_name: String,
    /// Input supply port selected in this state (for `-on_state`).
    pub supply_port: Option<String>,
    /// Boolean control expression activating this state.
    pub expr: String,
}

/// Power switch definition (`create_power_switch` / CPF `create_power_switch_rule`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerSwitchDef {
    /// Unique identifier within [`super::PowerIntent::power_switches`].
    pub id: PowerSwitchId,
    /// Scope-qualified switch name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Owning power domain name.
    pub domain: String,
    /// Optional supply set associated with the switch.
    pub supply_set: Option<String>,
    /// Input supply ports as `(port_name, net_name)` pairs.
    pub input_supply_ports: Vec<(String, String)>,
    /// Output supply ports as `(port_name, net_name)` pairs.
    pub output_supply_ports: Vec<(String, String)>,
    /// Control input ports as `(port_name, net_expr)` pairs.
    pub control_ports: Vec<(String, String)>,
    /// Per-control-port resolution scopes when synthesized across scopes.
    #[serde(default)]
    pub control_port_scopes: BTreeMap<String, String>,
    /// True if control ports were synthesized from CPF `-shutoff_condition`.
    #[serde(default)]
    pub shutoff_synthesized_ctrl: bool,
    /// Acknowledge output ports as `(port_name, net_name)` pairs.
    pub ack_ports: Vec<(String, String)>,
    /// Switch ON state expressions (`-on_state`).
    pub on_states: Vec<SwitchStateExpr>,
    /// Switch OFF state expressions (`-off_state`).
    pub off_states: Vec<SwitchStateExpr>,
    /// Switch ERROR state expressions (`-error_state`).
    pub error_states: Vec<SwitchStateExpr>,
    /// Mapped power-switch Liberty cell names.
    pub mapped_cells: Vec<String>,
    /// Per-switch peak inrush current in microamps, if annotated.
    #[serde(default)]
    pub inrush_current_ua: Option<u64>,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}

/// Always-on repeater strategy (`set_repeater`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepeaterStrategy {
    /// Scope-qualified strategy name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Owning power domain name.
    pub domain: String,
    /// Port direction filter (`-applies_to`).
    pub applies_to: Option<AppliesTo>,
    /// Included element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Excluded element patterns (`-exclude_elements`).
    pub exclude_elements: Vec<String>,
    /// Source supply filter (`-source`).
    pub source_filter: Option<String>,
    /// Sink supply filter (`-sink`).
    pub sink_filter: Option<String>,
    /// Repeater power supply set (`-repeater_supply`).
    pub repeater_supply: Option<String>,
    /// Mapped always-on buffer/repeater Liberty cells.
    pub mapped_cells: Vec<String>,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}

/// IEEE 1801-2018 (UPF 3.1) `sim_corruption_control` directive enabling or
/// disabling power-down corruption per power domain or design element.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimCorruptionControl {
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Optional target power domain name (`-domain`).
    pub domain: Option<String>,
    /// Included design element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Excluded design element patterns (`-exclude_elements`).
    pub exclude_elements: Vec<String>,
    /// True to enable power-down corruption, false to disable it.
    pub enable: bool,
    /// Whether element matching is transitive.
    pub transitive: bool,
    /// Declaration order for precedence resolution.
    pub precedence_order: u32,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}

/// UPF 3.1 `set_inrush_limit` rule constraining concurrent power-switch ramps
/// and aggregate simultaneous inrush current (microamps).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InrushLimitRule {
    /// Rule name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Target power switch names (`-switches`).
    pub switches: Vec<String>,
    /// Target power domain names (`-domains`).
    pub domains: Vec<String>,
    /// Maximum number of switches allowed to ramp simultaneously.
    pub max_concurrent: Option<u32>,
    /// Maximum aggregate simultaneous inrush current in microamps.
    pub max_current_ua: Option<u64>,
    /// Per-switch inrush current overrides in microamps.
    pub switch_currents_ua: BTreeMap<String, u64>,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}
