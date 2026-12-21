//! Voltage specifications (integer microvolts), simulation states, UPF versions, and PST tables.

use serde::{Deserialize, Serialize};

use super::diag::UpfLoc;
use super::path::split_tcl_list;
use super::{PstId, UV_PER_VOLT};

/// Voltage specification stored in exact integer microvolts (`i64`) to avoid
/// IEEE-754 floating-point drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VoltageSpec {
    /// Powered off (`OFF`).
    Off,
    /// Single nominal voltage in microvolts (`1 V = 1_000_000 uV`).
    Nominal(i64),
    /// Inclusive `[min_uv, max_uv]` voltage range in microvolts.
    Range(i64, i64),
    /// Declared with `PARTIAL_ON` without bounds or `UNDETERMINED`.
    Undetermined,
}

impl VoltageSpec {
    /// Returns inclusive `(min_uv, max_uv)` if energized with known voltage bounds.
    pub fn bounds_uv(self) -> Option<(i64, i64)> {
        match self {
            Self::Nominal(v) => Some((v, v)),
            Self::Range(lo, hi) => Some((lo.min(hi), lo.max(hi))),
            Self::Off | Self::Undetermined => None,
        }
    }

    /// Returns true when the supply specification is `Off`.
    pub fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    /// Returns true when the supply is powered on with known nominal or range bounds.
    pub fn is_on_known(self) -> bool {
        matches!(self, Self::Nominal(_) | Self::Range(_, _))
    }

    /// Converts an `f64` voltage in Volts to rounded microvolts.
    pub fn from_volts_f64(v: f64) -> Result<i64, String> {
        if !v.is_finite() {
            return Err(format!("non-finite voltage: {v}"));
        }
        Ok((v * (UV_PER_VOLT as f64)).round() as i64)
    }

    /// Exact decimal parser without `f64` precision drift.
    ///
    /// Accepts `"OFF"`, `"off"`, `"UNDETERMINED"`, `"0.9"`, `"0.90"`, `"0.9V"`,
    /// `"900mV"`, `"900000uV"`, `"{0.8 1.0}"`, `"{0.8, 1.0}"`, `"0.8:1.0"`,
    /// `"{FULL_ON 0.90}"`, `"{PARTIAL_ON 0.7 0.8}"`, etc.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = strip_outer_braces(raw.trim());
        if trimmed.is_empty() {
            return Err("empty voltage specification".to_string());
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper == "OFF" {
            return Ok(Self::Off);
        }
        if upper == "UNDETERMINED" || upper == "PARTIAL_ON" {
            return Ok(Self::Undetermined);
        }

        // Handle FULL_ON / PARTIAL_ON prefix if present.
        let tokens = split_tcl_list(trimmed);
        if let Some(first) = tokens.first() {
            let kw = first.to_ascii_uppercase();
            if kw == "OFF" && tokens.len() == 1 {
                return Ok(Self::Off);
            }
            if kw == "UNDETERMINED" && tokens.len() == 1 {
                return Ok(Self::Undetermined);
            }
            if kw == "FULL_ON" {
                let scalars = collect_voltage_scalars(&tokens[1..]);
                return match scalars.len() {
                    1 => Ok(Self::Nominal(parse_uv_scalar(&scalars[0])?)),
                    2 => {
                        let a = parse_uv_scalar(&scalars[0])?;
                        let b = parse_uv_scalar(&scalars[1])?;
                        Ok(Self::Range(a.min(b), a.max(b)))
                    }
                    _ => Err(format!("invalid FULL_ON voltage spec `{raw}`")),
                };
            }
            if kw == "PARTIAL_ON" {
                let scalars = collect_voltage_scalars(&tokens[1..]);
                return match scalars.len() {
                    0 => Ok(Self::Undetermined),
                    1 => Ok(Self::Nominal(parse_uv_scalar(&scalars[0])?)),
                    2 => {
                        let a = parse_uv_scalar(&scalars[0])?;
                        let b = parse_uv_scalar(&scalars[1])?;
                        Ok(Self::Range(a.min(b), a.max(b)))
                    }
                    _ => Err(format!("invalid PARTIAL_ON voltage spec `{raw}`")),
                };
            }
        }

        // Check colon range `0.8:1.0`.
        if let Some((lhs, rhs)) = trimmed.split_once(':') {
            let a = parse_uv_scalar(lhs)?;
            let b = parse_uv_scalar(rhs)?;
            return Ok(Self::Range(a.min(b), a.max(b)));
        }

        // Check comma or space separated 2-element range `0.8, 1.0` or `0.8 1.0`.
        let cleaned = trimmed.replace(',', " ");
        let parts: Vec<&str> = cleaned.split_whitespace().collect();
        match parts.len() {
            1 => Ok(Self::Nominal(parse_uv_scalar(parts[0])?)),
            2 => {
                let a = parse_uv_scalar(parts[0])?;
                let b = parse_uv_scalar(parts[1])?;
                Ok(Self::Range(a.min(b), a.max(b)))
            }
            _ => Err(format!("invalid voltage specification `{raw}`")),
        }
    }
}

