//! Machine-readable CI reporting (`--report-json`, `--junit`, `check --json`) and
//! in-process batch equivalent-mutant filtering (`informal eq-filter`).

use anyhow::{bail, Context};
use informal_engine::{portfolio, Engine, Verdict};
use informal_fpv::{sec, Kind, Session, Status};
use serde_json::{json, Value};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Format an `informal check --json` verdict summary (`informal.check/1`).
pub fn format_check_json(model: &Path, o: &portfolio::PortfolioOutcome, v: &Verdict) -> Value {
    let (verdict_str, depth, reason) = match v {
        Verdict::Safe => ("safe", None, None),
        Verdict::Unsafe { depth } => ("unsafe", *depth, None),
        Verdict::Unknown { reason } => ("unknown", None, Some(reason.as_str())),
    };
    let runs: Vec<Value> = o
        .runs
        .iter()
        .filter_map(|r| r.as_ref().ok())
        .map(|r| {
            json!({
                "engine": r.engine,
                "verdict": r.verdict.label(),
                "wall_ms": r.wall_ms,
            })
        })
        .collect();
    let mut obj = json!({
        "schema": "informal.check/1",
        "model": model.display().to_string(),
        "verdict": verdict_str,
        "wall_ms": o.winner.as_ref().map_or(0, |w| w.wall_ms),
        "runs": runs,
    });
    if let Some(w) = &o.winner {
        obj["winner"] = json!(w.engine);
    }
    if let Some(d) = depth {
        obj["depth"] = json!(d);
    }
    if let Some(r) = reason {
        obj["reason"] = json!(r);
    }
    obj
}

/// Aggregate property status counts for an `informal shell` session.
pub struct ShellSummary {
    /// Total enabled non-assumption properties reported.
    pub total: usize,
    /// Unboundedly proven assertions.
    pub proven: usize,
    /// Boundedly proven assertions.
    pub bounded_proven: usize,
    /// Assertions falsified with a counterexample.
    pub cex: usize,
    /// Reachable cover properties.
    pub covered: usize,
    /// Unreachable cover properties.
    pub unreachable: usize,
    /// Undetermined or errored properties.
    pub undetermined: usize,
    /// Unprocessed properties not yet checked.
    pub unprocessed: usize,
}

/// Per-property entry in [`ShellJsonReport`].
pub struct ShellPropertyEntry {
    /// Property name.
    pub name: String,
    /// Property kind label (`assert`, `cover`, etc.).
    pub kind: String,
    /// Normalized status string (`proven`, `cex`, `covered`, etc.).
    pub status: String,
    /// Winning engine name, if settled.
    pub engine: Option<String>,
    /// Counterexample depth, cover depth, or proof bound, if applicable.
    pub depth: Option<u32>,
    /// Lowercased vacuity classification, if checked.
    pub vacuity: Option<String>,
    /// Elapsed wall-clock time in milliseconds.
    pub ms: u128,
}

/// Structured summary of an `informal shell` verification run (`informal.shell/1`).
pub struct ShellJsonReport {
    /// Elaborated top module name, if set.
    pub top: Option<String>,
    /// Aggregate property counts.
    pub summary: ShellSummary,
    /// Per-property verification outcomes.
    pub properties: Vec<ShellPropertyEntry>,
}

impl ShellJsonReport {
    /// Serialize this report to the `informal.shell/1` JSON schema.
    pub fn to_json(&self) -> Value {
        let props: Vec<Value> = self
            .properties
            .iter()
            .map(|p| {
                let mut o = json!({
                    "name": p.name,
                    "kind": p.kind,
                    "status": p.status,
                    "ms": p.ms,
                });
                if let Some(e) = &p.engine {
                    o["engine"] = json!(e);
                }
                if let Some(d) = p.depth {
                    o["depth"] = json!(d);
                }
                if let Some(v) = &p.vacuity {
                    o["vacuity"] = json!(v);
                }
                o
            })
            .collect();
        json!({
            "schema": "informal.shell/1",
            "top": self.top,
            "summary": {
                "total": self.summary.total,
                "proven": self.summary.proven,
                "bounded_proven": self.summary.bounded_proven,
                "cex": self.summary.cex,
                "covered": self.summary.covered,
                "unreachable": self.summary.unreachable,
                "undetermined": self.summary.undetermined,
                "unprocessed": self.summary.unprocessed,
            },
            "properties": props,
        })
    }
}

