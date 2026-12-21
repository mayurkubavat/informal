//! `informal-hwmcc`: lean HWMCC competition entry point.
//!
//! Bit-level safety track:
//! `informal-hwmcc <benchmark.aig> <cert.sat> <cert.unsat>`
//!
//! Word-level bit-vector safety track:
//! `informal-hwmcc <benchmark.btor2> <cert.sat>`
//!
//! Prints exactly one verdict line (`sat`, `unsat`, or `unknown`) to `stdout`
//! and keeps all diagnostics strictly on `stderr`. Never emits `sat` or `unsat`
//! unless the requested witness or Certifaiger circuit was generated, replayed
//! or verified internally, and written cleanly to disk.

#![warn(missing_docs)]

use anyhow::{bail, Context, Result};
use informal_bmc::certificate;
use informal_engine::learned::{self, PortfolioProfile};
use informal_engine::{
    portfolio, Certificate, CheckRequest, Effort, Engine, ModelFormat, ScheduleConfig, Verdict,
};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "\
Usage: informal-hwmcc [OPTIONS] <benchmark> [<cert.sat>] [<cert.unsat>]

HWMCC competition runner (certified-only native portfolio).

Tracks:
  Bit-level safety:   informal-hwmcc <bench.aig>   <cert.sat> <cert.unsat>
  Word-level safety:  informal-hwmcc <bench.btor2> <cert.sat>

Options:
  --timeout <SEC>     Wall-clock budget in seconds (default: 3600)
  --mem-gb <GB>       Memory budget in GB (default: 90% cgroup / 75% host)
  --effort <LEVEL>    low | standard | high (default: standard)
  --profile <NAME>    default | core6 | core6+2 (default: default)
  --only <ENGINES>    Comma-separated native engine subset
  -v, --verbose       Print engine summary to stderr
  -h, --help          Show this message and exit
  -V, --version       Show version and exit";

struct Args {
    model: PathBuf,
    cert_sat: Option<PathBuf>,
    cert_unsat: Option<PathBuf>,
    timeout: u64,
    mem_gb: Option<f64>,
    effort: Effort,
    profile: PortfolioProfile,
    only: Vec<String>,
    verbose: bool,
}

