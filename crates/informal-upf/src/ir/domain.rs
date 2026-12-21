//! Power domains, port/design attributes, interface cell rules, and deferred resolution ops.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::diag::UpfLoc;
use super::strategy::{AppliesTo, ClampValue, Sense, StrategyLocation};
use super::supply::PortStateDef;
use super::PowerDomainId;

/// Power domain declaration (`create_power_domain`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerDomain {
    /// Unique identifier within [`super::PowerIntent::domains`].
    pub id: PowerDomainId,
    /// Scope-qualified domain name.
    pub name: String,
    /// Unqualified leaf domain name.
    pub short_name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Whether `-include_scope` was specified.
    pub include_scope: bool,
    /// Included design element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Excluded design element patterns (`-exclude_elements`).
    pub exclude_elements: Vec<String>,
    /// Whether element membership is transitive (`-transitive`).
    pub transitive: bool,
    /// Whether the domain is marked `-atomic`.
    pub atomic: bool,
    /// Primary supply set name associated with this domain, if any.
    pub primary_supply_set: Option<String>,
    /// Additional named supply handles (`-supply {handle set}` / `associate_supply_set`).
    pub supply_handles: BTreeMap<String, String>,
    /// Legacy UPF 1.0 primary power net from `set_domain_supply_net`.
    pub legacy_primary_power_net: Option<String>,
    /// Legacy UPF 1.0 primary ground net from `set_domain_supply_net`.
    pub legacy_primary_ground_net: Option<String>,
    /// True if this is the top-level/default power domain.
    pub is_top: bool,
    /// True if created/modified with `-update`.
    pub update: bool,
    /// Source location of the declaration.
    pub loc: Option<UpfLoc>,
}

/// Port-level power attribute directive (`set_port_attributes` / `set_related_supply_net`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortAttribute {
    /// Explicitly listed port patterns (`-ports`).
    pub ports: Vec<String>,
    /// Target element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Excluded element patterns (`-exclude_elements`).
    pub exclude_elements: Vec<String>,
    /// Target domain names (`-domains`).
    pub domains: Vec<String>,
    /// Port direction filter (`-applies_to`).
    pub applies_to: Option<AppliesTo>,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Driver supply set (`-driver_supply`).
    pub driver_supply: Option<String>,
    /// Receiver supply set (`-receiver_supply`).
    pub receiver_supply: Option<String>,
    /// Related power port/net (`-related_power_port`).
    pub related_power_port: Option<String>,
    /// Related ground port/net (`-related_ground_port`).
    pub related_ground_port: Option<String>,
    /// Related bias ports/nets (`-related_bias_ports`).
    pub related_bias_ports: Vec<String>,
    /// Port clamp value attribute (`-clamp_value`).
    pub clamp_value: Option<ClampValue>,
    /// Repeater supply set (`-repeater_supply`).
    pub repeater_supply: Option<String>,
    /// Explicit isolation assertion (`-is_isolated`).
    pub is_isolated: Option<bool>,
    /// True if targeting hard-macro boundary ports (`-is_hard_macro`).
    pub is_hard_macro: bool,
    /// Target Liberty/design model name (`-model`), if specified.
    pub model: Option<String>,
    /// Additional key/value attributes from `-attribute`.
    pub attributes: BTreeMap<String, String>,
    /// Source location of the directive.
    pub loc: Option<UpfLoc>,
}

/// Design-level attribute directive (`set_design_attributes`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesignAttribute {
    /// Target element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Excluded element patterns (`-exclude_elements`).
    pub exclude_elements: Vec<String>,
    /// Target model/module names (`-models`).
    pub models: Vec<String>,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// True if `-is_hard_macro` was asserted.
    pub is_hard_macro: bool,
    /// Arbitrary key/value design attributes (`-attribute`).
    pub attributes: BTreeMap<String, String>,
    /// Source location of the directive.
    pub loc: Option<UpfLoc>,
}

