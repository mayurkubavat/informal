//! Open RTL semantic metadata sidecar (`svmeta/v1`, RFC-000).
//!
//! Emitted alongside lowered Btor2 / AIGER models by `svlang` (`sv-netlist` ->
//! `informal-svlang`) so RTL-guided engines (`Orbit-IC3`, `Split-IC3`,
//! `DiffRepair`, `PhaseFold`, `TaintSlice`, `HotCut`, `PolySEC`) — as well as
//! external formal verification tools — can consume RTL structural hints
//! without linking the SystemVerilog front end.
//!
//! Soundness rule: `svmeta/v1` is strictly untrusted advice. Every safety or
//! liveness claim derived from it is re-checked on the un-preprocessed model.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use thiserror::Error;

/// Canonical schema version tag for `svmeta/v1` JSON sidecars.
pub const SVMETA_SCHEMA_V1: &str = "svmeta/v1";

/// Errors returned when loading, parsing, or validating an [`SvMeta`] sidecar.
#[derive(Debug, Error)]
pub enum SvMetaError {
    /// Filesystem read/write error for an `svmeta/v1` file.
    #[error("failed to read svmeta file {path}: {source}")]
    Io {
        /// Path that failed I/O.
        path: String,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },
    /// JSON serialization or deserialization failure.
    #[error("failed to parse svmeta JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Sidecar declared an unrecognized `schema` tag.
    #[error("unsupported svmeta schema `{0}` (expected `{SVMETA_SCHEMA_V1}`)")]
    UnsupportedSchema(String),
    /// Sidecar `model_sha256` did not match the model bytes being verified.
    #[error("svmeta model_sha256 mismatch: expected `{expected}`, actual `{actual}`")]
    ModelHashMismatch {
        /// Digest recorded in the sidecar.
        expected: String,
        /// Digest computed from the model bytes.
        actual: String,
    },
    /// Semantic validation error inside a parsed sidecar.
    #[error("invalid svmeta entry: {0}")]
    Invalid(String),
}

/// High-level RTL role of a lowered state or wire signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalRole {
    /// Finite-state control or narrow handshake signal.
    Control,
    /// FIFO/queue head, tail, or read/write pointer.
    Pointer,
    /// Counter or timer register.
    Counter,
    /// Wide datapath or arithmetic operand register.
    Datapath,
    /// Array-backed memory or register file.
    Memory,
    /// Clock signal.
    Clock,
    /// Reset signal.
    Reset,
    /// Unclassified signal role.
    #[default]
    Other,
}

/// Canonical mapping from a hierarchical SystemVerilog path to lowered model IDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalMeta {
    /// Canonical hierarchical SystemVerilog path (e.g. `rob_top.u_fifo.wr_ptr_q`).
    pub path: String,
    /// Word-level Btor2 state or node ID when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub btor_sid: Option<u32>,
    /// Bit-blasted AIGER latch indices (LSB-first) when present.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aig_latches: Vec<u32>,
    /// Bit width of the signal.
    pub width: u32,
    /// Classified RTL role for `Split-IC3`, `HotCut`, and `PolySEC`.
    #[serde(default)]
    pub role: SignalRole,
}

/// Structural symmetry family extracted from generate blocks or unpacked arrays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymmetryKind {
    /// Cyclic shift symmetry (e.g. circular FIFOs / ring buffers).
    Cyclic,
    /// Full permutation symmetry across unordered slots (e.g. CAMs, tag ROBs).
    Symmetric,
    /// General replicated generate-for slot group.
    GenerateSlots,
}

/// Candidate structural automorphism group $G$ over replicated RTL slots (`Orbit-IC3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymmetryGroup {
    /// Family of structural symmetry detected across slots.
    pub kind: SymmetryKind,
    /// Hierarchical scope of the replicated structure (e.g. `rob_top.entries_q`).
    pub scope: String,
    /// Number of replicated slots $N$.
    pub count: usize,
    /// Permutation generators over slot indices `0..count`.
    pub generators: Vec<Vec<usize>>,
    /// Per-slot Btor2 state IDs (optional; each inner slice has equal length).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slot_btor_sids: Vec<Vec<u32>>,
}

