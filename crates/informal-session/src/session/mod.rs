//! An FPV session: the design setup, clocks, reset and properties that
//! JasperGold and VC Formal scripts build up command by command, and the
//! prove step that turns them into engine runs.
//!
//! Elaboration runs svlang (the pure-Rust SystemVerilog front end, crate
//! `informal-svlang`) over the design: SystemVerilog errors come back with
//! file and line, the top module is taken from it, and property expressions
//! are checked against the names the top module declares. svlang lowers the
//! whole design to one Btor2 model (decision D14), binding each property
//! given by command in the top module's scope, so it sees every signal
//! there, and compiling it with the properties written in the RTL; the
//! reset is part of the model too. Each assertion or cover gets its own
//! copy with only its target line and all assumptions, and runs through
//! the engine portfolio on its own.

mod backpressure;
mod elaborate;
mod orchestrate;
mod orchestrate_multi;
mod orchestrate_passes;
mod prove;
mod prove_abs;
mod tasks;
mod types;
mod vacuity_env;

pub use types::{
    Clock, Design, Effort, Environment, FairEnvironment, Fairness, Kind, Orchestration, Property,
    Session, SourceLoc, Status, Task, Vacuity, EMBEDDED,
};

use crate::trace;
use informal_engine::{CheckRequest, Engine, ModelFormat, Verdict};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

impl Session {
    /// Creates a new formal verification session using `engines` and temporary working directory `workdir`.
    pub fn new(engines: Vec<Arc<dyn Engine>>, workdir: PathBuf) -> Self {
        // Absolute, so that paths written into it stay valid.
        let workdir = std::path::absolute(&workdir).unwrap_or(workdir);
        Session {
            design: Design::default(),
            elaborated: false,
            clocks: Vec::new(),
            clock_periods: std::collections::BTreeMap::new(),
            async_clock_groups: Vec::new(),
            async_progress: true,
            transparent_async_reset: true,
            blast_max_bits: Some(informal_svlang::BLAST_MAX_BITS),
            reset: None,
            non_resettable_regs: informal_svlang::NonResettableRegs::X,
            props: Vec::new(),
            tasks: vec![Task::new(EMBEDDED)],
            current_task: EMBEDDED.to_string(),
            time_limit: Duration::from_secs(3600),
            total_time_limit: None,
            effort: Effort::Standard,
            orchestration: Orchestration::Auto,
            prove_parallel: 0,
            max_memory_bytes: 0,
            max_trace_length: None,
            engine_filter: Vec::new(),
            workdir,
            engines,
            elab: None,
            compiled: None,
            fast_gate: None,
            hierarchy: Vec::new(),
            frontend: String::new(),
            stop: Arc::default(),
            dry_run: false,
            sink: None,
            trace_reruns: Arc::default(),
            certificates: None,
            environment_depth: 20,
            environment: None,
            preconditions: true,
            witnesses: false,
            prove_cache: false,
            prove_cache_dir: None,
            prove_cache_mode: crate::cache::CacheMode::default(),
            cov: crate::cov::CovState::default(),
            xprop: crate::xprop::XpropState::default(),
            spv: Vec::new(),
            sec: crate::sec::SecState::default(),
            ag: crate::ag::AgState::default(),
            lp: crate::lp::LpState::default(),
            sdc: crate::sdc::SdcState::default(),
            overlay: crate::overlay::OverlayState::default(),
            assumed_from_assert: Vec::new(),
            counter_abstractions: Vec::new(),
            memory_abstractions: Vec::new(),
            prove_bound: None,
            with_proof_core: false,
            last_lemma_stats: None,
            snapshot_slot: None,
        }
    }

    /// Configure the process-wide soft memory budget in bytes (`0` disables it).
    pub fn set_max_memory(&mut self, bytes: u64) {
        self.max_memory_bytes = bytes;
        if !self.dry_run {
            informal_engine::memory::set_budget(bytes);
        }
    }