fn collect_voltage_scalars(tokens: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for tok in tokens {
        let inner = strip_outer_braces(tok);
        for sub in split_tcl_list(inner) {
            let cleaned = strip_outer_braces(&sub).replace(',', " ");
            for part in cleaned.split_whitespace() {
                if part.contains(':') {
                    for piece in part.split(':') {
                        out.push(piece.to_string());
                    }
                } else {
                    out.push(part.to_string());
                }
            }
        }
    }
    out
}

/// Strips a single balanced pair of outer `{...}` braces if they enclose the whole string.
pub fn strip_outer_braces(s: &str) -> &str {
    let mut cur = s.trim();
    while cur.starts_with('{') && cur.ends_with('}') && cur.len() >= 2 {
        let inner = &cur[1..cur.len() - 1];
        let mut depth = 0i32;
        let mut balanced = true;
        let mut escaped = false;
        for ch in inner.chars() {
            if escaped {
                escaped = false;
                continue;
            }
            match ch {
                '\\' => escaped = true,
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth < 0 {
                        balanced = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if balanced && depth == 0 {
            cur = inner.trim();
        } else {
            break;
        }
    }
    cur
}

/// Parses a single scalar voltage string into exact integer microvolts (`i64`).
pub fn parse_uv_scalar(raw: &str) -> Result<i64, String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return Err("empty voltage scalar".to_string());
    }

    let neg = if let Some(rest) = s.strip_prefix('-') {
        s = rest.trim_start();
        true
    } else if let Some(rest) = s.strip_prefix('+') {
        s = rest.trim_start();
        false
    } else {
        false
    };

    let lower = s.to_ascii_lowercase();
    let (num_str, dec_places, scale): (&str, usize, i128) = if lower.ends_with("uv") {
        (&s[..s.len() - 2], 0, 1)
    } else if lower.ends_with("mv") {
        (&s[..s.len() - 2], 3, 1_000)
    } else if lower.ends_with('v') {
        (&s[..s.len() - 1], 6, 1_000_000)
    } else {
        (s, 6, 1_000_000)
    };

    let num_str = num_str.trim();
    if num_str.is_empty() {
        return Err(format!("invalid voltage `{raw}`"));
    }

    let (int_part, frac_part) = match num_str.split_once('.') {
        Some((i, f)) => (i, f),
        None => (num_str, ""),
    };

    if (int_part.is_empty() && frac_part.is_empty())
        || !int_part.chars().all(|c| c.is_ascii_digit())
        || !frac_part.chars().all(|c| c.is_ascii_digit())
    {
        return Err(format!("invalid voltage `{raw}`"));
    }

    let int_val: i128 = if int_part.is_empty() {
        0
    } else {
        int_part
            .parse::<i128>()
            .map_err(|_| format!("voltage overflow `{raw}`"))?
    };

    let mut frac_uv: i128 = 0;
    if dec_places > 0 && !frac_part.is_empty() {
        let bytes = frac_part.as_bytes();
        let take = bytes.len().min(dec_places);
        for &b in &bytes[..take] {
            frac_uv = frac_uv * 10 + (b - b'0') as i128;
        }
        for _ in take..dec_places {
            frac_uv *= 10;
        }
        if bytes.len() > dec_places && bytes[dec_places] >= b'5' {
            frac_uv += 1;
        }
    } else if dec_places == 0 && !frac_part.is_empty() && frac_part.as_bytes()[0] >= b'5' {
        frac_uv = 1;
    }

    let mag = int_val
        .checked_mul(scale)
        .and_then(|v| v.checked_add(frac_uv))
        .ok_or_else(|| format!("voltage overflow `{raw}`"))?;
    let signed = if neg { -mag } else { mag };
    i64::try_from(signed).map_err(|_| format!("voltage out of i64 microvolt range `{raw}`"))
}

/// IEEE 1801-2018/2024 supply simulation state semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SimState {
    /// Normal operational state (`NORMAL`).
    Normal,
    /// Corrupts both combinational and sequential logic (`CORRUPT`).
    Corrupt,
    /// Corrupts logic when input activity occurs (`CORRUPT_ON_ACTIVITY`).
    CorruptOnActivity,
    /// Corrupts sequential state on supply transition (`CORRUPT_STATE_ON_CHANGE`).
    CorruptStateOnChange,
    /// Corrupts sequential state upon clock/input activity (`CORRUPT_STATE_ON_ACTIVITY`).
    CorruptStateOnActivity,
    /// Any non-normal operating state (`NOT_NORMAL`).
    NotNormal,
    /// Fully powered-off state (`OFF`).
    Off,
}

