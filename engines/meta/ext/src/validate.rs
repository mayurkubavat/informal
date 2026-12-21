//! File-based verdict, witness, and certificate validation for external engines.
//!
//! Replaces fragile stdout-only verdict parsing when an external checker writes
//! structured artifacts (`{cert}` for rIC3 `--cert`, `{cex}` for ABC `write_cex`):
//! - Witness files are converted to `informalw 1` and independently replayed on
//!   the original unsimplified AIG (every constraint must hold, `Init::Expr`
//!   constraints must hold at cycle 0, and `bad` must assert at the reported
//!   depth). A forged or non-replaying witness withdraws an `Unsafe` claim to
//!   `Unknown`.
//! - AIGER proof certificates are structurally parsed and cross-checked with
//!   `certifaiger` when installed; a corrupt or rejected certificate withdraws
//!   a `Safe` claim to `Unknown`. `Verdict::Unknown` is promoted to `Safe` ONLY
//!   when an independent proof verifier (such as `certifaiger`) confirms the
//!   certificate—never on syntax checks alone.

use informal_aig::{is_neg, var, Aig, Init, Lit, Node};
use informal_engine::{ModelFormat, Verdict};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

/// Temporary `{cert}` / `{cex}` output file paths owned by one external run.
/// Removed automatically when dropped.
pub struct ArtifactFiles {
    /// Temporary path substituted for `{cert}`, if referenced by engine args.
    pub cert: Option<PathBuf>,
    /// Temporary path substituted for `{cex}`, if referenced by engine args.
    pub cex: Option<PathBuf>,
}

impl ArtifactFiles {
    /// Allocate unique temporary artifact paths for any `{cert}` / `{cex}`
    /// placeholders present in `args`.
    pub fn for_args(args: &[String], format: ModelFormat) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let needs_cert = args.iter().any(|a| a.contains("{cert}"));
        let needs_cex = args.iter().any(|a| a.contains("{cex}"));
        let pid = std::process::id();
        let dir = std::env::temp_dir();
        let cert = needs_cert.then(|| {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let ext = match format {
                ModelFormat::Aiger => "aag",
                ModelFormat::Btor2 => "btor2",
            };
            dir.join(format!("informal-ext-cert-{pid}-{n}.{ext}"))
        });
        let cex = needs_cex.then(|| {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            dir.join(format!("informal-ext-cex-{pid}-{n}.wit"))
        });
        Self { cert, cex }
    }

    /// Replace `{cert}` and `{cex}` placeholders in `arg` with allocated paths.
    pub fn substitute(&self, arg: &str) -> String {
        let mut s = arg.to_string();
        if let Some(p) = &self.cert {
            s = s.replace("{cert}", &p.to_string_lossy());
        }
        if let Some(p) = &self.cex {
            s = s.replace("{cex}", &p.to_string_lossy());
        }
        s
    }
}