    /// Publish an updated immutable [`crate::snapshot::SessionSnapshot`] into
    /// `self.snapshot_slot` (if attached by a concurrent front end).
    pub fn publish_snapshot(&self) {
        if let Some(slot) = &self.snapshot_slot {
            let snap = Arc::new(crate::snapshot::SessionSnapshot::from_session(self));
            if let Ok(mut guard) = slot.lock() {
                *guard = snap;
            }
        }
    }

    /// `clear -all`: forget the design and properties, keep engines (and
    /// the front end's stop flag and progress sink).
    pub fn clear(&mut self) {
        let engines = std::mem::take(&mut self.engines);
        let workdir = std::mem::take(&mut self.workdir);
        let (stop, sink, dry_run) = (self.stop.clone(), self.sink.take(), self.dry_run);
        let snapshot_slot = self.snapshot_slot.clone();
        let certificates = self.certificates.take();
        let (depth, pre, wit) = (self.environment_depth, self.preconditions, self.witnesses);
        let (pc, pc_dir, pc_mode, pp, max_mem) = (
            self.prove_cache,
            self.prove_cache_dir.take(),
            self.prove_cache_mode,
            self.prove_parallel,
            self.max_memory_bytes,
        );
        *self = Session::new(engines, workdir);
        self.certificates = certificates;
        self.environment_depth = depth;
        self.preconditions = pre;
        self.witnesses = wit;
        self.prove_cache = pc;
        self.prove_cache_dir = pc_dir;
        self.prove_cache_mode = pc_mode;
        self.prove_parallel = pp;
        self.max_memory_bytes = max_mem;
        self.dry_run = dry_run;
        self.stop = stop;
        self.sink = sink;
        self.snapshot_slot = snapshot_slot;
        self.publish_snapshot();
    }

    /// Returns the active hierarchical pin-net [`informal_svlang::StructuralGraph`]
    /// from either full `svlang` elaboration or the Liberty-backed gate/PG fast path.
    pub fn struct_graph(&self) -> Option<&informal_svlang::StructuralGraph> {
        if let Some(ref fg) = self.fast_gate {
            return Some(fg.struct_graph());
        }
        self.compiled.as_ref().map(|c| c.struct_graph())
    }

    /// Write property `i`'s trace as `<workdir>/<name>.vcd` from the
    /// winner's named witness (informal's own engines, and external engines
    /// whose counterexample informal converts: rIC3 `--cex`, ABC `write_cex`) or,
    /// when the winner gave none or it does not replay, from a BMC re-run to
    /// the reported depth that only serves to produce one. Returns the path
    /// and the trace's depth. `Err(Some(why))` when no counterexample could
    /// be replayed on the model (the caller withdraws the verdict);
    /// `Err(None)` when one was but its file could not be written (logged;
    /// the verdict stands).
    pub(crate) fn write_trace(
        &self,
        name: &str,
        model: &Path,
        witness: Option<&str>,
        depth: Option<u32>,
    ) -> Result<(String, usize), Option<String>> {
        self.write_trace_with_cert(name, model, witness, depth)
            .map(|(path, d, _)| (path, d))
    }

