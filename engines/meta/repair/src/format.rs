//! Path-keyed invariant serialization (`svinv/v1`) immune to AIG latch renumbering.

use informal_aig::{is_neg, var, Aig};
use informal_bmc::ic3::Cube;
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

/// Canonical schema tag for path-keyed invariant files (`*.svinv.json`).
pub const SVINV_SCHEMA_V1: &str = "svinv/v1";

/// Errors returned when loading, parsing, or writing an [`SvInvariant`].
#[derive(Debug, Error)]
pub enum SvInvError {
    /// Reading or writing the invariant file failed.
    #[error("failed to read/write svinv file {path}: {source}")]
    Io {
        /// Path of the invariant file that failed I/O.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// Serializing or deserializing the JSON payload failed.
    #[error("failed to parse svinv JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// The file declared an unrecognized schema tag.
    #[error("unsupported svinv schema `{0}` (expected `{SVINV_SCHEMA_V1}`)")]
    UnsupportedSchema(String),
}

/// One literal in a blocked-state cube keyed by canonical hierarchical signal name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PathLit {
    /// Canonical hierarchical signal name (e.g. `top.u_fifo.s0` or `top.cnt[2]`).
    pub signal: String,
    /// True when the literal is negated (`!signal`).
    pub negated: bool,
}

/// One blocked-state cube (`!(l_1 & l_2 & ...)` is the inductive clause).
pub type PathCube = Vec<PathLit>;

/// Persistent path-keyed inductive invariant for one design/property revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvInvariant {
    /// Format version tag (must equal [`SVINV_SCHEMA_V1`]).
    pub schema: String,
    /// Top-level module or design name.
    pub top: String,
    /// Property identifier proved by this invariant.
    pub property: String,
    /// Optional VCS commit hash from which the invariant was captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Blocked-state cubes whose negations form the inductive invariant.
    pub cubes: Vec<PathCube>,
    /// Number of input cubes skipped because a latch had no canonical signal name.
    #[serde(default)]
    pub unnamed_skipped: usize,
}

impl SvInvariant {
    /// Deserialize an [`SvInvariant`] from JSON and validate its schema version tag.
    pub fn from_json(text: &str) -> Result<Self, SvInvError> {
        let inv: Self = serde_json::from_str(text)?;
        if inv.schema != SVINV_SCHEMA_V1 {
            return Err(SvInvError::UnsupportedSchema(inv.schema));
        }
        Ok(inv)
    }

    /// Serialize this invariant to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, SvInvError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Read and parse an [`SvInvariant`] from `path`.
    pub fn load_file(path: &Path) -> Result<Self, SvInvError> {
        let text = std::fs::read_to_string(path).map_err(|source| SvInvError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_json(&text)
    }

    /// Write this invariant as pretty-printed JSON to `path`.
    pub fn save_file(&self, path: &Path) -> Result<(), SvInvError> {
        let json = self.to_json_pretty()?;
        std::fs::write(path, json).map_err(|source| SvInvError::Io {
            path: path.display().to_string(),
            source,
        })
    }
}

/// Capture proved IC3 blocked-state `cubes` from `g` using canonical names in `g.names`.
///
/// Any cube referencing an unnamed internal latch is skipped and counted in
/// `SvInvariant::unnamed_skipped`.
pub fn capture_from_aig(
    top: impl Into<String>,
    property: impl Into<String>,
    commit: Option<String>,
    g: &Aig,
    cubes: &[Cube],
) -> SvInvariant {
    let mut out_cubes = Vec::with_capacity(cubes.len());
    let mut unnamed_skipped = 0usize;

    for cube in cubes {
        let mut mapped = Vec::with_capacity(cube.len());
        let mut ok = true;
        for &lit in cube {
            let v = var(lit);
            if let Some(name) = g.names.get(&v) {
                mapped.push(PathLit {
                    signal: name.clone(),
                    negated: is_neg(lit),
                });
            } else {
                ok = false;
                break;
            }
        }
        if ok && !mapped.is_empty() {
            mapped.sort();
            out_cubes.push(mapped);
        } else {
            unnamed_skipped += 1;
        }
    }

    out_cubes.sort();
    out_cubes.dedup();
    SvInvariant {
        schema: SVINV_SCHEMA_V1.to_string(),
        top: top.into(),
        property: property.into(),
        commit,
        cubes: out_cubes,
        unnamed_skipped,
    }
}