impl Drop for ArtifactFiles {
    fn drop(&mut self) {
        if let Some(p) = &self.cert {
            let _ = std::fs::remove_file(p);
        }
        if let Some(p) = &self.cex {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Inputs to [`reconcile_verdict`].
pub struct ReconcileInput<'a> {
    /// Preliminary verdict classified from exit code and stdout/stderr patterns.
    pub verdict: Verdict,
    /// Original unsimplified model path on disk.
    pub model: &'a Path,
    /// Effective model format seen by the external tool.
    pub format: ModelFormat,
    /// True if the model layout was modified by bit-blasting or preprocessing.
    pub staged: bool,
    /// Temporary `{cert}` / `{cex}` paths allocated for the run.
    pub artifacts: &'a ArtifactFiles,
    /// Captured standard output of the external tool.
    pub stdout: &'a str,
    /// Whether the engine emits a parseable AIGER/Btor2 witness on stdout.
    pub cex_witness: bool,
    /// Whether raw stdout should be kept as the witness on `Unsafe`.
    pub witness_on_stdout: bool,
    /// Fail closed (withdraw claims) when artifact files fail validation.
    pub validate_files: bool,
}

/// Result of cross-validating an external engine's classified verdict against
/// its `{cert}` / `{cex}` artifact files (and optional stdout witness).
pub struct ValidatedResult {
    /// Reconciled verdict after artifact validation and conflict checks.
    pub verdict: Verdict,
    /// Named `informalw 1` (or raw stdout) counterexample witness, if any.
    pub witness: Option<String>,
    /// Optional diagnostic note emitted to the engine log stream.
    pub note: Option<String>,
}

/// Outcome of validating a proof certificate file.
enum CertStatus {
    /// Independently verified by a dedicated proof checker (e.g. `certifaiger` exit 0).
    Verified(String),
    /// Passed basic syntax/parse checks only (no independent proof checker ran).
    StructuralOnly(String),
}

/// Reconcile a stdout/exit-code verdict with structured `{cert}` / `{cex}`
/// files produced by the external engine.
pub fn reconcile_verdict(input: &ReconcileInput<'_>) -> ValidatedResult {
    let verdict = input.verdict.clone();
    // 1. Inspect any non-empty artifact file written to `{cex}` or `{cert}`.
    let cex_text = read_nonempty(input.artifacts.cex.as_deref());
    let cert_text = read_nonempty(input.artifacts.cert.as_deref());

    // Witness file candidate: explicit `{cex}` first, or `{cert}` if it looks
    // like an AIGER/Btor2 witness (rIC3 writes witnesses into `--cert` on SAT).
    let witness_file: Option<(String, &Path)> = if let Some((t, p)) = cex_text {
        Some((t, p))
    } else if let Some((ref t, p)) = cert_text {
        if looks_like_witness(t, input.format) {
            Some((t.clone(), p))
        } else {
            None
        }
    } else {
        None
    };

    // 2. If a witness file exists and model was not preprocessed, validate it!
    if let Some((raw_text, _path)) = witness_file {
        if !input.staged {
            match convert_and_replay_witness(&raw_text, input.model, input.format) {
                Ok((named, depth, replayed)) => {
                    if replayed {
                        // Replayed counterexample: confirms Unsafe (and recovers
                        // Unsafe if stdout regex failed across tool versions).
                        if matches!(verdict, Verdict::Safe) {
                            return ValidatedResult {
                                verdict: Verdict::Unknown {
                                    reason: "external engine claimed safe but wrote a valid counterexample witness".into(),
                                },
                                witness: None,
                                note: Some("verdict/witness conflict withdrawn".into()),
                            };
                        }
                        return ValidatedResult {
                            verdict: Verdict::Unsafe {
                                depth: Some(depth as u32),
                            },
                            witness: Some(named),
                            note: None,
                        };
                    }
                    // Parsed without AIG replay (e.g. array Btor2 model): attach
                    // witness only when stdout already reported Unsafe; never
                    // promote Unknown -> Unsafe or withdraw Safe without replay.
                    if matches!(verdict, Verdict::Unsafe { .. }) {
                        return ValidatedResult {
                            verdict: Verdict::Unsafe {
                                depth: Some(depth as u32),
                            },
                            witness: Some(named),
                            note: Some("witness parsed (AIG replay unavailable)".into()),
                        };
                    }
                }
                Err(why) => {
                    if input.validate_files && matches!(verdict, Verdict::Unsafe { .. }) {
                        // Fail closed: an engine that wrote a bad witness file
                        // must not have its Unsafe claim trusted blindly.
                        return ValidatedResult {
                            verdict: Verdict::Unknown {
                                reason: format!("external witness failed validation: {why}"),
                            },
                            witness: None,
                            note: Some(format!("witness file rejected: {why}")),
                        };
                    }
                    return ValidatedResult {
                        verdict,
                        witness: None,
                        note: Some(format!("witness file ignored: {why}")),
                    };
                }
            }
        }
    }

    // 3. If a proof certificate file exists on `{cert}` (not a witness), validate it!
    if let Some((ref text, cert_path)) = cert_text {
        if !looks_like_witness(text, input.format) && !input.staged {
            match validate_proof_cert(input.model, cert_path, text, input.format) {
                Ok(CertStatus::Verified(cert_note)) => {
                    if matches!(verdict, Verdict::Unsafe { .. }) {
                        return ValidatedResult {
                            verdict: Verdict::Unknown {
                                reason:
                                    "external engine claimed unsafe but wrote a verified proof certificate"
                                        .into(),
                            },
                            witness: None,
                            note: Some("verdict/certificate conflict withdrawn".into()),
                        };
                    }
                    // Independently verified certificate confirms SAFE even if stdout shifted.
                    return ValidatedResult {
                        verdict: Verdict::Safe,
                        witness: None,
                        note: Some(cert_note),
                    };
                }
                Ok(CertStatus::StructuralOnly(cert_note)) => {
                    // Syntax check alone must NEVER promote `Verdict::Unknown` to `Safe`!
                    if matches!(verdict, Verdict::Safe) {
                        return ValidatedResult {
                            verdict: Verdict::Safe,
                            witness: None,
                            note: Some(cert_note),
                        };
                    }
                    if matches!(verdict, Verdict::Unknown { .. }) {
                        return ValidatedResult {
                            verdict,
                            witness: None,
                            note: Some(format!(
                                "{cert_note}; verdict not promoted without proof verification"
                            )),
                        };
                    }
                }
                Err(why) => {
                    if input.validate_files {
                        return ValidatedResult {
                            verdict: Verdict::Unknown {
                                reason: format!("external certificate rejected: {why}"),
                            },
                            witness: None,
                            note: Some(format!("certificate file rejected: {why}")),
                        };
                    }
                }
            }
        }
    }

    // 4. Fallback: stdout witness extraction when no file artifact was written.
    let witness = if !matches!(verdict, Verdict::Unsafe { .. }) {
        None
    } else if input.cex_witness && !input.staged {
        match convert_and_replay_witness(input.stdout, input.model, input.format) {
            Ok((w, depth, _replayed)) => {
                let verdict = match verdict {
                    Verdict::Unsafe { depth: None } => Verdict::Unsafe {
                        depth: Some(depth as u32),
                    },
                    other => other,
                };
                return ValidatedResult {
                    verdict,
                    witness: Some(w),
                    note: None,
                };
            }
            Err(e) => {
                return ValidatedResult {
                    verdict,
                    witness: None,
                    note: Some(format!("witness not used: {e}")),
                };
            }
        }
    } else {
        input.witness_on_stdout.then(|| input.stdout.to_string())
    };

    ValidatedResult {
        verdict,
        witness,
        note: None,
    }
}

fn read_nonempty(path: Option<&Path>) -> Option<(String, &Path)> {
    let p = path?;
    let meta = std::fs::metadata(p).ok()?;
    if !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let bytes = std::fs::read(p).ok()?;
    if bytes.is_empty() {
        return None;
    }
    // Binary AIGER certificates contain non-UTF-8 varint bytes; keep lossy text
    // for header inspection while `validate_proof_cert` reads the raw file.
    let text = String::from_utf8_lossy(&bytes).into_owned();
    (!text.trim().is_empty()).then_some((text, p))
}

fn looks_like_witness(text: &str, format: ModelFormat) -> bool {
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with(';'));
    matches!(
        (format, first),
        (ModelFormat::Aiger, Some("1")) | (ModelFormat::Btor2, Some("sat"))
    )
}

/// Convert raw AIGER/Btor2 witness text to `informalw 1` AND simulate-replay
/// it on the original unsimplified model when bit-level load succeeds.
pub fn convert_and_replay_witness(
    raw_source: &str,
    model: &Path,
    format: ModelFormat,
) -> Result<(String, usize, bool), String> {
    let btor2 = format == ModelFormat::Btor2;
    let raw = informal_engine::witness::extract(raw_source, btor2)
        .ok_or_else(|| "no counterexample witness found".to_string())?;
    let (named, g_opt) = if btor2 {
        let text =
            std::fs::read_to_string(model).map_err(|e| format!("{}: {e}", model.display()))?;
        let named = informal_engine::witness::from_btor2(&raw, &text)?;
        // Replay on bit-blasted AIG when the Btor2 model has no arrays.
        let g_opt = informal_aig::load(model).ok();
        (named, g_opt)
    } else {
        let g = informal_aig::load(model).map_err(|e| format!("{}: {e:#}", model.display()))?;
        let inputs: Vec<_> = g
            .inputs
            .iter()
            .enumerate()
            .map(|(idx, &i)| {
                Some(
                    g.names
                        .get(&var(i))
                        .cloned()
                        .unwrap_or_else(|| format!("i{idx}")),
                )
            })
            .collect();
        let latches: Vec<_> = g
            .latches
            .iter()
            .enumerate()
            .map(|(idx, l)| {
                Some(
                    g.names
                        .get(&var(l.lit))
                        .cloned()
                        .unwrap_or_else(|| format!("l{idx}")),
                )
            })
            .collect();
        let named = informal_engine::witness::from_aiger(&raw, &inputs, &latches)?;
        (named, Some(g))
    };

    let depth = parse_named_depth(&named).ok_or_else(|| "malformed named witness".to_string())?;
    let mut replayed = false;
    if let Some(g) = g_opt {
        if !g.bads.is_empty() {
            replay_named_on_aig(&g, &named, depth)?;
            replayed = true;
        }
    }
    Ok((named, depth, replayed))
}

fn parse_named_depth(named: &str) -> Option<usize> {
    for l in named.lines() {
        if let Some(rest) = l.strip_prefix("depth ") {
            return rest.trim().parse().ok();
        }
    }
    None
}

/// Independent bit-level simulation replay of an `informalw 1` named witness
/// against the original unsimplified AIG `g`.
///
/// Validates strict bit tokens (`0`, `1`, `x`, `X`), `Init::Expr` initial-state
/// equalities at cycle 0, every design constraint at frames `0..=depth`, and
/// that at least one bad output asserts at frame `depth`.
fn replay_named_on_aig(g: &Aig, named: &str, depth: usize) -> Result<(), String> {
    let mut lines = named.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("informalw 1") {
        return Err("missing informalw 1 header".into());
    }
    let mut init_map: HashMap<String, bool> = HashMap::new();
    let mut frames: Vec<HashMap<String, bool>> = Vec::new();
    let parse_pairs = |rest: &str| -> Result<HashMap<String, bool>, String> {
        let mut m = HashMap::new();
        for kv in rest.split_whitespace() {
            let (k, v) = kv
                .rsplit_once('=')
                .ok_or_else(|| format!("bad witness token `{kv}`"))?;
            let bit = match v {
                "0" | "x" | "X" => false,
                "1" => true,
                other => {
                    return Err(format!(
                        "malformed witness bit token `{other}` for `{k}` (expected 0/1/x)"
                    ))
                }
            };
            m.insert(k.to_string(), bit);
        }
        Ok(m)
    };
    for l in lines {
        let (head, rest) = l.split_once(' ').unwrap_or((l, ""));
        match head {
            "depth" => {}
            "init" => init_map = parse_pairs(rest)?,
            h if h.starts_with('@') => frames.push(parse_pairs(rest)?),
            _ => return Err(format!("unexpected witness line `{l}`")),
        }
    }
    if frames.len() != depth + 1 {
        return Err(format!(
            "witness has {} frames, expected {}",
            frames.len(),
            depth + 1
        ));
    }

    let lookup = |m: &HashMap<String, bool>, v: u32, idx: usize, prefix: &str| -> bool {
        if let Some(n) = g.names.get(&v) {
            if let Some(&b) = m.get(n) {
                return b;
            }
        }
        m.get(&format!("{prefix}{idx}")).copied().unwrap_or(false)
    };
    let lit_val = |val: &[bool], l: Lit| val[var(l) as usize] ^ is_neg(l);

    let mut state: Vec<bool> = g
        .latches
        .iter()
        .enumerate()
        .map(|(i, l)| match l.init {
            Init::Zero => false,
            Init::One => true,
            Init::Free | Init::Expr(_) => lookup(&init_map, var(l.lit), i, "l"),
        })
        .collect();

    let mut hit_bad = false;
    for (f, frame) in frames.iter().enumerate() {
        let mut val = vec![false; g.nodes.len()];
        let (mut ii, mut li) = (0usize, 0usize);
        for v in 0..g.nodes.len() {
            val[v] = match g.nodes[v] {
                Node::Const => false,
                Node::Input => {
                    let b = lookup(frame, v as u32, ii, "i");
                    ii += 1;
                    b
                }
                Node::Latch => {
                    let b = state[li];
                    li += 1;
                    b
                }
                Node::And(a, b) => lit_val(&val, a) && lit_val(&val, b),
            };
        }
        // Validate symbolic `Init::Expr` latch equalities at frame 0.
        if f == 0 {
            for (i, l) in g.latches.iter().enumerate() {
                if let Init::Expr(expr) = l.init {
                    let expected = lit_val(&val, expr);
                    if state[i] != expected {
                        return Err(format!(
                            "latch {i} initial value {} violates Init::Expr (expected {})",
                            u8::from(state[i]),
                            u8::from(expected)
                        ));
                    }
                }
            }
        }
        if let Some(c) = g.constraints.iter().position(|&c| !lit_val(&val, c)) {
            return Err(format!("constraint {c} violated at frame {f}"));
        }
        if f == depth && g.bads.iter().any(|&b| lit_val(&val, b)) {
            hit_bad = true;
        }
        for (i, l) in g.latches.iter().enumerate() {
            state[i] = lit_val(&val, l.next);
        }
    }
    if !hit_bad {
        return Err(format!("bad state not asserted at depth {depth}"));
    }
    Ok(())
}

/// Validate a SAFE proof certificate file (`{cert}`).
fn validate_proof_cert(
    model: &Path,
    cert_path: &Path,
    text: &str,
    format: ModelFormat,
) -> Result<CertStatus, String> {
    match format {
        ModelFormat::Aiger => {
            // 1. Structural AIGER parse check (catches empty/corrupt/truncated output).
            let parsed = informal_aig::load(cert_path)
                .map_err(|e| format!("invalid AIGER certificate: {e:#}"))?;
            if parsed.bads.is_empty() {
                return Err("AIGER certificate declares no bad/output property".into());
            }
            // 2. When `certifaiger` is installed, run independent certificate check!
            // Always pass a unique temp output path so parallel runs and read-only
            // working directories never collide on `./check.aig`.
            if let Some(cf) = find_tool("certifaiger") {
                static CF_SEQ: AtomicU64 = AtomicU64::new(0);
                let check_out = std::env::temp_dir().join(format!(
                    "informal-cf-check-{}-{}.aig",
                    std::process::id(),
                    CF_SEQ.fetch_add(1, Ordering::Relaxed)
                ));
                let out = Command::new(&cf)
                    .arg(model)
                    .arg(cert_path)
                    .arg(&check_out)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .map_err(|e| format!("running certifaiger: {e}"))?;
                let _ = std::fs::remove_file(&check_out);
                if !out.status.success() {
                    let msg = String::from_utf8_lossy(&out.stderr);
                    let msg = msg.trim();
                    return Err(format!(
                        "certifaiger rejected certificate (exit {:?}): {msg}",
                        out.status.code()
                    ));
                }
                return Ok(CertStatus::Verified(
                    "certificate confirmed by certifaiger".into(),
                ));
            }
            Ok(CertStatus::StructuralOnly(
                "AIGER certificate parsed (certifaiger not on PATH)".into(),
            ))
        }
        ModelFormat::Btor2 => {
            // Structural Btor2 proof-certificate check: catches corrupt output,
            // but NEVER promotes `Unknown` to `Safe` without a real verifier.
            let has_sort = text.lines().any(|l| {
                let mut w = l.split_whitespace();
                w.next().and_then(|id| id.parse::<u32>().ok()).is_some() && w.next() == Some("sort")
            });
            if !has_sort {
                return Err("Btor2 certificate contains no valid sort declarations".into());
            }
            Ok(CertStatus::StructuralOnly(
                "Btor2 certificate structurally parsed (no independent Btor2 verifier)".into(),
            ))
        }
    }
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn find_tool(name: &str) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("INFORMAL_TOOLS_DIR") {
        let base = PathBuf::from(dir);
        for rel in [
            format!("{name}/build/check"),
            format!("{name}/{name}"),
            name.to_string(),
        ] {
            let cand = base.join(rel);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }
    find_executable(name)
}

/// Availability and capability report for one configured external engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineProbe {
    /// Engine name from [`crate::EngineSpec::name`].
    pub name: String,
    /// Configured executable name or path.
    pub program: String,
    /// True if an executable file was found for `program`.
    pub available: bool,
    /// Resolved executable path when `available` is true.
    pub path: Option<PathBuf>,
    /// Native model formats supported by the engine.
    pub formats: Vec<ModelFormat>,
    /// True if `{cert}` / `{cex}` artifact validation is enabled.
    pub validates_files: bool,
}

/// Probe which configured external engines have executable binaries on `PATH`.
pub fn probe_specs(specs: &[crate::EngineSpec]) -> Vec<EngineProbe> {
    specs
        .iter()
        .map(|s| {
            let path = find_executable(&s.program);
            EngineProbe {
                name: s.name.clone(),
                program: s.program.clone(),
                available: path.is_some(),
                path,
                formats: s.formats.clone(),
                validates_files: s.validate_files,
            }
        })
        .collect()
}

/// Locate an executable binary by explicit path or via `PATH` (checking Unix `+x` bits).
pub fn find_executable(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return is_executable_file(p).then(|| p.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(program))
        .find(|cand| is_executable_file(cand))
}

#[cfg(test)]
#[path = "validate_tests.rs"]
mod tests;
