//! Batched mutant Sequential Equivalence Checking (`check_sec -mutants`).

use super::prove::prove_sec_from_btor_timed;
use super::{tick_reset_for_clocks, SecSetup, SecStatus};
use crate::session::Session;
use informal_engine::EngineKind;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// JSON schema version for batched mutant SEC reports (`check_sec -mutants`).
pub const SEC_BATCH_REPORT_SCHEMA_VERSION: &str = "svfault.sec_batch_report/1";

fn default_lec_first() -> bool {
    true
}

fn default_trim_ratio() -> f64 {
    0.20
}

/// One mutant entry inside a [`MutantBatchSpec`] JSON manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutantBatchEntry {
    /// Numeric mutant identifier from the fault-injection campaign.
    pub id: u32,
    /// Path to the mutated SystemVerilog implementation file.
    pub imp_file: String,
    /// Optional mutation operator tag for reporting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
}

/// JSON-deserializable specification for a batched mutant SEC run (`check_sec -mutants`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutantBatchSpec {
    /// Top module name shared by the golden spec and every mutant.
    pub top_module: String,
    /// Path to the golden reference SystemVerilog file.
    pub spec_file: String,
    /// Optional clock signal name.
    #[serde(default)]
    pub clock: Option<String>,
    /// Optional reset expression applied during sequential equivalence checks.
    #[serde(default)]
    pub reset_expr: Option<String>,
    /// Optional environment assumptions applied to the Tier-2 SEC stage.
    #[serde(default)]
    pub assumes: Vec<String>,
    /// When true, runs Tier-1 combinational LEC before falling back to Tier-2 SEC.
    #[serde(default = "default_lec_first")]
    pub lec_first: bool,
    /// Fraction of active mutants resolved before logging a trim-round checkpoint.
    #[serde(default = "default_trim_ratio")]
    pub trim_ratio: f64,
    /// Optional per-check timeout in seconds.
    #[serde(default)]
    pub time_limit_secs: Option<u64>,
    /// List of mutant entries to classify.
    pub mutants: Vec<MutantBatchEntry>,
}

/// Per-mutant formal equivalence verdict in a [`MutantBatchReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutantSecVerdict {
    /// Mutant identifier matching [`MutantBatchEntry::id`].
    pub id: u32,
    /// `"eq_lec_strict" | "eq_sec_strict" | "eq_sec_env" | "non_equiv_cex" | "undetermined"`.
    pub verdict: String,
    /// `"tier1_lec" | "tier2_bmc" | "tier2_sec"`.
    pub stage: String,
    /// Name of the deciding verification engine, if any.
    pub engine: Option<String>,
    /// Counterexample depth in clock cycles when `verdict` is `"non_equiv_cex"`.
    pub cex_depth: Option<usize>,
    /// Path to the replayed counterexample VCD, if generated.
    pub cex_vcd_path: Option<String>,
    /// Assumptions active when proving `"eq_sec_env"`.
    pub assume_core: Vec<String>,
    /// Total elapsed classification time in milliseconds.
    pub elapsed_ms: u64,
}

/// Top-level `svfault.sec_batch_report/1` report returned by [`run_mutant_batch`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutantBatchReport {
    /// Schema version string ([`SEC_BATCH_REPORT_SCHEMA_VERSION`]).
    pub schema_version: String,
    /// Top module name verified across the batch.
    pub top_module: String,
    /// Path to the golden reference file.
    pub spec_file: String,
    /// Total number of mutants evaluated.
    pub total: usize,
    /// Count of mutants proved equivalent by Tier-1 strict combinational LEC.
    pub eq_lec_strict: usize,
    /// Count of mutants proved equivalent by Tier-2 strict unbounded SEC.
    pub eq_sec_strict: usize,
    /// Count of mutants proved equivalent under environment assumptions.
    pub eq_sec_env: usize,
    /// Count of mutants falsified with a counterexample.
    pub non_equiv_cex: usize,
    /// Count of mutants that remained undetermined.
    pub undetermined: usize,
    /// Number of dynamic trim checkpoints triggered during Tier-2 execution.
    pub trim_rounds: usize,
    /// Individual mutant verdicts in manifest order.
    pub results: Vec<MutantSecVerdict>,
}

