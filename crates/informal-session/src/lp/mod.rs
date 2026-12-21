//! Static Power-Intent & Structural Verification (Stages 1–2) and Low-Power Verification state for `Session`.

pub mod finder_bridge;
pub mod formal;
pub mod report;
pub mod rules;
pub mod static_gate_pg;
pub mod static_rtl;
pub mod static_upf;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use informal_upf::{
    glob, load_upf_files, resolve, ObjectFinder, PowerIntent, PstSat, PstWitness,
    ResolvedPowerIntent, SupplyLogicConstraint, UpfFileSpec, UpfLoc, UpfVersion,
    DEFAULT_VOLTAGE_TOL_UV,
};
use serde::{Deserialize, Serialize};

use crate::session::Session;
use finder_bridge::DesignFinder;

/// Low-power verification stage selector (`check_lp -stage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LpStage {
    /// Stage 1: standalone UPF/CPF power-intent and PST SAT checks.
    Upf,
    /// Stage 2: RTL + UPF static structural domain-crossing, isolation, LS, and retention checks.
    Rtl,
    /// Stage 3: Liberty-mapped gate netlist isolation, LS, retention, and AON checks.
    Netlist,
    /// Stage 4: physical power/ground (PG) pin connectivity checks.
    Pg,
    /// Stage 5: formal low-power AAG assertions, corruption proofs, and auto-waivers.
    Formal,
    /// Run all applicable stages for the loaded design.
    All,
}

impl LpStage {
    /// Parses a `-stage` CLI string into an [`LpStage`].
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "upf" => Ok(Self::Upf),
            "rtl" | "design" => Ok(Self::Rtl),
            "netlist" => Ok(Self::Netlist),
            "pg" => Ok(Self::Pg),
            "formal" => Ok(Self::Formal),
            "all" => Ok(Self::All),
            _ => Err(format!(
                "check_lp: invalid -stage `{s}` (expected upf|rtl|design|netlist|pg|formal|all)"
            )),
        }
    }

    /// Returns the canonical lowercase stage string.
    pub fn word(self) -> &'static str {
        match self {
            Self::Upf => "upf",
            Self::Rtl => "rtl",
            Self::Netlist => "netlist",
            Self::Pg => "pg",
            Self::Formal => "formal",
            Self::All => "all",
        }
    }
}

/// Severity level of a low-power verification finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LpSeverity {
    /// Signoff-blocking error.
    Error,
    /// Non-blocking warning requiring review.
    Warning,
    /// Informational diagnostic note.
    Note,
}

impl LpSeverity {
    /// Returns the canonical lowercase severity word.
    pub fn word(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Note => "note",
        }
    }
}

/// Lifecycle/signoff status of a [`LpViolation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LpStatus {
    /// Unwaived static violation.
    Open,
    /// Suppressed by a manual [`LpWaiver`].
    Waived,
    /// Suppressed by a sound closed-loop formal proof (`-prove_waivers`).
    FormallyWaived,
    /// Confirmed by a formal counterexample (`check_lp -stage formal` / `-prove_corruption`).
    #[serde(rename = "cex")]
    FormalCex,
}

impl LpStatus {
    /// Parses a `-status` CLI filter string into an [`LpStatus`].
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "waived" => Ok(Self::Waived),
            "formally_waived" => Ok(Self::FormallyWaived),
            "cex" | "formal_cex" => Ok(Self::FormalCex),
            _ => Err(format!(
                "report_lp: invalid -status `{s}` (expected open|waived|formally_waived|cex)"
            )),
        }
    }

    /// Returns the canonical lowercase status word (`"open"`, `"waived"`, `"formally_waived"`, or `"cex"`).
    pub fn word(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Waived => "waived",
            Self::FormallyWaived => "formally_waived",
            Self::FormalCex => "cex",
        }
    }
}

/// Proof provenance metadata recorded when a static violation is formally auto-waived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LpAutoFormalMeta {
    /// Winning formal engine name.
    pub engine: String,
    /// Proof wall-clock duration in milliseconds.
    pub ms: u64,
    /// Active environment assumptions in force during the proof.
    pub assumptions: Vec<String>,
    /// Active cut points (`stopat`) in force during the proof.
    pub stopats: Vec<String>,
    /// Active reset expression during the proof, if any.
    pub reset: Option<String>,
    /// Formal task name under which the proof ran.
    pub task: String,
}

