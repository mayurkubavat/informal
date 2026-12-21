//! Supply ports, nets, sets, and equivalence declarations.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::diag::UpfLoc;
use super::state::VoltageSpec;
use super::{SupplyNetId, SupplyPortId, SupplySetId};

/// Direction of a UPF supply port (`create_supply_port -direction`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SupplyDirection {
    /// Input supply port (`in`).
    In,
    /// Output supply port (`out`).
    Out,
    /// Bidirectional supply port (`inout`).
    InOut,
}

impl SupplyDirection {
    /// Parses a UPF `-direction` token (`in`, `out`, `inout`).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "in" => Ok(Self::In),
            "out" => Ok(Self::Out),
            "inout" => Ok(Self::InOut),
            _ => Err(format!("invalid supply direction `{s}`")),
        }
    }
}

/// Supply port declared via `create_supply_port`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplyPort {
    /// Unique identifier within [`super::PowerIntent::supply_ports`].
    pub id: SupplyPortId,
    /// Scope-qualified port name.
    pub name: String,
    /// Unqualified leaf port name.
    pub short_name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Port direction (`in`, `out`, or `inout`).
    pub direction: SupplyDirection,
    /// Associated power domain name, if specified.
    pub domain: Option<String>,
    /// Multi-driver resolution function (`-resolve`), if specified.
    pub resolve: Option<String>,
    /// Source location of the declaration.
    pub loc: Option<UpfLoc>,
}

/// Named port state added to a supply port or net via `add_port_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortStateDef {
    /// State name (e.g. `ON`, `OFF`, `HV`).
    pub state_name: String,
    /// Voltage specification or range for this state.
    pub voltage: VoltageSpec,
    /// True if this state represents a powered-off rail.
    pub is_off: bool,
    /// Source location of the `add_port_state` command.
    pub loc: Option<UpfLoc>,
}

/// Supply net declared via `create_supply_net` or CPF `create_power_nets` / `create_ground_nets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplyNet {
    /// Unique identifier within [`super::PowerIntent::supply_nets`].
    pub id: SupplyNetId,
    /// Scope-qualified net name.
    pub name: String,
    /// Unqualified leaf net name.
    pub short_name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Associated power domain name, if specified.
    pub domain: Option<String>,
    /// Multi-driver resolution function (`-resolve`), if specified.
    pub resolve: Option<String>,
    /// Whether `-reuse` was specified on the supply net declaration.
    pub reuse: bool,
    /// Supply ports connected to this net via `connect_supply_net`.
    pub connected_ports: Vec<String>,
    /// Design pins connected to this net via `connect_supply_net`.
    pub connected_pins: Vec<String>,
    /// Port/rail states attached via `add_port_state`.
    pub port_states: Vec<PortStateDef>,
    /// Nominal voltage if specified directly on the net (e.g. CPF `-voltage`).
    pub nominal_voltage: Option<VoltageSpec>,
    /// True if declared as a ground rail.
    pub is_ground: bool,
    /// True if declared as an internal/switched supply net.
    pub is_internal: bool,
    /// Source location of the declaration.
    pub loc: Option<UpfLoc>,
}

/// IEEE 1801 supply set grouping power, ground, and well-bias supply functions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplySet {
    /// Unique identifier within [`super::PowerIntent::supply_sets`].
    pub id: SupplySetId,
    /// Scope-qualified supply set name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Net mapped to the `power` function.
    pub power: Option<String>,
    /// Net mapped to the `ground` function.
    pub ground: Option<String>,
    /// Net mapped to the `pwell` body-bias function.
    pub pwell: Option<String>,
    /// Net mapped to the `nwell` body-bias function.
    pub nwell: Option<String>,
    /// Net mapped to the `deeppwell` bias function.
    pub deeppwell: Option<String>,
    /// Net mapped to the `deepnwell` bias function.
    pub deepnwell: Option<String>,
    /// Any additional named supply functions beyond the standard six.
    pub extra_functions: BTreeMap<String, String>,
    /// True if synthesized implicitly (e.g. from legacy `set_domain_supply_net`).
    pub is_implicit: bool,
    /// Optional reference ground net (`-reference_gnd`).
    pub reference_gnd: Option<String>,
    /// Source location of the declaration.
    pub loc: Option<UpfLoc>,
}

impl SupplySet {
    /// Associates a supply function name (e.g. `power`, `ground`, `nwell`) with `net`.
    pub fn set_function(&mut self, func: &str, net: String) -> Result<(), String> {
        match func.trim().to_ascii_lowercase().as_str() {
            "power" => self.power = Some(net),
            "ground" => self.ground = Some(net),
            "pwell" => self.pwell = Some(net),
            "nwell" => self.nwell = Some(net),
            "deeppwell" => self.deeppwell = Some(net),
            "deepnwell" => self.deepnwell = Some(net),
            other if !other.is_empty() => {
                self.extra_functions.insert(other.to_string(), net);
            }
            _ => return Err(format!("empty supply function `{func}`")),
        }
        Ok(())
    }

    /// Looks up the supply net name assigned to supply function `func`.
    pub fn get_function(&self, func: &str) -> Option<&str> {
        match func.trim().to_ascii_lowercase().as_str() {
            "power" => self.power.as_deref(),
            "ground" => self.ground.as_deref(),
            "pwell" => self.pwell.as_deref(),
            "nwell" => self.nwell.as_deref(),
            "deeppwell" => self.deeppwell.as_deref(),
            "deepnwell" => self.deepnwell.as_deref(),
            other => self.extra_functions.get(other).map(String::as_str),
        }
    }
}

/// Supply equivalence assertion (`set_equivalent`) between sets or nets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplyEquivalence {
    /// Equivalent supply set names (`-sets`).
    pub sets: Vec<String>,
    /// Equivalent supply net names (`-nets`).
    pub nets: Vec<String>,
    /// True if `-function_only` was specified.
    pub function_only: bool,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}