/// Optional CLI/runtime overrides for [`run_mutant_batch_with_options`].
#[derive(Debug, Clone, Default)]
pub struct MutantBatchOptions {
    /// When `true`, run Tier-1 combinational LEC only (unresolved mutants stay
    /// `"undetermined"` in `"tier1_lec"`, never falsely pruned as non-equivalent).
    pub lec_only: bool,
    /// Override `spec.lec_first` when `Some`.
    pub lec_first_override: Option<bool>,
    /// Override `spec.trim_ratio` when `Some`.
    pub trim_ratio_override: Option<f64>,
    /// Override `spec.time_limit_secs` when `Some`.
    pub time_limit_override: Option<Duration>,
    /// Base directory for resolving relative `spec_file` / `imp_file` paths.
    pub base_dir: Option<PathBuf>,
}

fn is_unbounded_prover(s: &Session, engine_name: Option<&str>) -> bool {
    let Some(name) = engine_name else {
        return false;
    };
    if let Some(eng) = s.engines.iter().find(|e| e.name() == name) {
        let caps = eng.capabilities();
        return caps.proves && caps.kind != EngineKind::Bmc;
    }
    let lower = name.to_ascii_lowercase();
    !lower.contains("bmc") && !lower.contains("swarm")
}

fn is_bmc_engine(s: &Session, engine_name: Option<&str>) -> bool {
    let Some(name) = engine_name else {
        return false;
    };
    if let Some(eng) = s.engines.iter().find(|e| e.name() == name) {
        return eng.capabilities().kind == EngineKind::Bmc;
    }
    name.to_ascii_lowercase().contains("bmc")
}

fn format_sec_assumptions(assumptions: &[String], clk_sig: Option<&str>) -> Vec<(String, String)> {
    assumptions
        .iter()
        .enumerate()
        .map(|(idx, expr)| {
            let trimmed = expr.trim();
            let full = if trimmed.starts_with("assume ") {
                trimmed.to_string()
            } else if trimmed.starts_with("@(") {
                format!("assume property ({trimmed})")
            } else if let Some(clk) = clk_sig {
                format!("assume property (@(posedge {clk}) ({trimmed}))")
            } else {
                format!("assume property ({trimmed})")
            };
            (format!("_sec_assume_{idx}"), full)
        })
        .collect()
}

fn resolve_batch_path(raw: &str, base_dir: Option<&Path>) -> PathBuf {
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        return p;
    }
    if let Some(dir) = base_dir {
        let joined = dir.join(&p);
        if joined.exists() {
            return std::path::absolute(&joined).unwrap_or(joined);
        }
    }
    std::path::absolute(&p).unwrap_or(p)
}

fn with_temp_workdir<T>(s: &mut Session, workdir: PathBuf, f: impl FnOnce(&mut Session) -> T) -> T {
    let prev = std::mem::replace(&mut s.workdir, workdir);
    let res = f(s);
    s.workdir = prev;
    res
}

fn compile_mutant_design(
    s: &Session,
    imp_path: &Path,
    preferred_top: &str,
) -> Result<(Arc<informal_svlang::CompiledDesign>, String), String> {
    let mut req = informal_svlang::Request {
        files: vec![imp_path.to_path_buf()],
        top: (!preferred_top.is_empty()).then(|| preferred_top.to_string()),
        skip_initial_checks: s.design.skip_initial_checks,
        isunknown_is_false: s.design.isunknown_is_false,
        strict_case_eq: s.design.strict_case_eq,
        ..Default::default()
    };
    if let Ok(cd) = informal_svlang::compile_cached(None, &req) {
        let d = informal_svlang::design_from_compiled(&cd, &req);
        if d.errors().next().is_none() {
            let top = if !preferred_top.is_empty() {
                preferred_top.to_string()
            } else {
                match d.tops.as_slice() {
                    [t] => t.clone(),
                    tops => {
                        return Err(format!(
                            "ambiguous mutant top module {tops:?} in {}",
                            imp_path.display()
                        ))
                    }
                }
            };
            return Ok((cd, top));
        }
    }
    // Fallback: mutant file may define a renamed top module (e.g. `dut_m1`).
    req.top = None;
    let cd = informal_svlang::compile_cached(None, &req)
        .map_err(|e| format!("mutant compile failed ({}): {e}", imp_path.display()))?;
    let d = informal_svlang::design_from_compiled(&cd, &req);
    let errs: Vec<String> = d.errors().take(5).map(|e| e.to_string()).collect();
    if !errs.is_empty() {
        return Err(format!(
            "mutant compile errors ({}): {}",
            imp_path.display(),
            errs.join("; ")
        ));
    }
    match d.tops.as_slice() {
        [t] => Ok((cd, t.clone())),
        tops => Err(format!(
            "ambiguous mutant top module {tops:?} in {}",
            imp_path.display()
        )),
    }
}