impl SimState {
    /// Parses a UPF `-simstate` token.
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_uppercase().as_str() {
            "NORMAL" => Ok(Self::Normal),
            "CORRUPT" => Ok(Self::Corrupt),
            "CORRUPT_ON_ACTIVITY" => Ok(Self::CorruptOnActivity),
            "CORRUPT_STATE_ON_CHANGE" => Ok(Self::CorruptStateOnChange),
            "CORRUPT_STATE_ON_ACTIVITY" => Ok(Self::CorruptStateOnActivity),
            "NOT_NORMAL" => Ok(Self::NotNormal),
            "OFF" => Ok(Self::Off),
            _ => Err(format!("invalid UPF simstate `{s}`")),
        }
    }

    /// Returns true if `self` is [`SimState::Normal`].
    pub fn is_normal(self) -> bool {
        matches!(self, Self::Normal)
    }

    /// True if combinational logic / outputs driven by this supply corrupt.
    pub fn corrupts_combinational(self) -> bool {
        matches!(
            self,
            Self::Corrupt | Self::CorruptOnActivity | Self::NotNormal | Self::Off
        )
    }

    /// True if sequential elements powered by this supply can lose state.
    pub fn corrupts_sequential(self) -> bool {
        !self.is_normal()
    }
}

/// Declared IEEE 1801 UPF or Cadence CPF specification version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UpfVersion {
    /// UPF 1.0 (`1801-2009_1.0`).
    V1_0,
    /// UPF 2.0 (`1801-2009`).
    V2_0,
    /// UPF 2.1 (`1801-2013`).
    V2_1,
    /// UPF 3.0 (`1801-2015`).
    V3_0,
    /// UPF 3.1 (`1801-2018`).
    V3_1,
    /// UPF 4.0 (`1801-2024`).
    V4_0,
    /// Cadence CPF 1.1 (`1.0`/`1.1`).
    Cpf1_1,
    /// Cadence CPF 2.0.
    Cpf2_0,
}

impl UpfVersion {
    /// Parses a UPF `upf_version` string.
    pub fn parse_upf(s: &str) -> Result<Self, String> {
        match s.trim() {
            "1.0" | "1801-2009_1.0" => Ok(Self::V1_0),
            "2.0" | "1801-2009" => Ok(Self::V2_0),
            "2.1" | "1801-2013" => Ok(Self::V2_1),
            "3.0" | "1801-2015" => Ok(Self::V3_0),
            "3.1" | "1801-2018" => Ok(Self::V3_1),
            "4.0" | "1801-2024" => Ok(Self::V4_0),
            _ => Err(format!("unsupported UPF version `{s}`")),
        }
    }

    /// Parses a CPF `set_cpf_version` string.
    pub fn parse_cpf(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "1.0" | "1.1" | "cpf1.0" | "cpf1.1" | "cpf-1.0" | "cpf-1.1" => Ok(Self::Cpf1_1),
            "2.0" | "cpf2.0" | "cpf-2.0" => Ok(Self::Cpf2_0),
            _ => Err(format!("unsupported CPF version `{s}`")),
        }
    }

    /// Returns true if this version is a CPF dialect (`Cpf1_1` or `Cpf2_0`).
    pub fn is_cpf(self) -> bool {
        matches!(self, Self::Cpf1_1 | Self::Cpf2_0)
    }

    /// Returns the canonical version string (e.g. `"2.1"`, `"cpf-2.0"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1_0 => "1.0",
            Self::V2_0 => "2.0",
            Self::V2_1 => "2.1",
            Self::V3_0 => "3.0",
            Self::V3_1 => "3.1",
            Self::V4_0 => "4.0",
            Self::Cpf1_1 => "cpf-1.1",
            Self::Cpf2_0 => "cpf-2.0",
        }
    }
}