/// One static or formal low-power verification violation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LpViolation {
    /// Sequential 1-based violation identifier.
    pub id: usize,
    /// Canonical rule identifier from [`rules::RULES`].
    pub rule_id: String,
    /// Violation severity.
    pub severity: LpSeverity,
    /// Stage that produced this violation (`"upf"`, `"rtl"`, `"netlist"`, `"pg"`, `"formal"`).
    pub stage: String,
    /// Optional source power domain name.
    pub domain_src: Option<String>,
    /// Optional destination power domain name.
    pub domain_dst: Option<String>,
    /// Signal, port, pin, or UPF object path associated with the violation.
    pub signal: String,
    /// Bit width of the affected bus or signal.
    pub width_bits: u32,
    /// Number of raw bit/net crossings grouped into this violation.
    pub raw_crossings: usize,
    /// Human-readable diagnostic explanation.
    pub message: String,
    /// Optional UPF/CPF source file location.
    pub upf_loc: Option<UpfLoc>,
    /// Optional RTL or netlist source location string.
    pub rtl_loc: Option<String>,
    /// Optional PST SAT witness demonstrating the offending power state combination.
    pub pst_witness: Option<PstWitness>,
    /// Current signoff status (`Open`, `Waived`, `FormallyWaived`, or `FormalCex`).
    pub status: LpStatus,
    /// Matching manual waiver ID when `status` is [`LpStatus::Waived`].
    pub waiver_id: Option<usize>,
    /// Associated formal property name for formal checks or auto-waivers.
    pub formal_prop: Option<String>,
    /// Path to replayed counterexample VCD when `status` is [`LpStatus::FormalCex`].
    pub trace: Option<String>,
    /// Formal proof provenance when `status` is [`LpStatus::FormallyWaived`].
    pub auto_formal_meta: Option<LpAutoFormalMeta>,
}

/// Manual waiver rule matching low-power violations by rule, signal, and domain globs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LpWaiver {
    /// Unique waiver identifier.
    pub id: usize,
    /// Glob pattern matched against [`LpViolation::rule_id`].
    pub rule_glob: String,
    /// Optional glob pattern matched against [`LpViolation::signal`].
    pub signal_glob: Option<String>,
    /// Optional glob pattern matched against [`LpViolation::domain_src`].
    pub src_domain: Option<String>,
    /// Optional glob pattern matched against [`LpViolation::domain_dst`].
    pub dst_domain: Option<String>,
    /// Optional human justification note.
    pub comment: Option<String>,
}

impl LpWaiver {
    /// Returns true if violation `v` satisfies every active pattern in this waiver.
    pub fn matches(&self, v: &LpViolation) -> bool {
        if !glob(&self.rule_glob, &v.rule_id) {
            return false;
        }
        if let Some(ref sig_pat) = self.signal_glob {
            if !glob(sig_pat, &v.signal) {
                return false;
            }
        }
        if let Some(ref sd_pat) = self.src_domain {
            match v.domain_src.as_deref() {
                Some(sd) if glob(sd_pat, sd) => {}
                _ => return false,
            }
        }
        if let Some(ref dd_pat) = self.dst_domain {
            match v.domain_dst.as_deref() {
                Some(dd) if glob(dd_pat, dd) => {}
                _ => return false,
            }
        }
        true
    }
}

/// Record of one loaded UPF or CPF power-intent file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LpLoadSpec {
    /// Path to the UPF/CPF file.
    pub path: PathBuf,
    /// Optional hierarchical scope passed via `-scope`.
    pub scope: Option<String>,
    /// Optional explicit UPF version override (`-version`).
    pub version: Option<UpfVersion>,
    /// True when loaded as CPF instead of IEEE 1801 UPF.
    pub is_cpf: bool,
}

