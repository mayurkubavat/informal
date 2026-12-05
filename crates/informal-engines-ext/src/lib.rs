//! External engine adapters.
//!
//! Phase 0 runs existing model checkers (rIC3, Pono, ABC, BtorMC, ...) as
//! child processes behind the [`informal_engine::Engine`] API. Each engine is
//! described in a TOML file: how to call it, which formats it reads, and
//! how to read its verdict from the exit code or output.
//!
//! TODO(D1/D8): replace stdout-pattern verdicts with result files the
//! tool writes (witness or certificate) and validate them; add AVR,
//! SuperCAR/CAR-DT and Avy; check the Pono and BtorMC entries.

pub mod isolated;
pub mod validate;

use anyhow::{bail, Context};
use informal_engine::{
    Capabilities, CheckRequest, Effort, Engine, EngineDomain, EngineKind, EngineResult,
    ModelFormat, Progress, RunContext, Verdict,
};

/// Output lines per stream forwarded live to a progress listener per run.
const LOG_LINES: usize = 2000;
use regex::Regex;
use serde::Deserialize;
use std::io::{BufRead, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How to call one external engine. See `config/engines.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineSpec {
    pub name: String,
    pub program: String,
    /// Arguments; `{model}` is replaced with the model path.
    #[serde(default)]
    pub args: Vec<String>,
    pub formats: Vec<ModelFormat>,
    #[serde(default)]
    pub proves: bool,
    #[serde(default)]
    pub finds_bugs: bool,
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
    #[serde(default)]
    pub exit_codes: ExitCodes,
    #[serde(default)]
    pub patterns: Patterns,
    /// Keep stdout as the witness when the verdict is unsafe.
    #[serde(default)]
    pub witness_on_stdout: bool,
    /// The engine prints its counterexample (rIC3 `--cex`, ABC `write_cex
    /// -a -t /dev/stdout`) in the witness format of the model it read:
    /// Btor2 witness for `.btor2`, AIGER witness for AIGER. On an unsafe
    /// verdict it is converted to informal's named witness (informal_engine::witness)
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
    /// conflicting or corrupt claim (decisions D1/D8).
    #[serde(default)]
    pub validate_files: bool,
    /// Memory cap in MiB for the engine and every process it starts
    /// (default: `INFORMAL_ENGINE_MEM_MB`, else none). On Linux this runs the
    /// engine in a systemd user scope with MemoryMax, so a runaway engine
    /// is killed on its own instead of the kernel picking a victim.
    #[serde(default)]
    pub mem_limit_mb: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExitCodes {
    #[serde(default)]
    pub safe: Vec<i32>,
    #[serde(default, rename = "unsafe")]
    pub unsafe_: Vec<i32>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patterns {
    pub safe: Option<String>,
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

/// An external engine ready to run.
pub struct ExternalEngine {
    spec: EngineSpec,
    safe_re: Option<Regex>,
    unsafe_re: Option<Regex>,
    depth_re: Option<Regex>,
}

impl ExternalEngine {
    pub fn new(spec: EngineSpec) -> anyhow::Result<Self> {
        let re = |p: &Option<String>, what: &str| -> anyhow::Result<Option<Regex>> {
            p.as_deref()
                .map(Regex::new)
                .transpose()
                .with_context(|| format!("engine '{}': bad {what} pattern", spec.name))
        };
        let safe_re = re(&spec.patterns.safe, "safe")?;
        let unsafe_re = re(&spec.patterns.unsafe_, "unsafe")?;
        let depth_re = re(&spec.patterns.depth, "depth")?;
        if spec.formats.is_empty() {
            bail!("engine '{}' lists no formats", spec.name);
        }
        Ok(ExternalEngine {
            spec,
            safe_re,
            unsafe_re,
            depth_re,
        })
    }

    pub fn spec(&self) -> &EngineSpec {
        &self.spec
    }

    /// True when this engine natively reads only AIGER at bit level, so
    /// `InFormal` can bit-blast a Btor2 input into a staged binary AIGER file
    /// before launching it.
    fn can_bitblast_btor2(&self) -> bool {
        self.spec.domain == EngineDomain::BitLevel
            && !self.spec.arrays
            && self.spec.formats.contains(&ModelFormat::Aiger)
            && !self.spec.formats.contains(&ModelFormat::Btor2)
    }

    /// Read the verdict from an exit code and the combined output.
    /// Exit codes win over patterns; `unsafe` is checked before `safe`.
    pub fn classify(&self, code: Option<i32>, output: &str) -> Verdict {
        let depth = || {
            self.depth_re
                .as_ref()
                .and_then(|r| r.captures(output))
                .and_then(|c| c.get(1))
                .and_then(|m| m.as_str().parse().ok())
        };
        if let Some(c) = code {
            if self.spec.exit_codes.unsafe_.contains(&c) {
                return Verdict::Unsafe { depth: depth() };
            }
            if self.spec.exit_codes.safe.contains(&c) {
                return Verdict::Safe;
            }
        }
        if self.unsafe_re.as_ref().is_some_and(|r| r.is_match(output)) {
            return Verdict::Unsafe { depth: depth() };
        }
        if self.safe_re.as_ref().is_some_and(|r| r.is_match(output)) {
            return Verdict::Safe;
        }
        Verdict::Unknown {
            reason: format!("no verdict in output (exit code {code:?})"),
        }
    }
}

/// In the child before `exec`: die with the thread that started it. The
/// process group kill covers a timeout, a cancel and a normal end, but not
/// informal itself being killed (a queue or `timeout` killing it, a
/// memout exit): an engine in its own process group then lived on, once
/// an ABC 52 minutes past a 30 s limit at 10 GB. The starting thread waits
/// for the engine, so it is alive exactly as long as the engine should be.
#[cfg(target_os = "linux")]
pub fn die_with_parent(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // The parent may have died before the call above.
            if libc::getppid() != parent {
                libc::_exit(1);
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
pub fn die_with_parent(_cmd: &mut Command) {}

/// Kill the engine's whole process group (the engine and its children).
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: plain syscall on a process group id we created.
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

/// Stop an engine's scope by name, whether or not anything is still in it. Does not wait;
/// an error (the scope already ended and was collected) is ignored.
fn stop_scope(unit: &str) {
    let _ = Command::new("systemctl")
        .args(["--user", "--no-block", "stop", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// True when `systemd-run --user --scope` works here (checked once).
fn scopes_available() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        cfg!(target_os = "linux")
            && Command::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "--collect", "true"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    })
}

/// `--slice=rdev.slice` when that user unit exists (the remote-development kit's job slice), so the box's job
/// queue sees an engine's scope and counts it. Inside a queue job the scope inherits `$RDEV_JOB_ID`, which tells
/// the queue the scope is part of that job.
pub(crate) fn rdev_slice() -> Option<&'static str> {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OK.get_or_init(|| {
        Command::new("systemctl")
            .args(["--user", "cat", "rdev.slice"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
    .then_some("--slice=rdev.slice")
}

/// A preprocessed model held in memory for a child process.
struct Staged {
    path: String,
    _file: std::fs::File,
    /// A real temporary file to remove when the run ends (not Linux).
    #[cfg(not(target_os = "linux"))]
    unlink: bool,
}

#[cfg(not(target_os = "linux"))]
impl Drop for Staged {
    fn drop(&mut self) {
        if self.unlink {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn stop_reason(ctx: &RunContext) -> &'static str {
    if ctx.cancel.is_cancelled() && !informal_engine::memory::was_shed(&ctx.cancel) {
        "cancelled"
    } else {
        ctx.stop_reason()
    }
}

fn program_exists(program: &str) -> bool {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.is_file();
    }
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(program).is_file())
}

fn is_ascii_aiger(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 4];
    f.read_exact(&mut hdr).is_ok() && &hdr == b"aag "
}

/// Load a model at bit level (bit-blasting Btor2 when needed), optionally
/// simplify it, lower any expression latch resets into AIGER 1.9 constraints,
/// and write binary AIGER to an anonymous in-memory file (Linux `memfd`) or
/// temporary `.aig` file. Returns `(staged, layout_changed)`.
fn stage_aiger(model: &Path, preprocess: bool, ctx: &RunContext) -> Result<(Staged, bool), String> {
    if ctx.should_stop() {
        return Err(stop_reason(ctx).into());
    }
    let g = informal_aig::load(model).map_err(|e| format!("bit-blast to AIGER failed: {e:#}"))?;
    let orig_latches = g.latches.len();
    let s = if preprocess {
        let Some((s, _)) = informal_aig::preprocess::simplify_until(&g, &|| ctx.should_stop())
        else {
            return Err(stop_reason(ctx).into());
        };
        s
    } else {
        g
    };
    if ctx.should_stop() {
        return Err(stop_reason(ctx).into());
    }
    let s = informal_aig::aiger::lower_expr_inits(&s);
    let layout_changed = preprocess || s.latches.len() != orig_latches;
    let bytes = informal_aig::aiger::write_binary(&s);
    stage_bytes(&bytes)
        .map(|staged| (staged, layout_changed))
        .ok_or_else(|| "staging AIGER model failed".into())
}

#[cfg(target_os = "linux")]
fn stage_bytes(bytes: &[u8]) -> Option<Staged> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    let name = std::ffi::CString::new("informal-model").ok()?;
    // No MFD_CLOEXEC: the engine process must inherit the descriptor.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), 0) };
    if fd < 0 {
        return None;
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(bytes).ok()?;
    Some(Staged {
        path: format!("/proc/self/fd/{fd}"),
        _file: file,
    })
}

#[cfg(not(target_os = "linux"))]
fn stage_bytes(bytes: &[u8]) -> Option<Staged> {
    // A process-wide counter, not a pointer: two staged models in a row
    // may reuse an address. The file is removed when `Staged` drops.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("informal-model-{}-{n}.aig", std::process::id()));
    std::fs::write(&path, bytes).ok()?;
    let file = std::fs::File::open(&path).ok()?;
    Some(Staged {
        path: path.to_string_lossy().into_owned(),
        _file: file,
        unlink: true,
    })
}

/// Load every `[[engine]]` from a TOML file.
/// Built-in default engine portfolio configuration embedded from `config/engines.toml`.
///
/// Used automatically by [`load_or_default`] when `informal` is invoked outside the
/// repository root (e.g., from a Bazel sandbox, CI workspace, or installed binary) and
/// neither `--engines` nor `$INFORMAL_ENGINES` nor a local/user config file is present.
pub const DEFAULT_ENGINES_TOML: &str = include_str!("../../../config/engines.toml");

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

pub fn parse_config(text: &str) -> anyhow::Result<Vec<Arc<dyn Engine>>> {
    let cfg: ConfigFile = toml::from_str(text)?;
    cfg.engine
        .into_iter()
        .map(|s| Ok(Arc::new(ExternalEngine::new(s)?) as Arc<dyn Engine>))
        .collect()
}

impl Engine for ExternalEngine {
    fn name(&self) -> &str {
        &self.spec.name
    }

    fn capabilities(&self) -> Capabilities {
        let mut formats = self.spec.formats.clone();
        if self.can_bitblast_btor2() {
            formats.push(ModelFormat::Btor2);
        }
        Capabilities {
            formats,
            proves: self.spec.proves,
            finds_bugs: self.spec.finds_bugs,
            // Preprocessed engines receive `informal_aig::load` output, which
            // already reduces liveness (`justice` / `fair`) to pure safety.
            liveness: self.spec.liveness || self.spec.preprocess,
            lemma_export: false,
            lemma_import: false,
            domain: self.spec.domain,
            kind: self.spec.kind,
            arrays: self.spec.arrays,
            min_effort: self.spec.min_effort,
            max_state_bits: self.spec.max_state_bits,
            certifies: self.spec.certifies,
            deep_step: false,
            multi_worker: false,
            worker_slots: 0,
        }
    }

    /// Runs in its own process under its own memory cap.
    fn shed_rank(&self) -> u32 {
        0
    }

    fn check(&self, req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let start = Instant::now();
        let needs_btor2_bitblast = req.format == ModelFormat::Btor2 && self.can_bitblast_btor2();
        let needs_binary_aiger = req.format == ModelFormat::Aiger
            && self.spec.binary_aiger
            && is_ascii_aiger(&req.model);
        // Kept alive until the child exits: the engine reads it by path.
        // Skip staging if the binary is absent so `spawn` reports the missing
        // program immediately without spending time bit-blasting.
        let (staged, layout_changed) = if !program_exists(&self.spec.program) {
            (None, false)
        } else if needs_btor2_bitblast || needs_binary_aiger {
            match stage_aiger(&req.model, self.spec.preprocess, ctx) {
                Ok((s, changed)) => (Some(s), changed || needs_btor2_bitblast),
                Err(reason) => {
                    return Ok(EngineResult {
                        engine: self.spec.name.clone(),
                        verdict: Verdict::Unknown { reason },
                        wall_ms: start.elapsed().as_millis(),
                        witness: None,
                        certificate: None,
                    });
                }
            }
        } else if self.spec.preprocess {
            match stage_aiger(&req.model, true, ctx) {
                Ok((s, _)) => (Some(s), true),
                Err(reason) if ctx.should_stop() => {
                    return Ok(EngineResult {
                        engine: self.spec.name.clone(),
                        verdict: Verdict::Unknown { reason },
                        wall_ms: start.elapsed().as_millis(),
                        witness: None,
                        certificate: None,
                    });
                }
                Err(_) => (None, false),
            }
        } else {
            (None, false)
        };
        if ctx.should_stop() {
            return Ok(EngineResult {
                engine: self.spec.name.clone(),
                verdict: Verdict::Unknown {
                    reason: stop_reason(ctx).into(),
                },
                wall_ms: start.elapsed().as_millis(),
                witness: None,
                certificate: None,
            });
        }
        let model = match &staged {
            Some(s) => s.path.clone(),
            None => req.model.to_string_lossy().into_owned(),
        };
        let effective_format = if staged.is_some() {
            ModelFormat::Aiger
        } else {
            req.format
        };
        let artifacts = validate::ArtifactFiles::for_args(&self.spec.args, effective_format);
        let args: Vec<String> = self
            .spec
            .args
            .iter()
            .map(|a| artifacts.substitute(&a.replace("{model}", &model)))
            .collect();
        let limit = self.spec.mem_limit_mb.or_else(|| {
            std::env::var("INFORMAL_ENGINE_MEM_MB")
                .ok()
                .and_then(|v| v.parse().ok())
        });
        // A scope gets a name of its own, so it can be stopped by name once the engine is done:
        // an engine killed between `systemd-run` registering the scope and starting in it
        // leaves the scope empty but active, and a job queue that counts units at their
        // MemoryMax then sees memory taken that nothing uses.
        let mut scope_unit: Option<String> = None;
        let mut cmd = match limit.filter(|_| scopes_available()) {
            Some(mb) => {
                static SCOPES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let unit = format!(
                    "informal-{}-{}-{}.scope",
                    std::process::id(),
                    self.spec
                        .name
                        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "_"),
                    SCOPES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                );
                let mut c = Command::new("systemd-run");
                c.args(["--user", "--scope", "--quiet", "--collect"])
                    .arg(format!("--unit={unit}"))
                    .args(rdev_slice())
                    .arg(format!("-pMemoryMax={mb}M"))
                    .arg("-pMemorySwapMax=0")
                    .arg(&self.spec.program);
                scope_unit = Some(unit);
                c
            }
            None => Command::new(&self.spec.program),
        };
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Own process group, so a timeout kills the engine and every child it started.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        die_with_parent(&mut cmd);
        let mut child = cmd.spawn().with_context(|| {
            format!(
                "starting '{}' for engine '{}'",
                self.spec.program, self.spec.name
            )
        })?;

        // Drain both pipes on threads so a chatty engine cannot block on a
        // full pipe. With a progress channel (the desktop app), each line is
        // also forwarded as it arrives, up to LOG_LINES per stream.
        let drain = |r: Box<dyn Read + Send>, stderr: bool| {
            let tx = ctx.progress.clone();
            let name = self.spec.name.clone();
            std::thread::spawn(move || {
                let mut r = std::io::BufReader::new(r);
                let mut all = Vec::new();
                let mut line = Vec::new();
                let mut sent = 0usize;
                loop {
                    line.clear();
                    match r.read_until(b'\n', &mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    all.extend_from_slice(&line);
                    if let Some(tx) = &tx {
                        if sent < LOG_LINES {
                            let text = String::from_utf8_lossy(&line)
                                .trim_end_matches(['\n', '\r'])
                                .to_string();
                            let _ = tx.send(Progress::line(&name, text, stderr));
                        } else if sent == LOG_LINES {
                            let note = format!(
                                "[{name}: further {} output not shown]",
                                if stderr { "stderr" } else { "stdout" }
                            );
                            let _ = tx.send(Progress::line(&name, note, stderr));
                        }
                        sent += 1;
                    }
                }
                String::from_utf8_lossy(&all).into_owned()
            })
        };
        let out_t = drain(Box::new(child.stdout.take().expect("piped")), false);
        let err_t = drain(Box::new(child.stderr.take().expect("piped")), true);

        let status = loop {
            if let Some(st) = child.try_wait()? {
                break Ok(st);
            }
            if ctx.should_stop() {
                // Capture the reason BEFORE killing the child tree: once the
                // child exits and releases its memory, the cgroup memory
                // sampler can clear `memory::exceeded()` before we inspect it.
                let reason = stop_reason(ctx);
                kill_tree(&mut child);
                let _ = child.wait();
                break Err(reason);
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        // Workers the engine forked may outlive it (rIC3's portfolio does
        // when its parent dies) and would hold the output pipes open
        // forever: kill whatever is left of the process group.
        #[cfg(unix)]
        unsafe {
            libc::killpg(child.id() as i32, libc::SIGKILL);
        }
        if let Some(unit) = &scope_unit {
            stop_scope(unit);
        }
        let stdout = out_t.join().unwrap_or_default();
        let stderr = err_t.join().unwrap_or_default();

        let verdict = match status {
            Err(reason) => Verdict::Unknown {
                reason: reason.into(),
            },
            Ok(st) => self.classify(st.code(), &format!("{stdout}\n{stderr}")),
        };
        let validated = validate::reconcile_verdict(
            verdict,
            &req.model,
            effective_format,
            layout_changed,
            &artifacts,
            &stdout,
            self.spec.cex_witness,
            self.spec.witness_on_stdout,
            self.spec.validate_files,
        );
        if let Some(note) = validated.note {
            ctx.report(Progress::line(
                &self.spec.name,
                format!("[informal: {note}]"),
                true,
            ));
        }
        Ok(EngineResult {
            engine: self.spec.name.clone(),
            verdict: validated.verdict,
            wall_ms: start.elapsed().as_millis(),
            witness: validated.witness,
            certificate: None,
        })
    }
}

#[cfg(test)]
mod tests;
