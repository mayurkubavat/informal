//! Liberty (`.lib`) low-power cell, pin, and PG-pin data model.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Liberty `type` group describing a multi-bit bus declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BusType {
    /// Declared bus type name.
    pub name: String,
    /// Total bit width of the bus.
    pub bit_width: u32,
    /// Starting bit index (`bit_from`).
    pub bit_from: i32,
    /// Ending bit index (`bit_to`).
    pub bit_to: i32,
    /// True when bit indices descend from `bit_from` down to `bit_to`.
    pub downto: bool,
}

/// Liberty `pg_type` classification for a power/ground/bias pin.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgType {
    /// Primary power supply pin (`primary_power`).
    PrimaryPower,
    /// Primary ground supply pin (`primary_ground`).
    PrimaryGround,
    /// Backup / always-on power supply pin (`backup_power`).
    BackupPower,
    /// Backup ground supply pin (`backup_ground`).
    BackupGround,
    /// Switched or internally generated power pin (`internal_power`).
    InternalPower,
    /// Switched or internally generated ground pin (`internal_ground`).
    InternalGround,
    /// P-well body bias pin (`pwell`).
    Pwell,
    /// N-well body bias pin (`nwell`).
    Nwell,
    /// Deep N-well bias pin (`deepnwell` / `deep_nwell`).
    DeepNwell,
    /// Deep P-well bias pin (`deeppwell` / `deep_pwell`).
    DeepPwell,
    /// Any other vendor-specific `pg_type` value.
    Other(String),
}

impl PgType {
    /// Parses a Liberty `pg_type` attribute string.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "primary_power" => Self::PrimaryPower,
            "primary_ground" => Self::PrimaryGround,
            "backup_power" => Self::BackupPower,
            "backup_ground" => Self::BackupGround,
            "internal_power" => Self::InternalPower,
            "internal_ground" => Self::InternalGround,
            "pwell" => Self::Pwell,
            "nwell" => Self::Nwell,
            "deepnwell" | "deep_nwell" => Self::DeepNwell,
            "deeppwell" | "deep_pwell" => Self::DeepPwell,
            other => Self::Other(other.to_string()),
        }
    }

    /// Returns true if this PG type represents a power supply rail.
    pub fn is_power(&self) -> bool {
        matches!(
            self,
            Self::PrimaryPower | Self::BackupPower | Self::InternalPower
        )
    }

    /// Returns true if this PG type represents a ground return rail.
    pub fn is_ground(&self) -> bool {
        matches!(
            self,
            Self::PrimaryGround | Self::BackupGround | Self::InternalGround
        )
    }

    /// Returns true if this PG type represents a well/body bias rail.
    pub fn is_bias(&self) -> bool {
        matches!(
            self,
            Self::Pwell | Self::Nwell | Self::DeepNwell | Self::DeepPwell
        )
    }
}

/// Signal pin direction from a Liberty `direction` attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinDir {
    /// Input pin.
    Input,
    /// Output pin.
    Output,
    /// Bidirectional pin.
    Inout,
    /// Internal or unspecified pin direction.
    Internal,
}

impl PinDir {
    /// Parses a Liberty `direction` attribute value.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "input" => Self::Input,
            "output" => Self::Output,
            "inout" => Self::Inout,
            _ => Self::Internal,
        }
    }
}

/// Supported voltage translation direction of a Liberty level shifter cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelShifterType {
    /// High-to-low voltage level shifter (`HL`).
    Hl,
    /// Low-to-high voltage level shifter (`LH`).
    Lh,
    /// Bidirectional / dual-direction level shifter (`HL_LH`).
    HlLh,
}

impl LevelShifterType {
    /// Parses a Liberty `level_shifter_type` attribute value.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "HL" | "HIGH_TO_LOW" => Some(Self::Hl),
            "LH" | "LOW_TO_HIGH" => Some(Self::Lh),
            "HL_LH" | "BOTH" => Some(Self::HlLh),
            _ => None,
        }
    }
}

/// Clamping behavior of an isolation cell when its isolation enable is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IsoClampKind {
    /// Clamps output to logic `0`.
    Zero,
    /// Clamps output to logic `1`.
    One,
    /// Holds the previous output value via an internal latch.
    Latch,
}

/// Role of a retention control pin (`retention_pin` complex attribute).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetentionPinKind {
    /// State-save control pin.
    Save,
    /// State-restore control pin.
    Restore,
    /// Combined save/restore control pin.
    SaveRestore,
    /// Any other vendor-specific retention pin role.
    Other(String),
}

impl RetentionPinKind {
    /// Parses the first argument of a Liberty `retention_pin(...)` attribute.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "save" => Self::Save,
            "restore" => Self::Restore,
            "save_restore" | "both" => Self::SaveRestore,
            other => Self::Other(other.to_string()),
        }
    }
}

