//! Single-model verification, inspection, preprocessing, and lowering subcommands
//! (`engine`, `info`, `fmt`, `check`, `split`, `simp`, `lower`).

use crate::{bundle, engines, report, split};
use anyhow::{bail, Context};
use informal_engine::{portfolio, CheckRequest, ModelFormat, Verdict};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Options for the hidden `informal engine` isolated child-process subcommand.
pub struct EngineOpts {
    /// Registered in-house engine name to invoke.
    pub name: String,
    /// Model path passed from the parent process.
    pub model: PathBuf,
    /// Timeout in milliseconds.
    pub timeout_ms: u64,
    /// Effort level string (`fast`, `standard`, `thorough`).
    pub effort: String,
    /// Optional bounded depth cap.
    pub max_depth: Option<u32>,
}

/// Run a single in-house engine as the child side of `--isolate`.
pub fn run_engine(opts: EngineOpts) -> anyhow::Result<()> {
    let engine = engines::in_house(false)?
        .into_iter()
        .find(|e| e.name() == opts.name)
        .with_context(|| format!("no in-house engine named {}", opts.name))?;
    let format = ModelFormat::of_path(&opts.model)
        .with_context(|| format!("unknown model format: {}", opts.model.display()))?;
    let effort = informal_engine::Effort::parse(&opts.effort).map_err(|e| anyhow::anyhow!(e))?;
    let req = CheckRequest {
        model: opts.model,
        format,
        timeout: Duration::from_millis(opts.timeout_ms),
        effort,
        max_depth: opts.max_depth,
    };
    informal_engines_ext::isolated::serve(engine.as_ref(), &req)?;
    Ok(())
}