/// Kind of RTL-native relational predicate bridging datapath and control (`Split-IC3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelPredKind {
    /// Equality (`lhs == rhs`).
    Eq,
    /// Inequality (`lhs != rhs`).
    Neq,
    /// Unsigned strict less-than (`lhs < rhs`).
    Ult,
    /// Unsigned less-than-or-equal (`lhs <= rhs`).
    Ule,
    /// Constant-difference equality (`lhs - rhs == aux`).
    DiffEq,
}

/// One comparator/relational predicate wire linking datapath registers to control logic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationalPred {
    /// Relational comparison operator.
    pub kind: RelPredKind,
    /// Left-hand Btor2 state/node ID.
    pub lhs_sid: u32,
    /// Right-hand Btor2 state/node ID.
    pub rhs_sid: u32,
    /// Optional auxiliary Btor2 node ID (e.g. predicate output or offset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aux_sid: Option<u32>,
    /// Optional lowered AIGER literal representing the predicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aig_lit: Option<u32>,
}

/// Control-bit vs. word-datapath partition metadata (`Split-IC3`, `PolySEC`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionMeta {
    /// Btor2 state IDs classified as control logic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub control_sids: Vec<u32>,
    /// Btor2 state IDs classified as datapath or memory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub datapath_sids: Vec<u32>,
    /// Comparator predicates bridging datapath states into control logic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relational_preds: Vec<RelationalPred>,
}

/// Kind of temporal phase behavior detected on an RTL state register (`PhaseFold`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum PhaseKind {
    /// Initializes to 0 and once 1 remains 1 forever (e.g. `init_done_q`).
    Monotone0To1,
    /// Initializes to 1 and once 0 remains 0 forever (e.g. `in_boot_q`).
    Monotone1To0,
    /// Periodic phase ring / modulo-$p$ counter.
    Periodic {
        /// Counter period (must be `>= 2`).
        period: u32,
    },
}

/// Candidate phase register hint for symbolic phase splitting or period-$p$ folding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseHint {
    /// Canonical hierarchical path of the phase register.
    pub path: String,
    /// Btor2 state ID of the phase register.
    pub btor_sid: u32,
    /// Detected temporal phase behavior.
    pub kind: PhaseKind,
    /// Optional upper bound on cycles spent in the initial phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bound_hint: Option<u32>,
}

/// Static taint / X-source root metadata for selective 2-copy lowering (`TaintSlice`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaintRoots {
    /// Btor2 state IDs with no `init` (uninitialized X-sources).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub x_sources: Vec<u32>,
    /// Optional secret state IDs for information-flow taint slicing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_sids: Vec<u32>,
    /// State IDs forward-reachable from taint roots through combinational and next-state edges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reachable_latch_ids: Vec<u32>,
}

/// Top-level `svmeta/v1` RTL semantic metadata sidecar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvMeta {
    /// Schema identifier string (must equal [`SVMETA_SCHEMA_V1`]).
    pub schema: String,
    /// Top-level module name.
    pub top: String,
    /// Optional SHA-256 hex digest binding this sidecar to exact model bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_sha256: Option<String>,
    /// Per-signal path, ID, width, and role metadata.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signals: Vec<SignalMeta>,
    /// Candidate structural symmetry groups.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symmetries: Vec<SymmetryGroup>,
    /// Control vs. datapath state partition and bridging predicates.
    #[serde(default)]
    pub partitions: PartitionMeta,
    /// Monotone and periodic phase register hints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<PhaseHint>,
    /// Static X-source and secret taint root cones.
    #[serde(default)]
    pub taint_roots: TaintRoots,
}

impl SvMeta {
    /// Create a fresh empty `svmeta/v1` sidecar for `top`.
    pub fn new(top: impl Into<String>) -> Self {
        Self {
            schema: SVMETA_SCHEMA_V1.to_string(),
            top: top.into(),
            model_sha256: None,
            signals: Vec::new(),
            symmetries: Vec::new(),
            partitions: PartitionMeta::default(),
            phases: Vec::new(),
            taint_roots: TaintRoots::default(),
        }
    }