enum ParseOutcome {
    Run(Args),
    ExitZero(&'static str),
}

fn opt_path(s: String) -> Option<PathBuf> {
    if s.is_empty() || s == "-" {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

fn parse_args<I: IntoIterator<Item = String>>(iter: I) -> Result<ParseOutcome> {
    let mut args = iter.into_iter().skip(1);
    let mut pos: Vec<String> = Vec::new();
    let mut timeout = 3600u64;
    let mut mem_gb = None;
    let mut effort = Effort::Standard;
    let mut profile = PortfolioProfile::Default;
    let mut only = Vec::new();
    let mut verbose = false;
    let mut positional_only = false;

    while let Some(arg) = args.next() {
        if positional_only {
            pos.push(arg);
            continue;
        }
        match arg.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => return Ok(ParseOutcome::ExitZero(USAGE)),
            "-V" | "--version" => {
                return Ok(ParseOutcome::ExitZero(concat!(
                    "informal-hwmcc ",
                    env!("CARGO_PKG_VERSION")
                )));
            }
            "-v" | "--verbose" => verbose = true,
            "--timeout" => {
                let raw = args.next().context("--timeout requires a value")?;
                timeout = raw
                    .parse()
                    .with_context(|| format!("bad --timeout {raw}"))?;
            }
            "--mem-gb" => {
                let raw = args.next().context("--mem-gb requires a value")?;
                let gb: f64 = raw.parse().with_context(|| format!("bad --mem-gb {raw}"))?;
                mem_gb = Some(gb);
            }
            "--effort" => {
                let raw = args.next().context("--effort requires a value")?;
                effort = match raw.as_str() {
                    "low" => Effort::Low,
                    "standard" => Effort::Standard,
                    "high" => Effort::High,
                    _ => bail!("unknown --effort {raw} (expected low|standard|high)"),
                };
            }
            "--profile" => {
                let raw = args.next().context("--profile requires a value")?;
                profile = PortfolioProfile::parse(&raw).map_err(|e| anyhow::anyhow!(e))?;
            }
            "--only" => {
                let raw = args.next().context("--only requires a value")?;
                only.extend(
                    raw.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned),
                );
            }
            s if s.starts_with("--timeout=") => {
                let raw = &s["--timeout=".len()..];
                timeout = raw
                    .parse()
                    .with_context(|| format!("bad --timeout {raw}"))?;
            }
            s if s.starts_with("--mem-gb=") => {
                let raw = &s["--mem-gb=".len()..];
                mem_gb = Some(raw.parse().with_context(|| format!("bad --mem-gb {raw}"))?);
            }
            s if s.starts_with("--effort=") => {
                let raw = &s["--effort=".len()..];
                effort = match raw {
                    "low" => Effort::Low,
                    "standard" => Effort::Standard,
                    "high" => Effort::High,
                    _ => bail!("unknown --effort {raw} (expected low|standard|high)"),
                };
            }
            s if s.starts_with("--profile=") => {
                let raw = &s["--profile=".len()..];
                profile = PortfolioProfile::parse(raw).map_err(|e| anyhow::anyhow!(e))?;
            }
            s if s.starts_with("--only=") => {
                let raw = &s["--only=".len()..];
                only.extend(
                    raw.split(',')
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .map(ToOwned::to_owned),
                );
            }
            s if s.starts_with('-') && s != "-" => bail!("unknown option {s}"),
            _ => pos.push(arg),
        }
    }

    if pos.is_empty() || pos.len() > 3 {
        bail!("expected <benchmark> [<cert.sat>] [<cert.unsat>]\n\n{USAGE}");
    }
    let mut it = pos.into_iter();
    let model = PathBuf::from(it.next().unwrap());
    let cert_sat = it.next().and_then(opt_path);
    let cert_unsat = it.next().and_then(opt_path);
    Ok(ParseOutcome::Run(Args {
        model,
        cert_sat,
        cert_unsat,
        timeout: timeout.max(1),
        mem_gb,
        effort,
        profile,
        only,
        verbose,
    }))
}

fn detect_format(path: &Path) -> Result<ModelFormat> {
    if let Some(fmt) = ModelFormat::of_path(path) {
        return Ok(fmt);
    }
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut head = String::new();
    BufReader::new(file).read_line(&mut head)?;
    let first = head.split_whitespace().next().unwrap_or("");
    if matches!(first, "aig" | "aag") {
        Ok(ModelFormat::Aiger)
    } else {
        Ok(ModelFormat::Btor2)
    }
}

fn native_engines(only: &[String]) -> Result<Vec<Arc<dyn Engine>>> {
    let mut engines = informal_bmc::engines();
    engines.extend(informal_liveness::engines());
    engines.extend(informal_bdd::engines());
    engines.extend(informal_imc::engines());
    engines.extend(informal_car::engines());
    engines.extend(informal_ic3::engines());
    engines.extend(informal_swarm::engines());
    #[cfg(feature = "word-level")]
    engines.extend(informal_bitwuzla::engines());

    if !only.is_empty() {
        engines.retain(|e| only.iter().any(|n| n == e.name()));
        if engines.is_empty() {
            bail!("none of {only:?} matches a built-in native engine");
        }
    }
    Ok(engines)
}

fn write_output(dest: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
    }
    std::fs::write(dest, bytes).with_context(|| format!("writing {}", dest.display()))
}

fn emit_unsat_cert(
    model_path: &Path,
    format: ModelFormat,
    dest: &Path,
    cert: Option<&Certificate>,
) -> Result<()> {
    let Some(cert) = cert else {
        bail!("SAFE winner has no certificate");
    };
    let g = match format {
        ModelFormat::Aiger => informal_aig::load(model_path)
            .with_context(|| format!("reloading {}", model_path.display()))?,
        ModelFormat::Btor2 => informal_bmc::load_aig(model_path)
            .with_context(|| format!("bit-blasting {}", model_path.display()))?,
    };
    let w = certificate::witness_circuit(&g, cert).map_err(|e| anyhow::anyhow!(e))?;
    let name = model_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model.aig");
    let ascii = dest
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("aag"));
    let bytes = if ascii {
        certificate::witness_file_ascii(&g, &w, name).into_bytes()
    } else {
        certificate::witness_file(&g, &w, name)
    };
    write_output(dest, &bytes)
}