/// Voltage/power state of a single supply-set rail function inside a [`PowerStateDef`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupplyRailState {
    /// Supply function name (e.g. `power`, `ground`, `nwell`).
    pub function: String,
    /// True if this rail is off in the enclosing state.
    pub is_off: bool,
    /// Voltage specification for this rail.
    pub voltage: VoltageSpec,
}

/// Named power state attached to a supply set or power domain (`add_power_state`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerStateDef {
    /// Target supply set or power domain name.
    pub target: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Power state name.
    pub state_name: String,
    /// Simulation corruption semantics (`-simstate`), if declared.
    pub simstate: Option<SimState>,
    /// Raw `-supply_expr` string, if provided.
    pub supply_expr: Option<String>,
    /// Raw `-logic_expr` control predicate, if provided.
    pub logic_expr: Option<String>,
    /// Parsed per-rail voltage states derived from `supply_expr`.
    pub rail_states: Vec<SupplyRailState>,
    /// True if marked `-illegal`.
    pub illegal: bool,
    /// Explicit illegality override from `-update` commands (`Some(false)` clears `-illegal`).
    #[serde(default)]
    pub illegal_override: Option<bool>,
    /// True if `-complete` was specified.
    pub complete: bool,
    /// True if declared with `-update`.
    pub update: bool,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}

/// Forbidden combination of supply-set states (e.g. from `-illegal` PST rows or CPF modes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IllegalStateCombination {
    /// Mode or rule name identifying the illegal combination.
    pub mode_name: String,
    /// Scope where the combination applies.
    pub scope: String,
    /// Original scope where the command was evaluated.
    #[serde(default)]
    pub source_scope: String,
    /// Enclosing design top name, if any.
    #[serde(default)]
    pub design_top: Option<String>,
    /// Pairs of `(supply_set_name, state_name)` that must not hold simultaneously.
    pub domain_states: Vec<(String, String)>,
    /// Optional logic condition under which the combination is illegal.
    pub logic_expr: Option<String>,
    /// Fallback logic expression used when `logic_expr` is absent.
    pub fallback_logic_expr: Option<String>,
    /// Source location of the declaration.
    pub loc: Option<UpfLoc>,
}

/// One row of a UPF 1.0/2.0 Power State Table (`add_pst_state`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PstRow {
    /// Row / system power mode name.
    pub state_name: String,
    /// Aligned 1:1 with `PstTable::supplies`. `"*"` denotes wildcard (from heterogeneous CPF modes).
    pub states: Vec<String>,
    /// Optional logic condition gating this PST row.
    #[serde(default)]
    pub logic_expr: Option<String>,
    /// Scope of the PST row.
    #[serde(default)]
    pub scope: String,
    /// Original source scope for logic expression signal qualification.
    #[serde(default)]
    pub source_scope: Option<String>,
    /// Source location of the command.
    pub loc: Option<UpfLoc>,
}

/// UPF Power State Table (`create_pst` + `add_pst_state` rows).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PstTable {
    /// Unique identifier within [`super::PowerIntent::pst_tables`].
    pub id: PstId,
    /// Scope-qualified PST name.
    pub name: String,
    /// Enclosing UPF scope path.
    pub scope: String,
    /// Ordered column supply net/port/set names (`-supplies`).
    pub supplies: Vec<String>,
    /// Legal state combinations (`add_pst_state` rows).
    pub rows: Vec<PstRow>,
    /// Source location of `create_pst`.
    pub loc: Option<UpfLoc>,
}

#[cfg(test)]
mod tests {
    use super::UpfVersion;

    #[test]
    fn parse_cpf_accepts_prefixed_and_bare_versions() {
        for s in ["1.0", "1.1", "cpf1.0", "cpf1.1", "CPF1.1", "cpf-1.1"] {
            assert_eq!(UpfVersion::parse_cpf(s), Ok(UpfVersion::Cpf1_1), "{s}");
        }
        for s in ["2.0", "cpf2.0", "CPF2.0", "cpf-2.0"] {
            assert_eq!(UpfVersion::parse_cpf(s), Ok(UpfVersion::Cpf2_0), "{s}");
        }
        assert!(UpfVersion::parse_cpf("3.0").is_err());
    }
}