    /// [`Self::write_trace`], also returning any verified `Certificate::Trace`
    /// recovered when BMC re-ran to produce the counterexample trace (e.g., when
    /// a word-level engine such as `informal-wbmc` won without a bit-level witness).
    pub(crate) fn write_trace_with_cert(
        &self,
        name: &str,
        model: &Path,
        witness: Option<&str>,
        depth: Option<u32>,
    ) -> Result<(String, usize, Option<informal_engine::Certificate>), Option<String>> {
        let clocks: Vec<&str> = if self.clocks.is_empty() {
            vec!["clk"]
        } else {
            self.clocks.iter().map(|c| c.signal.as_str()).collect()
        };
        // Replay on the copy with named combinational nets when there is one.
        let with_nets = trace_model(model);
        let replay = if with_nets.is_file() {
            with_nets.as_path()
        } else {
            model
        };
        let from_winner = witness.and_then(trace::parse_witness).and_then(|w| {
            match trace::replay_witness_multi(replay, &w, name, &clocks) {
                Ok(data) => Some((data, w.depth, None)),
                Err(e) => {
                    self.log(&format!("{name}: the engine's witness does not replay ({e:#}); re-running BMC for the trace"));
                    None
                }
            }
        });
        let (data, trace_depth, fallback_cert) = match from_winner {
            Some(t) => t,
            None => {
                self.trace_reruns.fetch_add(1, Ordering::SeqCst);
                if witness.is_none() {
                    self.note(&format!(
                        "{name}: the winning engine gave no witness; tracing with a BMC re-run"
                    ));
                }
                let (w, cert) = match self.trace_bmc(model, depth) {
                    Ok(pair) => pair,
                    Err(e) => return Err(Some(format!("{e:#}"))),
                };
                match trace::replay_witness_multi(replay, &w, name, &clocks) {
                    Ok(data) => (data, w.depth, cert),
                    Err(e) => return Err(Some(format!("{e:#}"))),
                }
            }
        };
        let path = self.workdir.join(trace::file_name(name));
        let vcd = data.to_vcd();
        if let Err(e) = std::fs::write(&path, vcd) {
            self.log(&format!("{name}: writing {}: {e}", path.display()));
            return Err(None);
        }
        // Also emit a chunked GTKWave-standard `.fst` sibling for O(1)
        // random-access windowed streaming (D10) without re-simulating.
        let fst_path = trace::fst_sibling(&path);
        if let Err(e) = std::fs::write(&fst_path, data.to_fst()) {
            self.log(&format!("{name}: writing {}: {e}", fst_path.display()));
        }
        let shown = std::env::current_dir()
            .ok()
            .and_then(|d| path.strip_prefix(d).ok().map(Path::to_path_buf))
            .unwrap_or(path);
        Ok((shown.display().to_string(), trace_depth, fallback_cert))
    }

    /// A witness and verified trace certificate from informal-bmc on `model`,
    /// searching up to `depth` (unbounded within timeout when the winner did not
    /// say, unless `max_trace_length` is set), within 30 s or the prove time
    /// limit if shorter.
    fn trace_bmc(
        &self,
        model: &Path,
        depth: Option<u32>,
    ) -> anyhow::Result<(trace::Witness, Option<informal_engine::Certificate>)> {
        let bmc = informal_bmc::Bmc {
            max_depth: depth.or(self.max_trace_length).map(|d| d as usize),
            step: 1,
        };
        let req = CheckRequest::new(
            model.to_path_buf(),
            ModelFormat::Btor2,
            self.time_limit.min(Duration::from_secs(30)),
        );
        let mut ctx = informal_engine::RunContext::new(req.timeout);
        ctx.cancel = informal_engine::CancelToken::from_shared(self.stop.clone());
        let r = bmc.check(&req, &ctx)?;
        match (
            &r.verdict,
            r.witness.as_deref().and_then(trace::parse_witness),
        ) {
            (Verdict::Unsafe { .. }, Some(w)) => Ok((w, r.certificate)),
            (Verdict::Unsafe { .. }, None) => anyhow::bail!("informal-bmc gave no named witness"),
            (v, _) => anyhow::bail!("informal-bmc could not reproduce it ({})", v.label()),
        }
    }

    /// An informational console line (the app's sink only).
    pub(super) fn note(&self, line: &str) {
        if let Some(s) = &self.sink {
            s.line(line, false);
        }
    }

    /// A line for the console: the app's sink when there is one, else stderr.
    #[doc(hidden)]
    pub fn log(&self, line: &str) {
        match &self.sink {
            Some(s) => s.line(line, true),
            None => eprintln!("informal: {line}"),
        }
    }

    /// One row per property of the table `report` prints: name, type,
    /// status, engine and detail.
    pub fn report_rows(&self) -> Vec<[String; 5]> {
        self.report_rows_of(None)
    }