/// Performance and crossing-compression telemetry from static LP checks.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LpBenchStats {
    /// Time spent constructing the structural netlist graph, in milliseconds.
    pub struct_graph_build_ms: f64,
    /// Time spent building the PST SAT solver, in milliseconds.
    pub pst_sat_build_ms: f64,
    /// Stage 1 UPF check wall time, in milliseconds.
    pub stage1_ms: f64,
    /// Stage 2 RTL structural check wall time, in milliseconds.
    pub stage2_ms: f64,
    /// Number of CNF variables in the PST SAT encoding.
    pub cnf_vars: usize,
    /// Number of CNF clauses in the PST SAT encoding.
    pub cnf_clauses: usize,
    /// Raw individual bit/net crossing edge count before grouping.
    pub raw_crossings: usize,
    /// Grouped bus-level crossing count after compression.
    pub grouped_crossings: usize,
    /// Ratio `raw_crossings / grouped_crossings`.
    pub compression_ratio: f64,
}

/// Options controlling [`check_lp`] execution.
#[derive(Debug, Clone)]
pub struct CheckLpOpts {
    /// Target verification stage.
    pub stage: LpStage,
    /// Voltage comparison tolerance in microvolts for level-shifter checks.
    pub tol_uv: i64,
    /// Run exact 2-copy formal corruption propagation proofs (`-prove_corruption`).
    pub prove_corruption: bool,
    /// Run closed-loop formal auto-waiver proofs on open Stage 2 violations (`-prove_waivers`).
    pub prove_waivers: bool,
    /// Run power-aware Sequential Equivalence Checking (`-sec`).
    pub sec: bool,
    /// Run power-aware combinational LEC (`-lec`).
    pub lec: bool,
}

impl Default for CheckLpOpts {
    fn default() -> Self {
        Self {
            stage: LpStage::All,
            tol_uv: DEFAULT_VOLTAGE_TOL_UV,
            prove_corruption: false,
            prove_waivers: false,
            sec: false,
            lec: false,
        }
    }
}

/// Persistent low-power verification state stored on [`Session`].
#[derive(Serialize)]
pub struct LpState {
    /// Loaded UPF/CPF file specifications.
    pub upf_files: Vec<LpLoadSpec>,
    /// Loaded Liberty `.lib` file paths.
    pub liberty_files: Vec<PathBuf>,
    /// Merged Liberty standard-cell database, if loaded.
    #[serde(skip)]
    pub liberty: Option<Arc<informal_liberty::LibertyDb>>,
    /// Parsed raw UPF/CPF power intent, if loaded.
    #[serde(skip)]
    pub intent: Option<PowerIntent>,
    /// Design-resolved UPF power intent, if resolved.
    #[serde(skip)]
    pub resolved: Option<ResolvedPowerIntent>,
    /// Cached PST consistency verdict (`Some(true)` if legal states are satisfiable).
    pub pst_consistent: Option<bool>,
    /// Supply-logic constraints exported from the PST SAT model.
    #[serde(skip)]
    pub logic_constraints: Vec<SupplyLogicConstraint>,
    /// Active manual low-power waivers.
    pub waivers: Vec<LpWaiver>,
    /// Next sequential waiver ID to allocate.
    pub next_waiver_id: usize,
    /// Violations produced by the latest static and formal LP runs.
    pub violations: Vec<LpViolation>,
    /// Stage labels executed in the current session.
    pub stages_run: Vec<String>,
    /// Performance benchmark statistics from the most recent static run.
    pub last_stats: Option<LpBenchStats>,
}

impl Default for LpState {
    fn default() -> Self {
        Self {
            upf_files: Vec::new(),
            liberty_files: Vec::new(),
            liberty: None,
            intent: None,
            resolved: None,
            pst_consistent: None,
            logic_constraints: Vec::new(),
            waivers: Vec::new(),
            next_waiver_id: 1,
            violations: Vec::new(),
            stages_run: Vec::new(),
            last_stats: None,
        }
    }
}

impl LpState {
    /// Returns true if no UPF files, Liberty libraries, waivers, or violations are loaded.
    pub fn is_empty(&self) -> bool {
        self.upf_files.is_empty()
            && self.liberty_files.is_empty()
            && self.waivers.is_empty()
            && self.violations.is_empty()
    }

    /// Clears resolved power intent, violations, stages, and stats while keeping loaded files and waivers.
    pub fn clear_results(&mut self) {
        self.resolved = None;
        self.pst_consistent = None;
        self.logic_constraints.clear();
        self.violations.clear();
        self.stages_run.clear();
        self.last_stats = None;
    }

