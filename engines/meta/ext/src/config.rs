//! TOML configuration types and loader for external model-checking engines.

use crate::ExternalEngine;
use anyhow::Context;
use informal_engine::{Effort, Engine, EngineDomain, EngineKind, ModelFormat};
use serde::Deserialize;
use std::path::Path;
use std::sync::Arc;

/// How to call one external engine. See `config/engines.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineSpec {
    /// Unique identifier for this external engine in portfolios and logs.
    pub name: String,
    /// Executable name on `PATH` or explicit filesystem path.
    pub program: String,
    /// Command-line arguments; `{model}`, `{cert}`, and `{cex}` are substituted at runtime.
    #[serde(default)]
    pub args: Vec<String>,
    /// Native input model formats accepted directly by this external tool.
    pub formats: Vec<ModelFormat>,
    /// True if this engine can produce unbounded `Safe` proofs.
    #[serde(default)]
    pub proves: bool,
    /// True if this engine can find `Unsafe` counterexamples.
    #[serde(default)]
    pub finds_bugs: bool,
    /// True if this engine natively handles liveness (`justice`/`fair`) properties.
    #[serde(default)]
    pub liveness: bool,
    /// Bit-level vs word-level reasoning domain (default: `bit-level`).
    #[serde(default)]
    pub domain: EngineDomain,
    /// Algorithmic family for declarative portfolio routing (default: `other`).
    #[serde(default)]
    pub kind: EngineKind,
    /// Supports unblasted Btor2 arrays (`Sort::Array`).
    #[serde(default)]
    pub arrays: bool,
    /// Minimum effort level at which this engine joins auto-routing (default: `standard`).
    #[serde(default)]
    pub min_effort: Effort,
    /// Optional sequential state-bit ceiling for auto-routing.
    #[serde(default)]
    pub max_state_bits: Option<u64>,
    /// True if the external engine attaches a verified certificate/witness.
    #[serde(default)]
    pub certifies: bool,
    /// Process exit codes mapped to `Safe` or `Unsafe` verdicts.
    #[serde(default)]
    pub exit_codes: ExitCodes,
    /// Regular expressions over combined stdout/stderr mapped to verdicts and depths.
    #[serde(default)]
    pub patterns: Patterns,
    /// Keep stdout as the witness when the verdict is unsafe.
    #[serde(default)]
    pub witness_on_stdout: bool,
    /// The engine prints its counterexample (rIC3 `--cex`, ABC `write_cex
    /// -a -t /dev/stdout`) in the witness format of the model it read:
    /// Btor2 witness for `.btor2`, AIGER witness for AIGER. On an unsafe
    /// verdict it is converted to informal's named witness (`informal_engine::witness`)
    /// using the model's names, so the trace needs no BMC re-run. Ignored
    /// for preprocessed models (their positions are not the model's).
    #[serde(default)]
    pub cex_witness: bool,
    /// Give the engine informal's preprocessed model (binary AIGER, passed in
    /// memory through memfd on Linux) instead of the original file.
    #[serde(default)]
    pub preprocess: bool,
    /// Convert ASCII AIGER (`.aag`) inputs to binary AIGER before launching
    /// (needed for tools such as ABC whose `read_aiger` rejects ASCII AIGER).
    #[serde(default)]
    pub binary_aiger: bool,
    /// Validate structured `{cert}` / `{cex}` output files (replaying witnesses
    /// on the original model and checking proof certificates) and withdraw any
    /// conflicting or corrupt claim.
    #[serde(default)]
    pub validate_files: bool,
    /// Memory cap in MiB for the engine and every process it starts
    /// (default: `INFORMAL_ENGINE_MEM_MB`, else none). On Linux this runs the
    /// engine in a systemd user scope with `MemoryMax`, so a runaway engine
    /// is killed on its own instead of the kernel picking a victim.
    #[serde(default)]
    pub mem_limit_mb: Option<u64>,
}

/// Process exit codes indicating `Safe` or `Unsafe` results.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExitCodes {
    /// Exit codes that classify the run as `Verdict::Safe`.
    #[serde(default)]
    pub safe: Vec<i32>,
    /// Exit codes that classify the run as `Verdict::Unsafe`.
    #[serde(default, rename = "unsafe")]
    pub unsafe_: Vec<i32>,
}

/// Output regexes used to classify verdicts and extract counterexample depths.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patterns {
    /// Regex matching combined output for `Verdict::Safe`.
    pub safe: Option<String>,
    /// Regex matching combined output for `Verdict::Unsafe`.
    #[serde(rename = "unsafe")]
    pub unsafe_: Option<String>,
    /// Regex whose first capture group is the counterexample depth.
    pub depth: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    engine: Vec<EngineSpec>,
}

/// Built-in default engine portfolio configuration embedded from `config/engines.toml`.
///
/// Used automatically by [`load_or_default`] when `informal` is invoked outside the
/// repository root (e.g., from a Bazel sandbox, CI workspace, or installed binary) and
/// neither `--engines` nor `$INFORMAL_ENGINES` nor a local/user config file is present.
pub const DEFAULT_ENGINES_TOML: &str = include_str!("../../../../config/engines.toml");

/// Load every `[[engine]]` entry from a TOML file on disk.
pub fn load(path: &Path) -> anyhow::Result<Vec<Arc<dyn Engine>>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse_config(&text).with_context(|| format!("in {}", path.display()))
}

/// Loads external engines from the highest-priority configuration source:
/// 1. Explicit `--engines <path>` (fail-closed if missing or invalid).
/// 2. `$INFORMAL_ENGINES` environment variable when set and non-empty (fail-closed).
/// 3. `./config/engines.toml` in the current working directory if present.
/// 4. `$HOME/.config/informal/engines.toml` if present.
/// 5. Built-in embedded [`DEFAULT_ENGINES_TOML`].
pub fn load_or_default(explicit: Option<&Path>) -> anyhow::Result<Vec<Arc<dyn Engine>>> {
    if let Some(p) = explicit {
        return load(p);
    }
    if let Some(env_path) = std::env::var_os("INFORMAL_ENGINES") {
        if !env_path.is_empty() {
            return load(Path::new(&env_path));
        }
    }
    let local = Path::new("config/engines.toml");
    if local.is_file() {
        return load(local);
    }
    if let Some(home) = std::env::var_os("HOME") {
        let user_cfg = Path::new(&home).join(".config/informal/engines.toml");
        if user_cfg.is_file() {
            return load(&user_cfg);
        }
    }
    parse_config(DEFAULT_ENGINES_TOML).context("in built-in default engines.toml")
}

/// Parse an `engines.toml` document into ready-to-run [`Engine`] instances.
pub fn parse_config(text: &str) -> anyhow::Result<Vec<Arc<dyn Engine>>> {
    let cfg: ConfigFile = toml::from_str(text)?;
    cfg.engine
        .into_iter()
        .map(|s| Ok(Arc::new(ExternalEngine::new(s)?) as Arc<dyn Engine>))
        .collect()
}