    /// [`Self::report_rows`] of one task's properties, or of all.
    pub fn report_rows_of(&self, task: Option<&str>) -> Vec<[String; 5]> {
        let mut rows = Vec::new();
        for p in self
            .props
            .iter()
            .filter(|p| task.is_none_or(|t| p.task == t))
        {
            let (engine, detail) = match &p.status {
                Status::Proven { engine, ms } | Status::Unreachable { engine, ms } => {
                    (engine.clone(), format!("{:.2} s", *ms as f64 / 1000.0))
                }
                Status::BoundedProven { engine, bound, ms } => {
                    let lbl = if self.is_liveness_prop(p) {
                        "lasso step bound"
                    } else {
                        "bound"
                    };
                    (
                        engine.clone(),
                        format!("{lbl} {bound} in {:.2} s", *ms as f64 / 1000.0),
                    )
                }
                Status::Cex { engine, depth, ms } | Status::Covered { engine, depth, ms } => (
                    engine.clone(),
                    format!(
                        "depth {} in {:.2} s",
                        depth.map_or("?".into(), |d| d.to_string()),
                        *ms as f64 / 1000.0
                    ),
                ),
                Status::Undetermined { reason } => (String::new(), reason.clone()),
                Status::Error { message } => {
                    (String::new(), message.lines().next().unwrap_or("").into())
                }
                Status::Unprocessed => (String::new(), String::new()),
            };
            let status = if p.enabled {
                p.status.word()
            } else {
                "disabled"
            };
            // Said in the table: what an AI added, and which results
            // stand on an AI-added assumption or cut point.
            let detail = match p.vacuity {
                Some(v) => format!("{detail} [{}]", v.word()),
                None => detail,
            };
            let detail = match (p.ai, p.under_ai.is_empty()) {
                (true, _) => format!("{detail} [AI-added]").trim_start().to_string(),
                (false, false) => format!("{detail} [under AI-added: {}]", p.under_ai.join(", ")),
                (false, true) => detail,
            };
            rows.push([
                p.name.clone(),
                p.kind.label().to_string(),
                status.to_string(),
                engine,
                detail,
            ]);
        }
        rows
    }

    /// True when `p` is a liveness property (`s_eventually`, `s_until`, `strong(...)`).
    pub(super) fn is_liveness_prop(&self, p: &Property) -> bool {
        let orig = p.copy_of.as_deref().unwrap_or(&p.name);
        if self
            .elab
            .as_ref()
            .is_some_and(|d| d.properties.iter().any(|f| f.name == orig && f.liveness))
        {
            return true;
        }
        let ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
        ["s_eventually", "s_until", "s_until_with", "strong"]
            .iter()
            .any(|word| {
                p.expr.match_indices(word).any(|(i, _)| {
                    !p.expr[..i].chars().next_back().is_some_and(ident)
                        && !p.expr[i + word.len()..].chars().next().is_some_and(ident)
                })
            })
    }

    /// A JasperGold-style summary table.
    pub fn report(&self) -> String {
        self.report_of(None)
    }

    /// [`Self::report`] of one task's properties, or of all.
    pub fn report_of(&self, task: Option<&str>) -> String {
        let mut s = format!(
            "{:<28} {:<7} {:<13} {:<10} {}\n",
            "property", "type", "status", "engine", "detail"
        );
        for [name, kind, status, engine, detail] in self.report_rows_of(task) {
            s += &format!("{name:<28} {kind:<7} {status:<13} {engine:<10} {detail}\n");
        }
        for t in self
            .tasks
            .iter()
            .filter(|t| task.is_none_or(|want| t.name == want))
        {
            if let Some(err) = &t.task_error {
                if err.contains('\n') {
                    s += &format!("\ntask error ({}):\n{err}\n", t.name);
                }
            }
        }
        s
    }

    /// The same table as comma-separated values (`report -csv`).
    pub fn report_csv(&self) -> String {
        self.report_csv_of(None)
    }

    /// [`Self::report_csv`] of one task's properties, or of all.
    pub fn report_csv_of(&self, task: Option<&str>) -> String {
        let field = |f: &str| {
            if f.contains([',', '"', '\n']) {
                format!("\"{}\"", f.replace('"', "\"\""))
            } else {
                f.to_string()
            }
        };
        let mut s = String::from("property,type,status,engine,detail\n");
        for row in self.report_rows_of(task) {
            s += &row.iter().map(|f| field(f)).collect::<Vec<_>>().join(",");
            s.push('\n');
        }
        s
    }
}