/// Build a [`ShellJsonReport`] from all enabled non-assumption properties in `session`.
pub fn build_shell_report(session: &Session) -> ShellJsonReport {
    let mut sum = ShellSummary {
        total: 0,
        proven: 0,
        bounded_proven: 0,
        cex: 0,
        covered: 0,
        unreachable: 0,
        undetermined: 0,
        unprocessed: 0,
    };
    let mut properties = Vec::new();
    for p in &session.props {
        if !p.enabled || p.kind == Kind::Assume {
            continue;
        }
        sum.total += 1;
        let (status_str, engine, depth, ms) = match &p.status {
            Status::Unprocessed => {
                sum.unprocessed += 1;
                ("unprocessed", None, None, 0)
            }
            Status::Proven { engine, ms } => {
                sum.proven += 1;
                ("proven", Some(engine.clone()), None, *ms)
            }
            Status::BoundedProven { engine, bound, ms } => {
                sum.bounded_proven += 1;
                ("bounded_proven", Some(engine.clone()), Some(*bound), *ms)
            }
            Status::Cex { engine, depth, ms } => {
                sum.cex += 1;
                ("cex", Some(engine.clone()), *depth, *ms)
            }
            Status::Covered { engine, depth, ms } => {
                sum.covered += 1;
                ("covered", Some(engine.clone()), *depth, *ms)
            }
            Status::Unreachable { engine, ms } => {
                sum.unreachable += 1;
                ("unreachable", Some(engine.clone()), None, *ms)
            }
            Status::Undetermined { .. } => {
                sum.undetermined += 1;
                ("undetermined", None, None, 0)
            }
            Status::Error { .. } => {
                sum.undetermined += 1;
                ("error", None, None, 0)
            }
        };
        properties.push(ShellPropertyEntry {
            name: p.name.clone(),
            kind: p.kind.label().to_string(),
            status: status_str.to_string(),
            engine,
            depth,
            vacuity: p.vacuity.map(|v| format!("{v:?}").to_lowercase()),
            ms,
        });
    }
    ShellJsonReport {
        top: session.design.top.clone(),
        summary: sum,
        properties,
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Build and optionally write JSON (`report_json`, `-` for stdout) and JUnit XML (`junit`)
/// reports for an `informal shell` session.
pub fn write_shell_reports(
    session: &Session,
    report_json: Option<&Path>,
    junit: Option<&Path>,
) -> anyhow::Result<ShellJsonReport> {
    let rep = build_shell_report(session);
    if let Some(p) = report_json {
        let txt = serde_json::to_string_pretty(&rep.to_json())?;
        if p.as_os_str() == "-" {
            println!("{txt}");
        } else {
            if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(p, txt).with_context(|| format!("writing {}", p.display()))?;
        }
    }
    if let Some(p) = junit {
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let suite = rep.top.as_deref().unwrap_or("informal");
        let failures = rep.summary.cex + rep.summary.unreachable + rep.summary.undetermined;
        let total_ms: u128 = rep.properties.iter().map(|x| x.ms).sum();
        let mut xml = String::new();
        let _ = writeln!(xml, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>");
        let _ = writeln!(
            xml,
            "<testsuites tests=\"{}\" failures=\"{}\" time=\"{:.6}\">",
            rep.properties.len(),
            failures,
            (total_ms as f64) / 1000.0
        );
        let _ = writeln!(
            xml,
            "  <testsuite name=\"{}\" tests=\"{}\" failures=\"{}\" time=\"{:.6}\">",
            xml_escape(suite),
            rep.properties.len(),
            failures,
            (total_ms as f64) / 1000.0
        );
        for prop in &rep.properties {
            let failed = matches!(
                prop.status.as_str(),
                "cex" | "unreachable" | "undetermined" | "error"
            );
            let _ = write!(
                xml,
                "    <testcase classname=\"{}\" name=\"{}\" time=\"{:.6}\"",
                xml_escape(suite),
                xml_escape(&prop.name),
                (prop.ms as f64) / 1000.0
            );
            if failed {
                let msg = format!(
                    "{} {} (engine={}, depth={:?})",
                    prop.kind,
                    prop.status,
                    prop.engine.as_deref().unwrap_or("none"),
                    prop.depth
                );
                let _ = writeln!(xml, ">");
                let _ = writeln!(
                    xml,
                    "      <failure message=\"{}\">{}</failure>",
                    xml_escape(&msg),
                    xml_escape(&msg)
                );
                let _ = writeln!(xml, "    </testcase>");
            } else {
                let _ = writeln!(xml, "/>");
            }
        }
        let _ = writeln!(xml, "  </testsuite>");
        let _ = writeln!(xml, "</testsuites>");
        std::fs::write(p, xml).with_context(|| format!("writing {}", p.display()))?;
    }
    Ok(rep)
}

/// Classify SystemVerilog mutants against `golden` via sequential or combinational
/// equivalence checking (`informal eq-filter`).
#[allow(clippy::too_many_arguments)]
pub fn run_eq_filter(
    golden: &Path,
    mutants: &[PathBuf],
    top: &str,
    clock: &str,
    reset: Option<&str>,
    lec: bool,
    x_mode_str: &str,
    timeout_s: u64,
    workdir: &Path,
    engines: Vec<Arc<dyn Engine>>,
    json: bool,
) -> anyhow::Result<()> {
    if mutants.is_empty() {
        bail!("eq-filter requires at least one mutant file");
    }
    let x_mode = sec::SecXMode::parse(x_mode_str).map_err(anyhow::Error::msg)?;
    let t_all = Instant::now();
    let mut results = Vec::with_capacity(mutants.len());
    let (mut eq_cnt, mut kill_cnt, mut undet_cnt) = (0usize, 0usize, 0usize);

    for (idx, mut_path) in mutants.iter().enumerate() {
        let t0 = Instant::now();
        let mut sess = Session::new(engines.clone(), workdir.join(format!("m{idx}")));
        sess.time_limit = Duration::from_secs(timeout_s.max(1));
        let setup = sec::SecSetup {
            spec_files: vec![golden.to_path_buf()],
            spec_top: Some(top.to_string()),
            imp_files: vec![mut_path.clone()],
            imp_top: Some(top.to_string()),
            clock: if clock.is_empty() {
                None
            } else {
                Some(clock.to_string())
            },
            reset: reset.map(str::to_string),
            lec,
            x_mode,
            ..Default::default()
        };
        let setup_res = sec::setup_sec(&mut sess, setup).and_then(|_| {
            sec::prove_sec(&mut sess, None, Some(Duration::from_secs(timeout_s.max(1))))
        });

        let wall_ms = t0.elapsed().as_millis();
        let (cls, outputs_checked, first_diff, cex_depth) = match setup_res {
            Err(_) => {
                undet_cnt += 1;
                ("undetermined", 0usize, None, None)
            }
            Ok(()) => {
                let mut first_diff = None;
                let mut cex_depth = None;
                let mut all_proven = !sess.sec.checks.is_empty();
                for chk in &sess.sec.checks {
                    match &chk.status {
                        sec::SecStatus::Cex { depth } => {
                            if first_diff.is_none() {
                                first_diff = Some(chk.name.clone());
                                cex_depth = *depth;
                            }
                            all_proven = false;
                        }
                        sec::SecStatus::Proven => {}
                        _ => {
                            all_proven = false;
                        }
                    }
                }
                let cls = if first_diff.is_some() {
                    kill_cnt += 1;
                    "killed"
                } else if all_proven {
                    eq_cnt += 1;
                    "equivalent"
                } else {
                    undet_cnt += 1;
                    "undetermined"
                };
                (cls, sess.sec.checks.len(), first_diff, cex_depth)
            }
        };
        if !json {
            println!(
                "[{:<12}] {:<40} ({} ms{})",
                cls.to_uppercase(),
                mut_path.display(),
                wall_ms,
                first_diff
                    .as_deref()
                    .map_or(String::new(), |o| format!(", diff={o}"))
            );
        }
        let mut entry = json!({
            "mutant": mut_path.display().to_string(),
            "classification": cls,
            "outputs_checked": outputs_checked,
            "wall_ms": wall_ms,
        });
        if let Some(d) = first_diff {
            entry["first_diff_output"] = json!(d);
        }
        if let Some(k) = cex_depth {
            entry["cex_depth"] = json!(k);
        }
        results.push(entry);
    }

    let total_wall_ms = t_all.elapsed().as_millis();
    if json {
        let rep = json!({
            "schema": "informal.eq_filter/1",
            "golden": golden.display().to_string(),
            "top": top,
            "total": results.len(),
            "equivalent": eq_cnt,
            "killed": kill_cnt,
            "undetermined": undet_cnt,
            "total_wall_ms": total_wall_ms,
            "results": results,
        });
        println!("{}", serde_json::to_string_pretty(&rep)?);
    } else {
        println!(
            "eq-filter: {} total ({} equivalent, {} killed, {} undetermined) in {} ms",
            results.len(),
            eq_cnt,
            kill_cnt,
            undet_cnt,
            total_wall_ms
        );
    }
    Ok(())
}