/// Power, ground, or well-bias pin definition (`pg_pin` group).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PgPinDef {
    /// PG pin name.
    pub name: String,
    /// Power/ground/bias classification.
    pub pg_type: PgType,
    /// Referenced `voltage_map` entry name, if specified.
    pub voltage_name: Option<String>,
    /// Resolved nominal voltage in volts from `voltage_map`, if known.
    pub nominal_voltage: Option<f64>,
    /// Power switch control boolean expression (`switch_function`).
    pub switch_function: Option<String>,
    /// Derived PG pin boolean expression (`pg_function`).
    pub pg_function: Option<String>,
    /// Whether `std_cell_main_rail : true` is declared on this pin.
    pub std_cell_main_rail: bool,
}

/// Signal pin or bus definition (`pin`, `bus`, or `bundle` group).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalPinDef {
    /// Pin or bus name.
    pub name: String,
    /// True if declared via `bus` or `bundle` rather than scalar `pin`.
    pub is_bus: bool,
    /// Bit width of the pin (1 for scalar pins).
    pub width: u32,
    /// Pin signal direction.
    pub direction: PinDir,
    /// Output boolean logic expression (`function`), if any.
    pub function: Option<String>,
    /// Related power rail pin name (`related_power_pin`).
    pub related_power_pin: Option<String>,
    /// Related ground rail pin name (`related_ground_pin`).
    pub related_ground_pin: Option<String>,
    /// Related well-bias rail pin name (`related_bias_pin`).
    pub related_bias_pin: Option<String>,
    /// Output behavior when powered down (`power_down_function`).
    pub power_down_function: Option<String>,
    /// Whether this pin is marked `clock : true`.
    pub is_clock: bool,
    /// Whether this pin is marked `always_on : true`.
    pub is_always_on: bool,
    /// Whether this pin is marked `isolation_cell_data_pin : true`.
    pub is_iso_data_pin: bool,
    /// Whether this pin is marked `isolation_cell_enable_pin : true`.
    pub is_iso_enable_pin: bool,
    /// Whether this pin is marked `level_shifter_data_pin : true`.
    pub is_ls_data_pin: bool,
    /// Whether this pin is marked `level_shifter_enable_pin : true`.
    pub is_ls_enable_pin: bool,
    /// Whether this pin is marked `switch_pin : true`.
    pub is_switch_pin: bool,
    /// Retention pin role and optional active sense from `retention_pin(...)`.
    pub retention_pin: Option<(RetentionPinKind, Option<String>)>,
}

impl Default for SignalPinDef {
    fn default() -> Self {
        Self {
            name: String::new(),
            is_bus: false,
            width: 1,
            direction: PinDir::Input,
            function: None,
            related_power_pin: None,
            related_ground_pin: None,
            related_bias_pin: None,
            power_down_function: None,
            is_clock: false,
            is_always_on: false,
            is_iso_data_pin: false,
            is_iso_enable_pin: false,
            is_ls_data_pin: false,
            is_ls_enable_pin: false,
            is_switch_pin: false,
            retention_pin: None,
        }
    }
}

/// Parsed low-power metadata for a single Liberty `cell` group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LibertyCell {
    /// Cell name.
    pub name: String,
    /// Enclosing Liberty `library` name.
    pub library: String,
    /// Whether `is_isolation_cell : true` was declared.
    pub is_isolation_cell: bool,
    /// Isolation enable expression (`isolation_enable_condition`), if specified.
    pub isolation_enable_condition: Option<String>,
    /// Whether `is_level_shifter : true` was declared.
    pub is_level_shifter: bool,
    /// Level shifter translation direction (`level_shifter_type`), if specified.
    pub level_shifter_type: Option<LevelShifterType>,
    /// Valid placement domain (`valid_location`), if specified.
    pub valid_location: Option<String>,
    /// Supported input voltage range `(min, max)` in volts.
    pub input_voltage_range: Option<(f64, f64)>,
    /// Supported output voltage range `(min, max)` in volts.
    pub output_voltage_range: Option<(f64, f64)>,
    /// Whether the cell is marked always-on (`always_on` / `is_always_on_cell`).
    pub is_always_on: bool,
    /// Retention cell class/tag (`retention_cell`), if declared.
    pub retention_cell: Option<String>,
    /// Power switch cell type (`switch_cell_type`), if declared.
    pub switch_cell_type: Option<String>,
    /// Whether the cell is a macro or memory (`is_macro_cell` / `memory`).
    pub is_macro_cell: bool,
    /// Whether the cell contains an `ff` or `ff_bank` sequential group.
    pub has_ff: bool,
    /// Whether the cell contains a `latch` or `latch_bank` sequential group.
    pub has_latch: bool,
    /// Power, ground, and bias pins declared in this cell.
    pub pg_pins: Vec<PgPinDef>,
    /// Signal pins and buses declared in this cell.
    pub pins: Vec<SignalPinDef>,
}