/// Produce a concise single-line provenance-bearing summary of a task-level
/// lowering error so property rows never duplicate multi-line walls of text.
pub(super) fn concise_lowering_error(err: &str) -> String {
    let mut lines = err.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(first) = lines.next() else {
        return err.trim().to_string();
    };
    let extra = lines.count();
    if extra == 0 {
        first.to_string()
    } else {
        format!("{first} (+{extra} more; see task error)")
    }
}

/// The Btor2 text with every `bad` line dropped except the one named `keep`.
/// `prop_N.trace.btor2` next to `prop_N.btor2`: the property's model with
/// the slang lowering's named-output section, used only to replay traces.
pub(super) fn trace_model(model: &Path) -> PathBuf {
    model.with_extension("trace.btor2")
}

use elaborate::transforms::has_target;
pub(crate) use elaborate::transforms::{drop_assumptions, only_target};

/// A property's full name in `task`: `<task>::<name>`, or the name alone
/// in the embedded task.
pub fn qualify(task: &str, name: &str) -> String {
    match task {
        EMBEDDED => name.to_string(),
        t => format!("{t}::{name}"),
    }
}

/// A property's name as its target line in the model has it: a Btor2
/// symbol has no white space.
pub(crate) fn target_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .collect()
}

/// Operators the front end's property compiler does not take, checked
/// when a property is given so that the command fails and not the prove.
/// (It takes bounded and unbounded sequences, goto `[->]` and
/// non-consecutive `[=]` repetition, `strong`, `not`, `#-#` / `#=#`,
/// `accept_on` / `reject_on` / `sync_accept_on` / `sync_reject_on`, the
/// `until` family, `s_eventually`, and bounded `nexttime`, `eventually`
/// and `always`.)
const NOT_COMPILED: &[&str] = &[];

/// `Err` for a property text that is empty or uses one of [`NOT_COMPILED`].
pub(super) fn check_operators(expr: &str) -> Result<(), String> {
    if expr.trim().is_empty() {
        return Err("empty property".into());
    }
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    // The operator as a whole word where it is one (`until` in `s_until`
    // or in a signal name is not it).
    let used = |word: &str| {
        expr.match_indices(word).any(|(i, _)| {
            let before = expr[..i].chars().next_back();
            let after = expr[i + word.len()..].chars().next();
            let (first, last) = (word.chars().next(), word.chars().next_back());
            (!first.is_some_and(ident) || !before.is_some_and(ident))
                && (!last.is_some_and(ident) || !after.is_some_and(ident))
        })
    };
    match NOT_COMPILED.iter().find(|w| used(w)) {
        Some(w) => Err(format!("`{}` is not supported yet in a property", w.trim())),
        None => Ok(()),
    }
}

/// Tcl `string match` style glob (`*` matches any sequence, `?` matches one character).
///
/// Uses a two-pointer wildcard matcher ($O(n \cdot m)$ worst-case, $O(n + m)$
/// typical) rather than exponential backtracking.
pub fn glob(pat: &str, s: &str) -> bool {
    fn match_slice<T: PartialEq>(p: &[T], s: &[T], star: T, qmark: T) -> bool {
        let (mut pi, mut si) = (0usize, 0usize);
        let mut star_pi: Option<usize> = None;
        let mut star_si = 0usize;
        while si < s.len() {
            if pi < p.len() && (p[pi] == qmark || p[pi] == s[si]) {
                pi += 1;
                si += 1;
            } else if pi < p.len() && p[pi] == star {
                star_pi = Some(pi);
                pi += 1;
                star_si = si;
            } else if let Some(sp) = star_pi {
                pi = sp + 1;
                star_si += 1;
                si = star_si;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == star {
            pi += 1;
        }
        pi == p.len()
    }
    if pat.is_ascii() && s.is_ascii() {
        match_slice(pat.as_bytes(), s.as_bytes(), b'*', b'?')
    } else {
        let pc: Vec<char> = pat.chars().collect();
        let sc: Vec<char> = s.chars().collect();
        match_slice(&pc, &sc, '*', '?')
    }
}

/// `1h`, `30m`, `90s`, `500ms`, `2H`, or plain seconds.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let (num, unit) = s.split_at(
        s.find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(s.len()),
    );
    let n: f64 = num.parse().map_err(|_| format!("bad time `{s}`"))?;
    let secs = match unit.to_ascii_lowercase().as_str() {
        "" | "s" => n,
        "ms" => n / 1000.0,
        "m" => n * 60.0,
        "h" => n * 3600.0,
        "d" => n * 86400.0,
        _ => return Err(format!("bad time unit in `{s}`")),
    };
    Duration::try_from_secs_f64(secs).map_err(|_| format!("bad time `{s}`"))
}