    /// Invalidates design-dependent low-power results after re-elaboration or design changes.
    pub fn invalidate_design(&mut self) {
        self.resolved = None;
        self.pst_consistent = None;
        self.logic_constraints.clear();
        self.violations.clear();
        self.stages_run.clear();
        self.last_stats = None;
    }

    /// Reverts all [`LpStatus::FormallyWaived`] violations back to open (and re-applies manual waivers).
    pub fn invalidate_formal_waivers(&mut self) {
        for v in &mut self.violations {
            if v.status == LpStatus::FormallyWaived {
                v.status = LpStatus::Open;
                v.auto_formal_meta = None;
            }
        }
        self.reapply_waivers();
    }

    /// Adds a manual [`LpWaiver`], reapplies waivers to existing violations, and returns the new waiver ID.
    pub fn add_waiver(
        &mut self,
        rule_glob: String,
        signal_glob: Option<String>,
        src_domain: Option<String>,
        dst_domain: Option<String>,
        comment: Option<String>,
    ) -> usize {
        let id = self.next_waiver_id.max(1);
        self.next_waiver_id = id + 1;
        self.waivers.push(LpWaiver {
            id,
            rule_glob,
            signal_glob,
            src_domain,
            dst_domain,
            comment,
        });
        self.reapply_waivers();
        id
    }

    /// Removes manual waiver `id` and reapplies remaining waivers, returning true if it existed.
    pub fn remove_waiver(&mut self, id: usize) -> bool {
        let before = self.waivers.len();
        self.waivers.retain(|w| w.id != id);
        if self.waivers.len() == before {
            return false;
        }
        self.reapply_waivers();
        true
    }

    /// Re-evaluates all manual waivers against open and previously waived violations.
    pub fn reapply_waivers(&mut self) {
        for v in &mut self.violations {
            if v.status == LpStatus::Waived {
                v.status = LpStatus::Open;
                v.waiver_id = None;
            }
            if v.status == LpStatus::Open {
                if let Some(w) = self.waivers.iter().find(|w| w.matches(v)) {
                    v.status = LpStatus::Waived;
                    v.waiver_id = Some(w.id);
                }
            }
        }
    }
}

/// Loads a UPF or CPF file into `s.lp`, resolving immediately against the live
/// elaborated design if present (or standalone if not yet elaborated).
pub fn load_upf(
    s: &mut Session,
    path: &Path,
    scope: Option<&str>,
    version: Option<UpfVersion>,
    is_cpf: bool,
) -> Result<(), String> {
    if !path.is_file() {
        return Err(format!("load_upf: file not found: {}", path.display()));
    }
    let finder = Arc::new(DesignFinder::from_session(s));
    let spec = LpLoadSpec {
        path: path.to_path_buf(),
        scope: scope.map(String::from),
        version,
        is_cpf,
    };
    let next_specs = if scope.is_none() {
        vec![spec]
    } else {
        let mut v = s.lp.upf_files.clone();
        v.push(spec);
        v
    };
    let upf_specs: Vec<UpfFileSpec> = next_specs
        .iter()
        .map(|sp| UpfFileSpec {
            path: sp.path.clone(),
            scope: sp.scope.clone(),
            version: sp.version,
            is_cpf: sp.is_cpf,
        })
        .collect();
    let mut intent =
        load_upf_files(&upf_specs, finder.clone()).map_err(|e| format!("load_upf: {e}"))?;

    let resolved = resolve(&mut intent, finder.as_ref());
    s.lp.upf_files = next_specs;
    s.lp.intent = Some(intent);
    s.lp.resolved = Some(resolved);
    s.lp.pst_consistent = None;
    s.lp.logic_constraints.clear();
    s.lp.violations.clear();
    s.lp.stages_run.clear();
    s.lp.last_stats = None;
    Ok(())
}

/// Parses `.lib` file(s) via `informal-liberty` and merges them into `s.lp.liberty`.
pub fn read_liberty(s: &mut Session, paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Err("read_liberty: at least one .lib path is required".to_string());
    }
    let mut db = s.lp.liberty.as_deref().cloned().unwrap_or_default();
    for p in paths {
        if !p.is_file() {
            return Err(format!("read_liberty: file not found: {}", p.display()));
        }
        db.merge_file(p).map_err(|e| e.to_string())?;
    }
    for p in paths {
        if !s.lp.liberty_files.contains(p) {
            s.lp.liberty_files.push(p.clone());
        }
    }
    s.lp.liberty = Some(Arc::new(db));
    Ok(())
}

