//! External engine adapters.
//!
//! Runs existing model checkers (`rIC3`, `Pono`, `ABC`, `BtorMC`, `AVR`, ...) as
//! child processes behind the [`informal_engine::Engine`] API. Each engine is
//! described in a TOML file specifying how to invoke it, which formats it reads,
//! how to classify verdicts, and how to validate structured `{cert}` / `{cex}`
//! output files.

#![warn(missing_docs)]

pub mod config;
pub mod isolated;
mod process;
pub mod validate;

pub use config::{
    load, load_or_default, parse_config, EngineSpec, ExitCodes, Patterns, DEFAULT_ENGINES_TOML,
};
pub use process::die_with_parent;

use anyhow::{bail, Context};
use informal_engine::{
    Capabilities, CheckRequest, Engine, EngineDomain, EngineResult, ModelFormat, Progress,
    RunContext, Verdict,
};
use process::{is_ascii_aiger, kill_tree, scoped_command, stage_aiger, stop_reason};
use regex::Regex;
use std::io::{BufRead, Read};
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Output lines per stream forwarded live to a progress listener per run.
const LOG_LINES: usize = 2000;

/// An external engine ready to run.
pub struct ExternalEngine {
    spec: EngineSpec,
    safe_re: Option<Regex>,
    unsafe_re: Option<Regex>,
    depth_re: Option<Regex>,
}

impl ExternalEngine {
    /// Compile verdict/depth regexes and validate an [`EngineSpec`].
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

    /// Return the underlying [`EngineSpec`] configuration.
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
        let (staged, layout_changed) = if validate::find_executable(&self.spec.program).is_none() {
            (None, false)
        } else if needs_btor2_bitblast || needs_binary_aiger || self.spec.preprocess {
            // Fail closed whenever staging or preprocessing fails: never silently
            // pass an un-reduced liveness model to a safety-only external engine.
            match stage_aiger(&req.model, self.spec.preprocess, ctx) {
                Ok((s, changed)) => (
                    Some(s),
                    changed || needs_btor2_bitblast || self.spec.preprocess,
                ),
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
        let limit = self
            .spec
            .mem_limit_mb
            .or_else(|| {
                std::env::var("INFORMAL_ENGINE_MEM_MB")
                    .ok()
                    .and_then(|v| v.parse().ok())
            })
            .filter(|&mb| mb > 0);
        let (mut cmd, _scope_guard) =
            scoped_command(self.spec.program.as_ref(), &self.spec.name, limit);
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
        // Drop `_scope_guard` at function exit (stopping the systemd scope if active)
        // without issuing a post-reap `killpg` against an already-reaped PID.
        let stdout = out_t.join().unwrap_or_default();
        let stderr = err_t.join().unwrap_or_default();

        let verdict = match status {
            Err(reason) => Verdict::Unknown {
                reason: reason.into(),
            },
            Ok(st) => self.classify(st.code(), &format!("{stdout}\n{stderr}")),
        };
        let validated = validate::reconcile_verdict(&validate::ReconcileInput {
            verdict,
            model: &req.model,
            format: effective_format,
            staged: layout_changed,
            artifacts: &artifacts,
            stdout: &stdout,
            cex_witness: self.spec.cex_witness,
            witness_on_stdout: self.spec.witness_on_stdout,
            validate_files: self.spec.validate_files,
        });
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