/// True iff `expr` begins with `@(...)`, optionally preceded by `disable iff (...)`.
pub(super) fn has_leading_clock(expr: &str) -> bool {
    let is_id = |s: &str| {
        s.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let s = expr.trim_start();
    if s.starts_with('@') {
        return true;
    }
    let Some(r) = s.strip_prefix("disable").filter(|r| !is_id(r)) else {
        return false;
    };
    let Some(r) = r.trim_start().strip_prefix("iff").filter(|r| !is_id(r)) else {
        return false;
    };
    let r = r.trim_start();
    if !r.starts_with('(') {
        return false;
    }
    let mut depth = 0usize;
    for (idx, ch) in r.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' if depth == 1 => return r[idx + 1..].trim_start().starts_with('@'),
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inject_rtl_assert_assumptions_emits_all_multi_bad_and_rejects_justice() {
        assert!(has_leading_clock("@(posedge clk) a"));
        assert!(has_leading_clock("disable iff (!rst_n) @(posedge clk) a"));
        assert!(!has_leading_clock(
            "disable iff (rst) req |-> @(posedge clk_b) s_eventually gnt"
        ));
        assert!(!has_leading_clock("s_eventually gnt"));
        let btor = "1 sort bitvec 1\n2 input 1 top.x\n3 input 1 top.y\n\
            4 bad 2 top.a_multi\n5 bad 3 top.a_multi\n6 justice 1 2 top.a_live\n\
            ; informal-trace-outputs\n7 output 2 top.out_x\n";
        let out = elaborate::inject_rtl_assert_assumptions(
            btor,
            &[("top.a_multi".into(), "m_multi".into())],
        )
        .unwrap();
        assert!(out.contains("7 constraint -2 m_multi\n"), "{out}");
        assert!(out.contains("8 constraint -3 m_multi\n"), "{out}");
        assert!(out.contains("9 output 2 top.out_x\n"), "{out}");
        let err = elaborate::inject_rtl_assert_assumptions(
            btor,
            &[("top.a_live".into(), "m_live".into())],
        )
        .unwrap_err();
        assert!(
            err.contains("liveness") && err.contains("top.a_live"),
            "{err}"
        );
    }

    #[test]
    fn globs_and_durations() {
        assert!(glob("a_*", "a_le9"));
        assert!(!glob("a_?", "a_le9"));
        assert!(glob("", ""));
        assert!(!glob("", "a"));
        assert!(glob("*", ""));
        assert!(glob("***", ""));
        assert!(!glob("?", ""));
        assert!(glob("a?c*e", "abcde"));
        assert!(glob("a?c*e", "axce"));
        assert!(!glob("a?c*e", "acde"));
        // Adversarial backtracking pattern must terminate immediately.
        assert!(!glob("*a*a*a*a*a*a*a*a*a*a*b", &"a".repeat(64)));

        assert_eq!(parse_duration("1h").unwrap().as_secs(), 3600);
        assert_eq!(parse_duration("30M").unwrap().as_secs(), 1800);
        assert_eq!(parse_duration("45").unwrap().as_secs(), 45);
        assert_eq!(parse_duration("500ms").unwrap().as_millis(), 500);
        assert!(parse_duration("3x").is_err());
        assert!(parse_duration("1e300").is_err());
        assert!(parse_duration("100000000000000000000s").is_err());
        assert!(parse_duration("inf").is_err());
        assert!(parse_duration("NaN").is_err());
        assert!(parse_duration("-5s").is_err());
    }
}