/// Runs static power-intent/structural and formal Low-Power checks for `opts`.
pub fn check_lp(s: &mut Session, opts: &CheckLpOpts) -> Result<(), String> {
    if s.lp.upf_files.is_empty() && s.lp.intent.is_none() {
        return Err("check_lp: no UPF/CPF loaded; run `load_upf` first".to_string());
    }
    if opts.sec
        || opts.lec
        || opts.prove_corruption
        || opts.prove_waivers
        || opts.stage == LpStage::Formal
    {
        return formal::run_formal_lp(s, opts);
    }
    match opts.stage {
        LpStage::Upf => {
            let t0 = Instant::now();
            let finder = DesignFinder::from_session(s);
            let resolved = ensure_resolved_with_finder(s, &finder)?;
            let t_sat = Instant::now();
            let mut sat = PstSat::build_with_width_provider(&resolved, opts.tol_uv, &finder);
            let pst_sat_build_ms = t_sat.elapsed().as_secs_f64() * 1000.0;
            let (cnf_vars, cnf_clauses) = sat.cnf_stats();
            let mut violations = static_upf::run_stage1(&resolved, &mut sat);
            for (idx, v) in violations.iter_mut().enumerate() {
                v.id = idx + 1;
            }
            let stage1_ms = t0.elapsed().as_secs_f64() * 1000.0;
            s.lp.pst_consistent = Some(sat.is_state_space_consistent());
            s.lp.logic_constraints = sat.export_logic_constraints();
            s.lp.resolved = Some(resolved);
            s.lp.violations = violations;
            s.lp.stages_run = vec!["upf".to_string()];
            s.lp.last_stats = Some(LpBenchStats {
                pst_sat_build_ms,
                stage1_ms,
                cnf_vars,
                cnf_clauses,
                ..LpBenchStats::default()
            });
            s.lp.reapply_waivers();
            Ok(())
        }
        LpStage::Rtl | LpStage::All => {
            let is_gate_netlist = s.lp.liberty.as_deref().is_some_and(|lib| {
                s.struct_graph()
                    .is_some_and(|g| static_gate_pg::has_liberty_instances(g, lib))
            });
            if is_gate_netlist {
                static_gate_pg::run_design_gate_pg(s, opts)
            } else if opts.stage == LpStage::All && !s.clocks.is_empty() {
                formal::run_formal_lp(s, opts)
            } else {
                static_rtl::run_stage2(s, opts)
            }
        }
        LpStage::Netlist => static_gate_pg::run_stage3_netlist(s, opts),
        LpStage::Pg => static_gate_pg::run_stage4_pg(s, opts),
        LpStage::Formal => formal::run_formal_lp(s, opts),
    }
}

pub(crate) fn ensure_resolved_with_finder(
    s: &mut Session,
    finder: &DesignFinder,
) -> Result<ResolvedPowerIntent, String> {
    if let Some(ref resolved) = s.lp.resolved {
        if resolved.has_design == finder.has_design() {
            return Ok(resolved.clone());
        }
    }
    if !s.lp.upf_files.is_empty() {
        let f_arc = Arc::new(finder.clone());
        let upf_specs: Vec<UpfFileSpec> =
            s.lp.upf_files
                .iter()
                .map(|sp| UpfFileSpec {
                    path: sp.path.clone(),
                    scope: sp.scope.clone(),
                    version: sp.version,
                    is_cpf: sp.is_cpf,
                })
                .collect();
        let mut intent = load_upf_files(&upf_specs, f_arc).map_err(|e| format!("check_lp: {e}"))?;
        let resolved = resolve(&mut intent, finder);
        s.lp.intent = Some(intent);
        return Ok(resolved);
    }
    let mut intent =
        s.lp.intent
            .clone()
            .ok_or_else(|| "check_lp: no UPF/CPF loaded".to_string())?;
    Ok(resolve(&mut intent, finder))
}