impl LibertyCell {
    /// Returns true if this cell is a state-retention cell.
    pub fn is_retention(&self) -> bool {
        self.retention_cell.is_some() || self.pins.iter().any(|p| p.retention_pin.is_some())
    }

    /// Returns true if this cell acts as a power switch.
    pub fn is_power_switch(&self) -> bool {
        self.switch_cell_type.is_some()
            || self.pins.iter().any(|p| p.is_switch_pin)
            || self.pg_pins.iter().any(|p| p.switch_function.is_some())
    }

    /// Returns true if this cell holds sequential state (FF, latch, or retention).
    pub fn is_sequential(&self) -> bool {
        self.has_ff || self.has_latch || self.is_retention()
    }

    /// Returns true if this cell is a combined enable-level-shifter (isolation + level shifter).
    pub fn is_els(&self) -> bool {
        self.is_isolation_cell && self.is_level_shifter
    }

    /// Looks up a signal pin by name.
    pub fn pin(&self, name: &str) -> Option<&SignalPinDef> {
        self.pins.iter().find(|p| p.name == name)
    }

    /// Looks up a PG pin by name.
    pub fn pg_pin(&self, name: &str) -> Option<&PgPinDef> {
        self.pg_pins.iter().find(|p| p.name == name)
    }

    /// Returns the isolation enable pin, if one is marked on the cell.
    pub fn iso_enable_pin(&self) -> Option<&SignalPinDef> {
        self.pins.iter().find(|p| p.is_iso_enable_pin)
    }

    /// Returns the isolation data pin, if one is marked on the cell.
    pub fn iso_data_pin(&self) -> Option<&SignalPinDef> {
        self.pins.iter().find(|p| p.is_iso_data_pin)
    }

    /// Returns the level shifter data pin, if one is marked on the cell.
    pub fn ls_data_pin(&self) -> Option<&SignalPinDef> {
        self.pins.iter().find(|p| p.is_ls_data_pin)
    }

    /// Returns `Some(true)` if isolation enable is active-high, `Some(false)` if active-low.
    pub fn iso_enable_active_high(&self) -> Option<bool> {
        if let Some(cond) = self.isolation_enable_condition.as_deref() {
            let trimmed = cond.trim();
            if trimmed.starts_with('!') || trimmed.starts_with('~') {
                return Some(false);
            }
            if !trimmed.is_empty() {
                return Some(true);
            }
        }
        if self.is_isolation_cell {
            return Some(true);
        }
        None
    }

    /// Infers the clamp value (`0`, `1`, or `latch`) of an isolation cell from its
    /// output pin `function` expression and `isolation_enable_condition`.
    pub fn iso_clamp_kind(&self) -> Option<IsoClampKind> {
        if !self.is_isolation_cell {
            return None;
        }
        if self.has_latch {
            return Some(IsoClampKind::Latch);
        }
        let active_high = self.iso_enable_active_high().unwrap_or(true);
        let en_name = self.iso_enable_pin().map(|p| p.name.as_str()).or_else(|| {
            self.isolation_enable_condition
                .as_deref()
                .map(|c| c.trim().trim_start_matches(['!', '~']).trim())
        })?;
        let data_name = self
            .iso_data_pin()
            .map(|p| p.name.as_str())
            .or_else(|| {
                self.pins
                    .iter()
                    .find(|p| p.direction == PinDir::Input && p.name != en_name)
                    .map(|p| p.name.as_str())
            })
            .unwrap_or("A");
        let out_fn = self
            .pins
            .iter()
            .find(|p| p.direction == PinDir::Output)
            .and_then(|p| p.function.as_deref())?;

        let mut env0 = HashMap::new();
        env0.insert(en_name, active_high);
        env0.insert(data_name, false);
        let mut env1 = HashMap::new();
        env1.insert(en_name, active_high);
        env1.insert(data_name, true);

        let v0 = eval_lib_bool(out_fn, &env0)?;
        let v1 = eval_lib_bool(out_fn, &env1)?;
        match (v0, v1) {
            (false, false) => Some(IsoClampKind::Zero),
            (true, true) => Some(IsoClampKind::One),
            _ => None,
        }
    }
}

/// Evaluates a simple Liberty boolean `function` / `switch_function` expression
/// supporting `!`/`~`/`'` (NOT), `&`/`*`/juxtaposition (AND), `|`/`+` (OR), `^` (XOR),
/// parentheses, `0`/`1`, and pin identifiers.
pub fn eval_lib_bool(expr: &str, env: &HashMap<&str, bool>) -> Option<bool> {
    let mut p = BoolEvalParser::new(expr, env);
    let val = p.parse_or()?;
    p.skip_ws();
    if p.pos == p.bytes.len() {
        Some(val)
    } else {
        None
    }
}