    /// Compute the lowercase hex SHA-256 digest of raw model bytes (Btor2 or AIGER).
    pub fn sha256_hex(bytes: &[u8]) -> String {
        let digest = Sha256::digest(bytes);
        let mut out = String::with_capacity(digest.len() * 2);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    /// Attach the SHA-256 digest of `model_bytes` to this sidecar.
    pub fn with_model_bytes(mut self, model_bytes: &[u8]) -> Self {
        self.model_sha256 = Some(Self::sha256_hex(model_bytes));
        self
    }

    /// Verify structural well-formedness of schema version and symmetry permutations.
    pub fn validate(&self) -> Result<(), SvMetaError> {
        if self.schema != SVMETA_SCHEMA_V1 {
            return Err(SvMetaError::UnsupportedSchema(self.schema.clone()));
        }
        if self.top.trim().is_empty() {
            return Err(SvMetaError::Invalid("top module name is empty".into()));
        }
        for sym in &self.symmetries {
            if sym.count == 0 {
                return Err(SvMetaError::Invalid(format!(
                    "symmetry group `{}` has count == 0",
                    sym.scope
                )));
            }
            for (gi, perm) in sym.generators.iter().enumerate() {
                if perm.len() != sym.count {
                    return Err(SvMetaError::Invalid(format!(
                        "symmetry group `{}` generator {gi} has length {} (expected {})",
                        sym.scope,
                        perm.len(),
                        sym.count
                    )));
                }
                let mut seen = vec![false; sym.count];
                for &dst in perm {
                    if dst >= sym.count || seen[dst] {
                        return Err(SvMetaError::Invalid(format!(
                            "symmetry group `{}` generator {gi} is not a valid bijection on 0..{}",
                            sym.scope, sym.count
                        )));
                    }
                    seen[dst] = true;
                }
            }
        }
        for ph in &self.phases {
            if let PhaseKind::Periodic { period } = ph.kind {
                if period < 2 {
                    return Err(SvMetaError::Invalid(format!(
                        "phase hint `{}` has period {period} (expected >= 2)",
                        ph.path
                    )));
                }
            }
        }
        Ok(())
    }

    /// Verify that `model_bytes` matches `self.model_sha256` when present.
    pub fn verify_model_bytes(&self, model_bytes: &[u8]) -> Result<(), SvMetaError> {
        if let Some(expected) = &self.model_sha256 {
            let actual = Self::sha256_hex(model_bytes);
            if !expected.eq_ignore_ascii_case(&actual) {
                return Err(SvMetaError::ModelHashMismatch {
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        Ok(())
    }

    /// Build a lookup map from canonical SystemVerilog signal path to [`SignalMeta`].
    pub fn signals_by_path(&self) -> BTreeMap<&str, &SignalMeta> {
        self.signals.iter().map(|s| (s.path.as_str(), s)).collect()
    }

    /// Parse and validate `svmeta/v1` from JSON text.
    pub fn from_json(text: &str) -> Result<Self, SvMetaError> {
        let meta: Self = serde_json::from_str(text)?;
        meta.validate()?;
        Ok(meta)
    }

    /// Serialize `svmeta/v1` to deterministic pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, SvMetaError> {
        self.validate()?;
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Load and validate `svmeta/v1` from disk.
    pub fn load_file(path: &Path) -> Result<Self, SvMetaError> {
        let text = std::fs::read_to_string(path).map_err(|source| SvMetaError::Io {
            path: path.display().to_string(),
            source,
        })?;
        Self::from_json(&text)
    }

    /// Validate and write `svmeta/v1` to disk.
    pub fn save_file(&self, path: &Path) -> Result<(), SvMetaError> {
        let json = self.to_json_pretty()?;
        std::fs::write(path, json).map_err(|source| SvMetaError::Io {
            path: path.display().to_string(),
            source,
        })
    }
}