fn emit_sat_cert(
    model_path: &Path,
    format: ModelFormat,
    dest: &Path,
    cert: Option<&Certificate>,
) -> Result<()> {
    let Some(Certificate::Trace { init, inputs }) = cert else {
        bail!("UNSAFE winner has no bit-level trace certificate");
    };
    let text = match format {
        ModelFormat::Aiger => {
            let g = informal_aig::load(model_path)
                .with_context(|| format!("reloading {}", model_path.display()))?;
            certificate::aiger_witness(&g, init, inputs).map_err(|e| anyhow::anyhow!(e))?
        }
        ModelFormat::Btor2 => {
            let src = std::fs::read_to_string(model_path)
                .with_context(|| format!("reading {}", model_path.display()))?;
            let model = informal_ir::parse(&src)
                .with_context(|| format!("parsing {}", model_path.display()))?;
            let g = informal_aig::btor::from_btor2(&model)
                .with_context(|| format!("bit-blasting {}", model_path.display()))?;
            certificate::btor2_witness(&model, &g, init, inputs).map_err(|e| anyhow::anyhow!(e))?
        }
    };
    write_output(dest, text.as_bytes())
}

fn run(args: Args) -> Result<&'static str> {
    let budget = match args.mem_gb {
        Some(gb) => (gb * 1e9) as u64,
        None => informal_engine::memory::default_budget(
            informal_engine::memory::cgroup().map(|c| c.max),
            informal_engine::memory::total_bytes(),
        ),
    };
    informal_engine::memory::set_budget(budget);
    informal_engine::memory::on_memout(|| {
        println!("unknown");
        let _ = std::io::Write::flush(&mut std::io::stdout());
    });

    if !args.model.is_file() {
        bail!("model file not found: {}", args.model.display());
    }
    let format = detect_format(&args.model)?;
    let btor_model = if format == ModelFormat::Btor2 {
        let src = std::fs::read_to_string(&args.model)
            .with_context(|| format!("reading {}", args.model.display()))?;
        Some(
            informal_ir::parse(&src)
                .with_context(|| format!("parsing {}", args.model.display()))?,
        )
    } else {
        None
    };

    let engines = native_engines(&args.only)?;
    let mut req = CheckRequest::new(
        args.model.clone(),
        format,
        Duration::from_secs(args.timeout),
    );
    req.effort = args.effort;
    let plan = if args.only.is_empty() && args.profile != PortfolioProfile::Default {
        let fmt_ok: Vec<_> = engines
            .iter()
            .filter(|e| e.capabilities().formats.contains(&req.format))
            .cloned()
            .collect();
        let features = match format {
            ModelFormat::Btor2 => btor_model.as_ref().map(informal_ir::Features::of),
            ModelFormat::Aiger => std::fs::File::open(&req.model).ok().and_then(|mut file| {
                let mut buf = [0u8; 512];
                let n = file.read(&mut buf).ok()?;
                informal_engine::selector::aiger_features(&buf[..n])
            }),
        };
        match features {
            Some(f) if f.justice == 0 && f.array_states == 0 && !f.has_arrays => {
                let host_cap = ScheduleConfig::default_for_host().max_slots;
                let cap = learned::size_aware_slot_cap(host_cap, &f, req.effort);
                learned::apply_profile(&fmt_ok, args.profile, &f, req.timeout, cap)
            }
            _ => informal_engine::selector::plan_for_model(
                &engines,
                &req.model,
                req.format,
                false,
                req.effort,
                req.timeout,
            ),
        }
    } else {
        informal_engine::selector::plan_for_model(
            &engines,
            &req.model,
            req.format,
            !args.only.is_empty(),
            req.effort,
            req.timeout,
        )
    };
    let cfg = plan.config.with_require_cert(true);
    let out = portfolio::run_scheduled(&plan.schedule, &req, None, None, None, cfg);

    if args.verbose {
        for r in &out.runs {
            match r {
                Ok(res) => eprintln!(
                    "  {:<14} {:<8} {:>8} ms  cert={}",
                    res.engine,
                    res.verdict.label(),
                    res.wall_ms,
                    res.certificate.as_ref().map_or("none", Certificate::kind)
                ),
                Err(e) => eprintln!("  error: {e:#}"),
            }
        }
    }

    let verdict = portfolio::verdict(&out);
    let Some(winner) = &out.winner else {
        return Ok("unknown");
    };
    match verdict {
        Verdict::Safe => {
            if let Some(dest) = &args.cert_unsat {
                if let Err(e) =
                    emit_unsat_cert(&args.model, format, dest, winner.certificate.as_ref())
                {
                    eprintln!(
                        "informal-hwmcc: unsat certificate failed ({e:#}); returning unknown"
                    );
                    return Ok("unknown");
                }
            } else if format == ModelFormat::Aiger
                && !winner
                    .certificate
                    .as_ref()
                    .is_some_and(Certificate::is_externally_certifiable)
            {
                return Ok("unknown");
            }
            Ok("unsat")
        }
        Verdict::Unsafe { .. } => {
            if let Some(dest) = &args.cert_sat {
                if let Err(e) =
                    emit_sat_cert(&args.model, format, dest, winner.certificate.as_ref())
                {
                    eprintln!("informal-hwmcc: sat witness failed ({e:#}); returning unknown");
                    return Ok("unknown");
                }
            }
            Ok("sat")
        }
        Verdict::Unknown { .. } => Ok("unknown"),
    }
}