/// Interface cell mapping directive (`use_interface_cell`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterfaceCellRule {
    /// Rule name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Target power domain name (`-domain`).
    pub domain: String,
    /// Strategy name referenced by `-strategy`, if any.
    pub strategy: Option<String>,
    /// Target element patterns (`-elements`).
    pub elements: Vec<String>,
    /// Mapped library cell names (`-lib_cells`).
    pub lib_cells: Vec<String>,
    /// Supply-set mapping pairs (`-map_supply_set`).
    pub map_supply_set: Vec<(String, String)>,
    /// True if `-update` was specified.
    pub update: bool,
    /// Source location of the directive.
    pub loc: Option<UpfLoc>,
}

/// Order-independent UPF/CPF operation recorded during parsing and replayed
/// during phase-2 resolution once all targets exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeferredOp {
    /// Deferred `add_port_state` targeting a supply port or net.
    AddPortState {
        /// Target supply port or net name.
        target: String,
        /// Enclosing scope path.
        scope: String,
        /// Port states to attach.
        states: Vec<PortStateDef>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred `connect_supply_net` binding ports, pins, or domain elements.
    ConnectSupplyNet {
        /// Supply net name.
        net: String,
        /// Enclosing scope path.
        scope: String,
        /// Supply ports to connect (`-ports`).
        ports: Vec<String>,
        /// Design pins to connect (`-pins`).
        pins: Vec<String>,
        /// Optional target domain (`-domain`).
        domain: Option<String>,
        /// Optional target element patterns (`-elements`).
        elements: Vec<String>,
        /// Whether `-transitive` was specified.
        transitive: bool,
        /// Optional PG pin type filter (`-pg_type`).
        pg_type: Option<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred `associate_supply_set` binding a supply set to a domain handle.
    AssociateSupplySet {
        /// Supply set name.
        supply_set: String,
        /// Target handle (`domain.handle`).
        handle: String,
        /// Enclosing scope path.
        scope: String,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred legacy `set_domain_supply_net` command.
    SetDomainSupplyNet {
        /// Target domain name.
        domain: String,
        /// Enclosing scope path.
        scope: String,
        /// Primary power net name, if provided.
        primary_power_net: Option<String>,
        /// Primary ground net name, if provided.
        primary_ground_net: Option<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred UPF 1.0 `set_isolation_control` refinement.
    SetIsolationControl {
        /// Isolation strategy name.
        name: String,
        /// Enclosing scope path.
        scope: String,
        /// Target power domain name.
        domain: String,
        /// Isolation enable signal expression.
        isolation_signal: Option<String>,
        /// Active sense of the isolation signal.
        isolation_sense: Option<Sense>,
        /// Placement location override.
        location: Option<StrategyLocation>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred `map_isolation_cell` binding library cells to an isolation strategy.
    MapIsolationCell {
        /// Isolation strategy name.
        name: String,
        /// Enclosing scope path.
        scope: String,
        /// Target power domain name.
        domain: String,
        /// Mapped library cell names.
        lib_cells: Vec<String>,
        /// Optional cell type filter (`-lib_cell_type`).
        lib_cell_type: Option<String>,
        /// Optional library model name (`-lib_model_name`).
        lib_model_name: Option<String>,
        /// Optional element filter (`-elements`).
        elements: Vec<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred `map_level_shifter_cell` binding library cells to a level-shifter strategy.
    MapLevelShifterCell {
        /// Level-shifter strategy name.
        name: String,
        /// Enclosing scope path.
        scope: String,
        /// Target power domain name.
        domain: String,
        /// Mapped library cell names.
        lib_cells: Vec<String>,
        /// Optional element filter (`-elements`).
        elements: Vec<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred UPF 1.0 `set_retention_control` refinement.
    SetRetentionControl {
        /// Retention strategy name.
        name: String,
        /// Enclosing scope path.
        scope: String,
        /// Target power domain name.
        domain: String,
        /// Save signal and sense (`-save_signal`).
        save_signal: Option<(String, Sense)>,
        /// Restore signal and sense (`-restore_signal`).
        restore_signal: Option<(String, Sense)>,
        /// Save boolean condition (`-save_condition`).
        save_condition: Option<String>,
        /// Restore boolean condition (`-restore_condition`).
        restore_condition: Option<String>,
        /// Restore mutex assertion (`-assert_r_mutex`).
        assert_r_mutex: Option<String>,
        /// Save mutex assertion (`-assert_s_mutex`).
        assert_s_mutex: Option<String>,
        /// Save/restore mutex assertion (`-assert_rs_mutex`).
        assert_rs_mutex: Option<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred `set_retention_elements` refining a retention strategy's targets.
    SetRetentionElements {
        /// Retention strategy name.
        name: String,
        /// Enclosing scope path.
        scope: String,
        /// Target power domain name.
        domain: String,
        /// Included elements (`-elements`).
        elements: Vec<String>,
        /// Excluded elements (`-exclude_elements`).
        exclude_elements: Vec<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred `map_retention_cell` binding library cells to a retention strategy.
    MapRetentionCell {
        /// Retention strategy name.
        name: String,
        /// Enclosing scope path.
        scope: String,
        /// Target power domain name.
        domain: String,
        /// Mapped library cell names.
        lib_cells: Vec<String>,
        /// Optional library cell type (`-lib_cell_type`).
        lib_cell_type: Option<String>,
        /// Optional library model name (`-lib_model_name`).
        lib_model_name: Option<String>,
        /// Optional element filter (`-elements`).
        elements: Vec<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred `map_power_switch` binding library switch cells to switch definitions.
    MapPowerSwitch {
        /// Target power switch names.
        switches: Vec<String>,
        /// Enclosing scope path.
        scope: String,
        /// Optional target power domain name.
        domain: Option<String>,
        /// Mapped library switch cell names.
        lib_cells: Vec<String>,
        /// Optional switch port mapping pairs.
        port_map: Vec<(String, String)>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred CPF `create_global_connection` binding a supply net to pins.
    GlobalConnection {
        /// Supply net name.
        net: String,
        /// Pin names or patterns.
        pins: Vec<String>,
        /// Optional target power domain.
        domain: Option<String>,
        /// Optional target instance patterns.
        instances: Vec<String>,
        /// Enclosing scope path.
        scope: String,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred CPF `update_isolation_rules` refinement.
    UpdateCpfIso {
        /// Target isolation rule names.
        names: Vec<String>,
        /// Enclosing scope path.
        scope: String,
        /// Hierarchy separator active when the command ran.
        #[serde(default = "default_hier_sep")]
        sep: char,
        /// Placement location override.
        location: Option<StrategyLocation>,
        /// Mapped library cell names.
        lib_cells: Vec<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred CPF `update_level_shifter_rules` refinement.
    UpdateCpfLs {
        /// Target level-shifter rule names.
        names: Vec<String>,
        /// Enclosing scope path.
        scope: String,
        /// Hierarchy separator active when the command ran.
        #[serde(default = "default_hier_sep")]
        sep: char,
        /// Placement location override.
        location: Option<StrategyLocation>,
        /// Mapped library cell names.
        lib_cells: Vec<String>,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred CPF `update_state_retention_rules` refinement.
    UpdateCpfRet {
        /// Target retention rule names.
        names: Vec<String>,
        /// Enclosing scope path.
        scope: String,
        /// Hierarchy separator active when the command ran.
        #[serde(default = "default_hier_sep")]
        sep: char,
        /// Mapped library cell names.
        lib_cells: Vec<String>,
        /// Whether secondary supply powers retention outputs.
        use_secondary_for_output: bool,
        /// Source location.
        loc: Option<UpfLoc>,
    },
    /// Deferred CPF equivalent power/ground net declaration.
    CpfEquivalentNets {
        /// Target power domain name.
        domain: String,
        /// Enclosing scope path.
        scope: String,
        /// True for ground nets, false for power nets.
        is_ground: bool,
        /// Equivalent net names.
        nets: Vec<String>,
        /// True if equivalence is functional only.
        function_only: bool,
        /// Source location.
        loc: Option<UpfLoc>,
    },
}

fn default_hier_sep() -> char {
    '/'
}