/// Run two-tier batched mutant equivalence checking with default options.
pub fn run_mutant_batch(
    s: &mut Session,
    spec: &MutantBatchSpec,
) -> Result<MutantBatchReport, String> {
    run_mutant_batch_with_options(s, spec, &MutantBatchOptions::default())
}

/// Run two-tier batched mutant equivalence checking (Tier-1 combinational LEC
/// followed by Tier-2 sequential SEC with trimming cadence and witness export).
pub fn run_mutant_batch_with_options(
    s: &mut Session,
    spec: &MutantBatchSpec,
    opts: &MutantBatchOptions,
) -> Result<MutantBatchReport, String> {
    let lec_first = if opts.lec_only {
        true
    } else {
        opts.lec_first_override.unwrap_or(spec.lec_first)
    };
    let trim_ratio = opts.trim_ratio_override.unwrap_or(spec.trim_ratio);
    if !trim_ratio.is_finite() || trim_ratio <= 0.0 || trim_ratio > 1.0 {
        return Err(format!(
            "check_sec -mutants: trim_ratio `{trim_ratio}` must be in (0.0, 1.0]"
        ));
    }
    let timeout_override = opts
        .time_limit_override
        .or_else(|| spec.time_limit_secs.map(Duration::from_secs));

    let spec_path = resolve_batch_path(&spec.spec_file, opts.base_dir.as_deref());
    let clk_list: Vec<(String, u32, u32)> = match spec.clock.as_deref().map(str::trim) {
        Some(c) if !c.is_empty() => vec![(c.to_string(), 1, 0)],
        _ => s
            .clocks
            .iter()
            .map(|c| (c.signal.clone(), c.factor, c.phase))
            .collect(),
    };
    let effective_reset = spec
        .reset_expr
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(String::from)
        .or_else(|| s.reset.clone());

    let preferred_top = spec.top_module.trim();
    let req_spec_init = informal_svlang::Request {
        files: vec![spec_path.clone()],
        top: (!preferred_top.is_empty()).then(|| preferred_top.to_string()),
        skip_initial_checks: s.design.skip_initial_checks,
        isunknown_is_false: s.design.isunknown_is_false,
        strict_case_eq: s.design.strict_case_eq,
        ..Default::default()
    };
    let spec_cd = informal_svlang::compile_cached(None, &req_spec_init)
        .map_err(|e| format!("check_sec -mutants (spec compile errors):\nerror: {e}"))?;
    let d_spec_init = informal_svlang::design_from_compiled(&spec_cd, &req_spec_init);
    let spec_errs: Vec<String> = d_spec_init
        .errors()
        .take(10)
        .map(|e| e.to_string())
        .collect();
    if !spec_errs.is_empty() {
        return Err(format!(
            "check_sec -mutants (spec compile errors):\n{}",
            spec_errs.join("\n")
        ));
    }
    let spec_top = if !preferred_top.is_empty() {
        preferred_top.to_string()
    } else {
        match d_spec_init.tops.as_slice() {
            [t] => t.clone(),
            tops => {
                return Err(format!(
                    "check_sec -mutants: ambiguous spec top module {tops:?}; set `top_module`"
                ))
            }
        }
    };

    let n = spec.mutants.len();
    let mut verdicts: Vec<Option<MutantSecVerdict>> = vec![None; n];
    let mut cached_mutants: Vec<Option<(Arc<informal_svlang::CompiledDesign>, String)>> =
        vec![None; n];
    let mut elapsed_before_stage2: Vec<u64> = vec![0; n];
    let mut stage2_indices: Vec<usize> = Vec::new();
    let orig_workdir = s.workdir.clone();
    std::fs::create_dir_all(&orig_workdir).map_err(|e| format!("check_sec -mutants: {e}"))?;

    // Stage 1: Tier-1 combinational LEC (only when `lec_first` and `assumes.is_empty()`).
    let run_stage1 = lec_first && spec.assumes.is_empty();
    if run_stage1 && n > 0 {
        let req_spec_lec = informal_svlang::Request {
            files: vec![spec_path.clone()],
            top: Some(spec_top.clone()),
            trace_outputs: true,
            clocks: clk_list.clone(),
            reset: None,
            skip_initial_checks: s.design.skip_initial_checks,
            isunknown_is_false: s.design.isunknown_is_false,
            strict_case_eq: s.design.strict_case_eq,
            ..Default::default()
        };
        let l_spec_lec = informal_svlang::lower_from_compiled(&spec_cd, &req_spec_lec);
        if !l_spec_lec.ok {
            return Err(format!(
                "check_sec -mutants (spec LEC lower failed): {}",
                l_spec_lec.errors.join("; ")
            ));
        }
        let d_spec_lec = informal_svlang::design_from_compiled(&spec_cd, &req_spec_lec);

        for (idx, entry) in spec.mutants.iter().enumerate() {
            if s.stop.load(Ordering::Relaxed) {
                verdicts[idx] = Some(MutantSecVerdict {
                    id: entry.id,
                    verdict: "undetermined".into(),
                    stage: "tier1_lec".into(),
                    engine: None,
                    cex_depth: None,
                    cex_vcd_path: None,
                    assume_core: Vec::new(),
                    elapsed_ms: 0,
                });
                continue;
            }
            let t0 = Instant::now();
            let imp_path = resolve_batch_path(&entry.imp_file, opts.base_dir.as_deref());
            let compiled = compile_mutant_design(s, &imp_path, &spec_top);
            let mut lec_proven: Option<Option<String>> = None;
            if let Ok((imp_cd, imp_top)) = compiled {
                let req_imp_lec = informal_svlang::Request {
                    files: vec![imp_path.clone()],
                    top: Some(imp_top.clone()),
                    trace_outputs: true,
                    clocks: clk_list.clone(),
                    reset: None,
                    skip_initial_checks: s.design.skip_initial_checks,
                    isunknown_is_false: s.design.isunknown_is_false,
                    strict_case_eq: s.design.strict_case_eq,
                    ..Default::default()
                };
                let l_imp_lec = informal_svlang::lower_from_compiled(&imp_cd, &req_imp_lec);
                let d_imp_lec = informal_svlang::design_from_compiled(&imp_cd, &req_imp_lec);
                cached_mutants[idx] = Some((imp_cd, imp_top.clone()));

                if l_imp_lec.ok {
                    let lec_setup = SecSetup {
                        spec_files: vec![spec_path.clone()],
                        spec_top: Some(spec_top.clone()),
                        imp_files: vec![imp_path],
                        imp_top: Some(imp_top.clone()),
                        clock: spec.clock.clone(),
                        reset: None,
                        lec: true,
                        ..Default::default()
                    };
                    let lec_dir = orig_workdir.join(format!("sec_mutant_{}_lec", entry.id));
                    let res = with_temp_workdir(s, lec_dir.clone(), |sess| {
                        prove_sec_from_btor_timed(
                            sess,
                            &lec_setup,
                            &spec_top,
                            &imp_top,
                            &d_spec_lec,
                            &d_imp_lec,
                            &l_spec_lec.btor2,
                            &l_imp_lec.btor2,
                            l_spec_lec.half_cycle,
                            l_imp_lec.half_cycle,
                            None,
                            timeout_override,
                        )
                    });
                    let _ = std::fs::remove_dir_all(&lec_dir);
                    if let Ok(checks) = res {
                        if !checks.is_empty()
                            && checks.iter().all(|c| {
                                c.status == SecStatus::Proven
                                    && is_unbounded_prover(s, c.engine.as_deref())
                            })
                        {
                            let eng = checks.iter().find_map(|c| c.engine.clone());
                            lec_proven = Some(eng);
                        }
                    }
                }
            } else if let Err(err) = compiled {
                s.log(&format!(
                    "check_sec -mutants: mutant {} Tier-1 compile failed: {err}",
                    entry.id
                ));
            }

            let ms = t0.elapsed().as_millis() as u64;
            if let Some(eng) = lec_proven {
                verdicts[idx] = Some(MutantSecVerdict {
                    id: entry.id,
                    verdict: "eq_lec_strict".into(),
                    stage: "tier1_lec".into(),
                    engine: eng,
                    cex_depth: None,
                    cex_vcd_path: None,
                    assume_core: Vec::new(),
                    elapsed_ms: ms,
                });
            } else if opts.lec_only {
                // Soundness invariant: SAT or unknown in Tier-1 LEC is NEVER pruned as non_equiv_cex.
                verdicts[idx] = Some(MutantSecVerdict {
                    id: entry.id,
                    verdict: "undetermined".into(),
                    stage: "tier1_lec".into(),
                    engine: None,
                    cex_depth: None,
                    cex_vcd_path: None,
                    assume_core: Vec::new(),
                    elapsed_ms: ms,
                });
            } else {
                elapsed_before_stage2[idx] = ms;
                stage2_indices.push(idx);
            }
        }
    } else if opts.lec_only {
        // `-lec` requested with non-empty `assumes`: cannot soundly classify `eq_lec_strict`.
        for (idx, entry) in spec.mutants.iter().enumerate() {
            verdicts[idx] = Some(MutantSecVerdict {
                id: entry.id,
                verdict: "undetermined".into(),
                stage: "tier1_lec".into(),
                engine: None,
                cex_depth: None,
                cex_vcd_path: None,
                assume_core: Vec::new(),
                elapsed_ms: 0,
            });
        }
    } else {
        stage2_indices.extend(0..n);
    }

    // Stage 2: Tier-2 sequential SEC + periodic trimming cadence.
    let mut trim_rounds: usize = 0;
    if !opts.lec_only && !stage2_indices.is_empty() {
        let tick = tick_reset_for_clocks(&clk_list, effective_reset.is_some());
        let spec_props =
            format_sec_assumptions(&spec.assumes, clk_list.first().map(|c| c.0.as_str()));
        let req_spec_sec = informal_svlang::Request {
            files: vec![spec_path.clone()],
            top: Some(spec_top.clone()),
            trace_outputs: true,
            clocks: clk_list.clone(),
            properties: spec_props,
            reset: effective_reset.clone(),
            tick: tick.clone(),
            skip_initial_checks: s.design.skip_initial_checks,
            isunknown_is_false: s.design.isunknown_is_false,
            strict_case_eq: s.design.strict_case_eq,
            ..Default::default()
        };
        let l_spec_sec = informal_svlang::lower_from_compiled(&spec_cd, &req_spec_sec);
        if !l_spec_sec.ok {
            return Err(format!(
                "check_sec -mutants (spec SEC lower failed): {}",
                l_spec_sec.errors.join("; ")
            ));
        }
        let d_spec_sec = informal_svlang::design_from_compiled(&spec_cd, &req_spec_sec);

        let mut active_at_round_start = stage2_indices.len();
        let mut resolved_since_trim: usize = 0;

        for (pos, &idx) in stage2_indices.iter().enumerate() {
            let entry = &spec.mutants[idx];
            if s.stop.load(Ordering::Relaxed) {
                verdicts[idx] = Some(MutantSecVerdict {
                    id: entry.id,
                    verdict: "undetermined".into(),
                    stage: "tier2_sec".into(),
                    engine: None,
                    cex_depth: None,
                    cex_vcd_path: None,
                    assume_core: Vec::new(),
                    elapsed_ms: elapsed_before_stage2[idx],
                });
                continue;
            }

            let t0 = Instant::now();
            let imp_path = resolve_batch_path(&entry.imp_file, opts.base_dir.as_deref());
            let compiled = match cached_mutants[idx].take() {
                Some(pair) => Ok(pair),
                None => compile_mutant_design(s, &imp_path, &spec_top),
            };

            let verdict_entry = match compiled {
                Err(err) => {
                    s.log(&format!(
                        "check_sec -mutants: mutant {} compile failed: {err}",
                        entry.id
                    ));
                    MutantSecVerdict {
                        id: entry.id,
                        verdict: "undetermined".into(),
                        stage: "tier2_sec".into(),
                        engine: None,
                        cex_depth: None,
                        cex_vcd_path: None,
                        assume_core: Vec::new(),
                        elapsed_ms: elapsed_before_stage2[idx] + t0.elapsed().as_millis() as u64,
                    }
                }
                Ok((imp_cd, imp_top)) => {
                    let req_imp_sec = informal_svlang::Request {
                        files: vec![imp_path.clone()],
                        top: Some(imp_top.clone()),
                        trace_outputs: true,
                        clocks: clk_list.clone(),
                        reset: effective_reset.clone(),
                        tick: tick.clone(),
                        skip_initial_checks: s.design.skip_initial_checks,
                        isunknown_is_false: s.design.isunknown_is_false,
                        strict_case_eq: s.design.strict_case_eq,
                        ..Default::default()
                    };
                    let l_imp_sec = informal_svlang::lower_from_compiled(&imp_cd, &req_imp_sec);
                    if !l_imp_sec.ok {
                        s.log(&format!(
                            "check_sec -mutants: mutant {} SEC lower failed: {}",
                            entry.id,
                            l_imp_sec.errors.join("; ")
                        ));
                        MutantSecVerdict {
                            id: entry.id,
                            verdict: "undetermined".into(),
                            stage: "tier2_sec".into(),
                            engine: None,
                            cex_depth: None,
                            cex_vcd_path: None,
                            assume_core: Vec::new(),
                            elapsed_ms: elapsed_before_stage2[idx]
                                + t0.elapsed().as_millis() as u64,
                        }
                    } else {
                        let d_imp_sec =
                            informal_svlang::design_from_compiled(&imp_cd, &req_imp_sec);
                        let sec_setup = SecSetup {
                            spec_files: vec![spec_path.clone()],
                            spec_top: Some(spec_top.clone()),
                            imp_files: vec![imp_path],
                            imp_top: Some(imp_top.clone()),
                            clock: spec.clock.clone(),
                            reset: effective_reset.clone(),
                            lec: false,
                            assumptions: spec.assumes.clone(),
                            ..Default::default()
                        };
                        let mutant_dir = orig_workdir.join(format!("sec_mutant_{}", entry.id));
                        let res = with_temp_workdir(s, mutant_dir, |sess| {
                            prove_sec_from_btor_timed(
                                sess,
                                &sec_setup,
                                &spec_top,
                                &imp_top,
                                &d_spec_sec,
                                &d_imp_sec,
                                &l_spec_sec.btor2,
                                &l_imp_sec.btor2,
                                l_spec_sec.half_cycle,
                                l_imp_sec.half_cycle,
                                None,
                                timeout_override,
                            )
                        });
                        let total_ms = elapsed_before_stage2[idx] + t0.elapsed().as_millis() as u64;
                        match res {
                            Err(err) => {
                                s.log(&format!(
                                    "check_sec -mutants: mutant {} SEC failed: {err}",
                                    entry.id
                                ));
                                MutantSecVerdict {
                                    id: entry.id,
                                    verdict: "undetermined".into(),
                                    stage: "tier2_sec".into(),
                                    engine: None,
                                    cex_depth: None,
                                    cex_vcd_path: None,
                                    assume_core: Vec::new(),
                                    elapsed_ms: total_ms,
                                }
                            }
                            Ok(checks) => {
                                if let Some(cex_check) = checks
                                    .iter()
                                    .filter(|c| matches!(c.status, SecStatus::Cex { .. }))
                                    .min_by_key(|c| match c.status {
                                        SecStatus::Cex { depth } => {
                                            (c.trace.is_none(), depth.unwrap_or(u32::MAX))
                                        }
                                        _ => (true, u32::MAX),
                                    })
                                {
                                    let depth = match cex_check.status {
                                        SecStatus::Cex { depth } => depth.map(|d| d as usize),
                                        _ => None,
                                    };
                                    let stage = if is_bmc_engine(s, cex_check.engine.as_deref()) {
                                        "tier2_bmc"
                                    } else {
                                        "tier2_sec"
                                    };
                                    MutantSecVerdict {
                                        id: entry.id,
                                        verdict: "non_equiv_cex".into(),
                                        stage: stage.into(),
                                        engine: cex_check.engine.clone(),
                                        cex_depth: depth,
                                        cex_vcd_path: cex_check.trace.clone(),
                                        assume_core: Vec::new(),
                                        elapsed_ms: total_ms,
                                    }
                                } else if !checks.is_empty()
                                    && checks.iter().all(|c| {
                                        c.status == SecStatus::Proven
                                            && is_unbounded_prover(s, c.engine.as_deref())
                                    })
                                {
                                    let eng = checks.iter().find_map(|c| c.engine.clone());
                                    if spec.assumes.is_empty() {
                                        MutantSecVerdict {
                                            id: entry.id,
                                            verdict: "eq_sec_strict".into(),
                                            stage: "tier2_sec".into(),
                                            engine: eng,
                                            cex_depth: None,
                                            cex_vcd_path: None,
                                            assume_core: Vec::new(),
                                            elapsed_ms: total_ms,
                                        }
                                    } else {
                                        MutantSecVerdict {
                                            id: entry.id,
                                            verdict: "eq_sec_env".into(),
                                            stage: "tier2_sec".into(),
                                            engine: eng,
                                            cex_depth: None,
                                            cex_vcd_path: None,
                                            assume_core: spec.assumes.clone(),
                                            elapsed_ms: total_ms,
                                        }
                                    }
                                } else {
                                    if checks.iter().any(|c| {
                                        c.status == SecStatus::Proven
                                            && !is_unbounded_prover(s, c.engine.as_deref())
                                    }) {
                                        s.log(&format!(
                                            "check_sec -mutants: mutant {} proven only by bounded engine; downgraded to undetermined",
                                            entry.id
                                        ));
                                    }
                                    MutantSecVerdict {
                                        id: entry.id,
                                        verdict: "undetermined".into(),
                                        stage: "tier2_sec".into(),
                                        engine: checks.iter().find_map(|c| c.engine.clone()),
                                        cex_depth: None,
                                        cex_vcd_path: None,
                                        assume_core: Vec::new(),
                                        elapsed_ms: total_ms,
                                    }
                                }
                            }
                        }
                    }
                }
            };

            let resolved = verdict_entry.verdict != "undetermined";
            verdicts[idx] = Some(verdict_entry);
            if resolved {
                resolved_since_trim += 1;
                let remaining_after = stage2_indices.len().saturating_sub(pos + 1);
                if active_at_round_start > 0
                    && (resolved_since_trim as f64) / (active_at_round_start as f64) >= trim_ratio
                {
                    trim_rounds += 1;
                    let pct = 100.0 * (resolved_since_trim as f64) / (active_at_round_start as f64);
                    s.log(&format!(
                        "check_sec -mutants: trim round {trim_rounds}: resolved {resolved_since_trim}/{active_at_round_start} ({pct:.1}% >= {:.1}%), {remaining_after} remaining",
                        trim_ratio * 100.0
                    ));
                    resolved_since_trim = 0;
                    active_at_round_start = remaining_after;
                }
            }
        }
    }

    let results: Vec<MutantSecVerdict> = verdicts
        .into_iter()
        .enumerate()
        .map(|(idx, v)| {
            v.unwrap_or_else(|| MutantSecVerdict {
                id: spec.mutants[idx].id,
                verdict: "undetermined".into(),
                stage: "tier2_sec".into(),
                engine: None,
                cex_depth: None,
                cex_vcd_path: None,
                assume_core: Vec::new(),
                elapsed_ms: 0,
            })
        })
        .collect();

    let report = MutantBatchReport {
        schema_version: SEC_BATCH_REPORT_SCHEMA_VERSION.to_string(),
        top_module: spec_top,
        spec_file: spec.spec_file.clone(),
        total: results.len(),
        eq_lec_strict: results
            .iter()
            .filter(|r| r.verdict == "eq_lec_strict")
            .count(),
        eq_sec_strict: results
            .iter()
            .filter(|r| r.verdict == "eq_sec_strict")
            .count(),
        eq_sec_env: results.iter().filter(|r| r.verdict == "eq_sec_env").count(),
        non_equiv_cex: results
            .iter()
            .filter(|r| r.verdict == "non_equiv_cex")
            .count(),
        undetermined: results
            .iter()
            .filter(|r| r.verdict == "undetermined")
            .count(),
        trim_rounds,
        results,
    };
    s.sec.last_batch = Some(report.clone());
    Ok(report)
}