/// Execute `informal info <model>`: print parsed Btor2 features (and optional
/// compiled bundle metadata) as pretty JSON.
pub fn run_info(model: &Path) -> anyhow::Result<()> {
    let (resolved, bundle_meta) = bundle::resolve_model_or_bundle(model)?;
    let m = engines::read_btor2(&resolved)?;
    let features = serde_json::to_value(informal_ir::Features::of(&m))?;
    if let Some(b) = bundle_meta {
        let out = serde_json::json!({
            "bundle": {
                "schema": b.schema,
                "producer": b.producer,
                "top": b.top,
                "has_aiger": b.aiger_path.is_some(),
                "has_svkdb": b.svkdb_path.is_some(),
                "has_power_intent": b.power_intent.is_some(),
                "stats": b.stats,
            },
            "features": features,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("{}", serde_json::to_string_pretty(&features)?);
    }
    Ok(())
}

/// Execute `informal fmt <model>`: print canonicalized Btor2 to stdout.
pub fn run_fmt(model: &Path) -> anyhow::Result<()> {
    let (resolved, _) = bundle::resolve_model_or_bundle(model)?;
    print!("{}", informal_ir::print(&engines::read_btor2(&resolved)?));
    Ok(())
}

/// Options for `informal check`.
pub struct CheckOpts {
    /// Path to a Btor2/AIGER model or compiled bundle directory.
    pub model: PathBuf,
    /// Optional engine configuration TOML path.
    pub engines: Option<PathBuf>,
    /// Wall-clock timeout in seconds.
    pub timeout: u64,
    /// Optional filter list of engine names or aliases.
    pub only: Vec<String>,
    /// Emit structured JSON output instead of plain text.
    pub json: bool,
    /// Optional output directory for proof/counterexample certificates.
    pub certificate: Option<PathBuf>,
    /// Whether to isolate in-house engines in child processes.
    pub isolate: bool,
}

/// Execute `informal check` with the configured portfolio and exit with the
/// standard verdict status code (10 = UNSAFE, 20 = SAFE, 0 = UNKNOWN).
pub fn run_check(opts: CheckOpts) -> anyhow::Result<()> {
    let (model, bundle_meta) = bundle::resolve_model_or_bundle(&opts.model)?;
    if let Some(b) = &bundle_meta {
        eprintln!(
            "  bundle         {} (top={}, producer={}, upf={})",
            b.dir.display(),
            b.top,
            b.producer,
            b.power_intent.is_some()
        );
    }
    let format = ModelFormat::of_path(&model)
        .context("unknown model extension (expected .btor2, .btor, .aig, .aag)")?;
    if format == ModelFormat::Btor2 {
        engines::read_btor2(&model)?; // fail fast on malformed input
    }
    let loaded = engines::load_engines(opts.engines.as_deref(), &opts.only, opts.isolate)?;
    let req = CheckRequest::new(model, format, Duration::from_secs(opts.timeout));
    let plan = informal_engine::selector::plan_for_model(
        &loaded,
        &req.model,
        req.format,
        !opts.only.is_empty(),
        req.effort,
        req.timeout,
    );
    informal_engine::memory::on_memout(|| println!("UNKNOWN (memout)"));
    if !opts.only.is_empty() && plan.schedule.is_empty() {
        let fmt_name = match req.format {
            ModelFormat::Aiger => "AIGER",
            ModelFormat::Btor2 => "Btor2",
        };
        eprintln!(
            "  note: none of {} accepts {} models",
            opts.only.join(", "),
            fmt_name
        );
    }
    let require_cert = opts.certificate.is_some() && std::env::var_os("INFORMAL_NO_CERT").is_none();
    let o = portfolio::run_scheduled(
        &plan.schedule,
        &req,
        None,
        None,
        None,
        plan.config.with_require_cert(require_cert),
    );
    for r in &o.runs {
        match r {
            Ok(r) => match &r.verdict {
                Verdict::Unknown { reason } if !reason.is_empty() => eprintln!(
                    "  {:<14} {:<8} {:>8} ms  ({})",
                    r.engine,
                    r.verdict.label(),
                    r.wall_ms,
                    reason
                ),
                _ => eprintln!(
                    "  {:<14} {:<8} {:>8} ms",
                    r.engine,
                    r.verdict.label(),
                    r.wall_ms
                ),
            },
            Err(e) => eprintln!("  error: {e}"),
        }
    }
    let v = portfolio::verdict(&o);
    if opts.json {
        let rep = report::format_check_json(&req.model, &o, &v);
        println!("{}", serde_json::to_string_pretty(&rep)?);
    } else {
        match (&v, &o.winner) {
            (Verdict::Unsafe { depth }, Some(w)) => {
                println!(
                    "UNSAFE (by {}, depth {})",
                    w.engine,
                    depth.map_or("?".into(), |d| d.to_string())
                );
                if let Some(wit) = &w.witness {
                    print!("{wit}");
                }
            }
            (Verdict::Safe, Some(w)) => println!("SAFE (by {})", w.engine),
            (Verdict::Unknown { reason }, _) => println!("UNKNOWN ({reason})"),
            _ => unreachable!(),
        }
    }
    if let (Some(dir), Some(w), true) = (&opts.certificate, &o.winner, v.is_definitive()) {
        let s = informal_bmc::certificate::write(
            dir,
            &req.model,
            &w.engine,
            &v,
            w.certificate.as_ref(),
        )?;
        if !opts.json {
            println!("{}", s.line());
        }
    }
    std::process::exit(match v {
        Verdict::Unsafe { .. } => 10,
        Verdict::Safe => 20,
        Verdict::Unknown { .. } => 0,
    });
}

/// Execute `informal split` to prove a wide OR bad-state property term by term.
pub fn run_split(opts: split::Options) -> anyhow::Result<()> {
    let write_only = opts.write_only;
    let out = split::run(&opts, &engines::in_house(false)?);
    split::clean(&opts);
    let out = out?;
    for (i, t) in out.terms.iter().enumerate() {
        if write_only {
            println!("{}", t.file.display());
        } else {
            eprintln!(
                "  term {i:<4} {:<8} round {} {:>8} ms",
                t.verdict.label(),
                t.round,
                t.wall_ms
            );
        }
    }
    if write_only {
        return Ok(());
    }
    let proved = out
        .terms
        .iter()
        .filter(|t| t.verdict == Verdict::Safe)
        .count();
    let n = out.terms.len();
    match &out.verdict {
        Verdict::Unsafe { depth } => println!(
            "UNSAFE (by {}, depth {})",
            out.by,
            depth.map_or("?".into(), |d| d.to_string())
        ),
        Verdict::Safe => println!("SAFE (by {}, {n} terms)", out.by),
        Verdict::Unknown { reason } => {
            println!("UNKNOWN ({reason}; {proved} of {n} terms proved)")
        }
    }
    std::process::exit(match out.verdict {
        Verdict::Unsafe { .. } => 10,
        Verdict::Safe => 20,
        Verdict::Unknown { .. } => 0,
    });
}

/// Options for `informal simp`.
pub struct SimpOpts {
    /// Input AIGER or Btor2 model path.
    pub model: PathBuf,
    /// Print simplified ASCII AIGER to stdout.
    pub aag: bool,
    /// Optional output path for binary AIGER 1.9.
    pub aig: Option<PathBuf>,
    /// Keep raw AIGER 1.9 justice/fairness properties instead of liveness-to-safety.
    pub raw: bool,
    /// Skip AIG simplification passes before exporting.
    pub no_simp: bool,
}

/// Execute `informal simp`: load, optionally simplify, and export an AIG model.
pub fn run_simp(opts: SimpOpts) -> anyhow::Result<()> {
    let t0 = std::time::Instant::now();
    let g = if opts.raw {
        informal_aig::load_raw(&opts.model)?
    } else {
        informal_bmc::load_aig(&opts.model)?
    };
    let t1 = t0.elapsed();
    let (s, const_latches) = if opts.no_simp {
        (g.clone(), 0)
    } else {
        let (s, st) = informal_aig::preprocess::simplify(&g);
        (s, st.constant_latches)
    };
    let s = informal_aig::aiger::lower_expr_inits(&s);
    eprintln!(
        "loaded    {} ({:.1} ms)",
        g.summary(),
        t1.as_secs_f64() * 1e3
    );
    eprintln!(
        "simplified {} ({:.1} ms, {} constant latches)",
        s.summary(),
        (t0.elapsed() - t1).as_secs_f64() * 1e3,
        const_latches
    );
    if let Some(out_path) = opts.aig {
        std::fs::write(&out_path, informal_aig::aiger::write_binary(&s))
            .with_context(|| format!("writing {}", out_path.display()))?;
    }
    if opts.aag {
        print!("{}", informal_aig::aiger::write_ascii(&s));
    }
    Ok(())
}

/// Options for `informal lower`.
pub struct LowerOpts {
    /// Input SystemVerilog source files.
    pub files: Vec<PathBuf>,
    /// Optional top module name.
    pub top: Option<String>,
    /// Preprocessor defines (`NAME` or `NAME=VALUE`).
    pub define: Vec<String>,
    /// Omit assertions inside `initial` blocks.
    pub skip_initial_checks: bool,
    /// Lower `$isunknown` as constant `0` and `===`/`!==` against X/Z literals as `0`/`1`.
    pub isunknown_is_false: bool,
    /// Reject all 4-state `===`/`!==` comparisons instead of lowering known-operand ones in 2-state.
    pub strict_case_eq: bool,
    /// Lower X/Z constant bits as `0` instead of fresh free inputs.
    pub x_zero: bool,
    /// Optional path for the `svmeta/v1` semantic metadata JSON sidecar.
    pub emit_svmeta: Option<PathBuf>,
}

/// Execute `informal lower`: lower SystemVerilog via `svlang` to Btor2.
pub fn run_lower(opts: LowerOpts) -> anyhow::Result<()> {
    let top_label = opts.top.clone().unwrap_or_else(|| "top".into());
    let req = informal_svlang::Request {
        files: opts.files,
        top: opts.top,
        defines: opts
            .define
            .iter()
            .map(|d| {
                d.split_once('=')
                    .map_or((d.clone(), None), |(k, v)| (k.into(), Some(v.into())))
            })
            .collect(),
        skip_initial_checks: opts.skip_initial_checks,
        isunknown_is_false: opts.isunknown_is_false,
        strict_case_eq: opts.strict_case_eq,
        x_is_zero: opts.x_zero,
        ..Default::default()
    };
    let l = informal_svlang::lower(&req);
    for n in &l.notes {
        eprintln!("note: {n}");
    }
    if !l.ok {
        bail!("{}", l.errors.join("\n"));
    }
    if let Some(meta_path) = opts.emit_svmeta {
        let model = informal_ir::parse(&l.btor2)
            .context("parsing lowered Btor2 for svmeta/v1 extraction")?;
        let meta = informal_ir::extract_from_btor2(top_label, &model, l.btor2.as_bytes());
        meta.save_file(&meta_path)
            .with_context(|| format!("writing svmeta to {}", meta_path.display()))?;
    }
    print!("{}", l.btor2);
    Ok(())
}