fn main() {
    let args = match parse_args(std::env::args()) {
        Ok(ParseOutcome::ExitZero(msg)) => {
            println!("{msg}");
            return;
        }
        Ok(ParseOutcome::Run(a)) => a,
        Err(e) => {
            eprintln!("informal-hwmcc: {e:#}");
            std::process::exit(2);
        }
    };

    match run(args) {
        Ok(line) => println!("{line}"),
        Err(e) => {
            eprintln!("informal-hwmcc: {e:#}");
            println!("unknown");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bit_level_and_word_level_hwmcc_cli() {
        let bit = match parse_args(
            [
                "informal-hwmcc",
                "bench.aig",
                "/tmp/w.sat",
                "/tmp/w.unsat",
                "--timeout",
                "120",
            ]
            .into_iter()
            .map(String::from),
        )
        .unwrap()
        {
            ParseOutcome::Run(a) => a,
            _ => panic!("expected Run"),
        };
        assert_eq!(bit.model, PathBuf::from("bench.aig"));
        assert_eq!(bit.cert_sat, Some(PathBuf::from("/tmp/w.sat")));
        assert_eq!(bit.cert_unsat, Some(PathBuf::from("/tmp/w.unsat")));
        assert_eq!(bit.timeout, 120);

        let word = match parse_args(
            ["informal-hwmcc", "bench.btor2", "/tmp/w.sat"]
                .into_iter()
                .map(String::from),
        )
        .unwrap()
        {
            ParseOutcome::Run(a) => a,
            _ => panic!("expected Run"),
        };
        assert_eq!(word.model, PathBuf::from("bench.btor2"));
        assert_eq!(word.cert_sat, Some(PathBuf::from("/tmp/w.sat")));
        assert_eq!(word.cert_unsat, None);
        assert_eq!(word.timeout, 3600);
    }

    #[test]
    fn dash_disables_cert_output_path() {
        let a = match parse_args(
            ["informal-hwmcc", "m.aig", "-", "/tmp/u.aig"]
                .into_iter()
                .map(String::from),
        )
        .unwrap()
        {
            ParseOutcome::Run(a) => a,
            _ => panic!("expected Run"),
        };
        assert_eq!(a.cert_sat, None);
        assert_eq!(a.cert_unsat, Some(PathBuf::from("/tmp/u.aig")));
        assert_eq!(a.profile, PortfolioProfile::Default);
    }

    #[test]
    fn parses_profile_option_variants_and_rejects_unknown() {
        let parse = |argv: &[&str]| parse_args(argv.iter().map(|s| (*s).to_string()));

        let c6 = match parse(&["informal-hwmcc", "--profile", "core6", "m.aig"]).unwrap() {
            ParseOutcome::Run(a) => a,
            _ => panic!("expected Run"),
        };
        assert_eq!(c6.profile, PortfolioProfile::Core6);

        let c62 = match parse(&["informal-hwmcc", "--profile=core6+2", "m.aig"]).unwrap() {
            ParseOutcome::Run(a) => a,
            _ => panic!("expected Run"),
        };
        assert_eq!(c62.profile, PortfolioProfile::Core6Plus2);

        let def = match parse(&["informal-hwmcc", "--profile=default", "m.aig"]).unwrap() {
            ParseOutcome::Run(a) => a,
            _ => panic!("expected Run"),
        };
        assert_eq!(def.profile, PortfolioProfile::Default);

        assert!(parse(&["informal-hwmcc", "--profile", "bogus", "m.aig"]).is_err());
        assert!(parse(&["informal-hwmcc", "--profile=bogus", "m.aig"]).is_err());
    }
}