struct BoolEvalParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    env: &'a HashMap<&'a str, bool>,
}

impl<'a> BoolEvalParser<'a> {
    fn new(src: &'a str, env: &'a HashMap<&'a str, bool>) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            env,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_or(&mut self) -> Option<bool> {
        let mut lhs = self.parse_xor()?;
        loop {
            self.skip_ws();
            if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'|' | b'+') {
                let first = self.bytes[self.pos];
                self.pos += 1;
                if first == b'|' && self.pos < self.bytes.len() && self.bytes[self.pos] == b'|' {
                    self.pos += 1;
                }
                let rhs = self.parse_xor()?;
                lhs = lhs || rhs;
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_xor(&mut self) -> Option<bool> {
        let mut lhs = self.parse_and()?;
        loop {
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'^' {
                self.pos += 1;
                let rhs = self.parse_and()?;
                lhs ^= rhs;
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<bool> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'&' | b'*') {
                let first = self.bytes[self.pos];
                self.pos += 1;
                if first == b'&' && self.pos < self.bytes.len() && self.bytes[self.pos] == b'&' {
                    self.pos += 1;
                }
                let rhs = self.parse_unary()?;
                lhs = lhs && rhs;
            } else if self.pos < self.bytes.len()
                && (self.bytes[self.pos].is_ascii_alphanumeric()
                    || matches!(self.bytes[self.pos], b'_' | b'!' | b'~' | b'('))
            {
                // Implicit space-separated AND in Liberty (`A B`)
                let rhs = self.parse_unary()?;
                lhs = lhs && rhs;
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'!' | b'~') {
            self.pos += 1;
            return Some(!self.parse_unary()?);
        }
        let mut val = self.parse_atom()?;
        self.skip_ws();
        while self.pos < self.bytes.len() && self.bytes[self.pos] == b'\'' {
            self.pos += 1;
            val = !val;
            self.skip_ws();
        }
        Some(val)
    }

    fn parse_atom(&mut self) -> Option<bool> {
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return None;
        }
        if self.bytes[self.pos] == b'(' {
            self.pos += 1;
            let v = self.parse_or()?;
            self.skip_ws();
            if self.pos < self.bytes.len() && self.bytes[self.pos] == b')' {
                self.pos += 1;
                return Some(v);
            }
            return None;
        }
        let start = self.pos;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphanumeric()
                || matches!(self.bytes[self.pos], b'_' | b'[' | b']'))
        {
            self.pos += 1;
        }
        if start == self.pos {
            return None;
        }
        let tok = &self.src[start..self.pos];
        match tok {
            "0" | "1'b0" => Some(false),
            "1" | "1'b1" => Some(true),
            _ => self.env.get(tok).copied(),
        }
    }
}

/// Merged Liberty cell database loaded across one or more `.lib` files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LibertyDb {
    /// Names of all loaded Liberty `library` blocks in load order.
    pub libraries: Vec<String>,
    /// Merged `voltage_map` entries mapping rail name to nominal voltage (V).
    pub voltage_map: HashMap<String, f64>,
    /// Merged bus `type` definitions keyed by type name.
    pub bus_types: HashMap<String, BusType>,
    /// Merged cell definitions keyed by cell name.
    pub cells: HashMap<String, LibertyCell>,
}

impl LibertyDb {
    /// Looks up a cell definition by name.
    pub fn cell(&self, name: &str) -> Option<&LibertyCell> {
        self.cells.get(name)
    }

    /// Returns true if a cell with `name` is present in this database.
    pub fn contains_cell(&self, name: &str) -> bool {
        self.cells.contains_key(name)
    }

    /// Returns the total number of loaded cells.
    pub fn cell_count(&self) -> usize {
        self.cells.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_lib_bool_rejects_mixed_or_and_operators() {
        let env: HashMap<&str, bool> = [("A", false), ("B", true)].into_iter().collect();
        assert_eq!(eval_lib_bool("A | B", &env), Some(true));
        assert_eq!(eval_lib_bool("A || B", &env), Some(true));
        assert_eq!(eval_lib_bool("A + B", &env), Some(true));
        assert_eq!(eval_lib_bool("A & B", &env), Some(false));
        assert_eq!(eval_lib_bool("A && B", &env), Some(false));
        assert_eq!(eval_lib_bool("A * B", &env), Some(false));

        assert_eq!(eval_lib_bool("A +| B", &env), None);
        assert_eq!(eval_lib_bool("A |+ B", &env), None);
        assert_eq!(eval_lib_bool("A ++ B", &env), None);
        assert_eq!(eval_lib_bool("A *& B", &env), None);
        assert_eq!(eval_lib_bool("A &* B", &env), None);
        assert_eq!(eval_lib_bool("A ** B", &env), None);
    }
}
