//! Command-line argument definitions (`clap`) and global budget validation.

use anyhow::bail;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

/// Top-level CLI options and subcommand dispatch for `informal`.
#[derive(Parser)]
#[command(
    name = "informal",
    version,
    about = "InFormal: formal verification orchestrator"
)]
pub(crate) struct Cli {
    /// Subcommand to execute.
    #[command(subcommand)]
    pub(crate) cmd: Cmd,
    /// Memory budget in GB (0 = none). Default: 90% of the cgroup's
    /// memory.max (or memory.high) when running inside a limited cgroup,
    /// else 75% of physical memory. Inside a limited cgroup this measures
    /// cgroup non-file memory (including child/external engines sharing that
    /// cgroup); otherwise this process's RSS. Over it, engines stop with
    /// unknown "memory"; 10% over it (or near the cgroup limit), informal
    /// exits with a memout (status 3).
    #[arg(long, global = true)]
    pub(crate) mem_gb: Option<f64>,
    /// Run each in-house engine in a process of its own (also with the
    /// environment variable INFORMAL_ISOLATE): an engine that runs out of
    /// memory or crashes ends alone. Each then loads the model itself.
    #[arg(long, global = true)]
    pub(crate) isolate: bool,
}

/// Supported `informal` subcommands.
#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// Parse and validate a Btor2 model and print its features as JSON.
    Info { model: PathBuf },
    /// Run one in-house engine on a model and print progress and the
    /// result as JSON lines (the child side of --isolate).
    #[command(hide = true)]
    Engine {
        name: String,
        model: PathBuf,
        #[arg(long, default_value_t = 60_000)]
        timeout_ms: u64,
        #[arg(long, default_value = "standard")]
        effort: String,
        #[arg(long)]
        max_depth: Option<u32>,
    },
    /// Print a Btor2 model in canonical form.
    Fmt { model: PathBuf },
    /// Check one model with the engine portfolio.
    Check {
        model: PathBuf,
        /// Engine configuration TOML (default: $INFORMAL_ENGINES, ./config/engines.toml,
        /// ~/.config/informal/engines.toml, or built-in embedded defaults).
        #[arg(long)]
        engines: Option<PathBuf>,
        /// Wall-clock budget in seconds.
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Only use these engines (comma-separated names).
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// Print structured JSON verdict summary to stdout.
        #[arg(long)]
        json: bool,
        /// Write the verdict's certificate into this directory, for a
        /// checker that shares no code with InFormal: a counterexample as
        /// an AIGER witness (aigsim), a proof as a witness circuit
        /// (Certifaiger), and `<model>.cert.json`, which says what was
        /// written (see docs/certificates.md).
        #[arg(long, value_name = "DIR")]
        certificate: Option<PathBuf>,
    },
    /// Load a model at bit level (AIGER, or Btor2 bit-blasted), preprocess
    /// it and print its size before and after; `--aag` prints ASCII AIGER,
    /// `--aig <PATH>` writes binary AIGER 1.9.
    Simp {
        model: PathBuf,
        #[arg(long)]
        aag: bool,
        /// Write binary AIGER 1.9 to this file.
        #[arg(long, value_name = "PATH")]
        aig: Option<PathBuf>,
        /// Keep raw AIGER 1.9 justice/fairness properties instead of running liveness-to-safety.
        #[arg(long)]
        raw: bool,
        /// Skip AIG preprocessing (COI/constant propagation) before exporting.
        #[arg(long)]
        no_simp: bool,
    },
    /// Lower SystemVerilog to Btor2 with svlang; immediate assertions
    /// become bad states.
    Lower {
        files: Vec<PathBuf>,
        #[arg(long)]
        top: Option<String>,
        /// Preprocessor defines (NAME or NAME=VALUE).
        #[arg(short = 'D')]
        define: Vec<String>,
        /// Leave out assertions in initial blocks that check a signal at
        /// time zero (otherwise not supported).
        #[arg(long)]
        skip_initial_checks: bool,
        /// Lower $isunknown as 0 and ===/!== against X/Z literals as 0/1 in 2-state.
        #[arg(long)]
        isunknown_is_false: bool,
        /// Reject all 4-state ===/!== comparisons instead of lowering known-operand ones in 2-state.
        #[arg(long)]
        strict_case_eq: bool,
        /// Lower X/Z constant bits ('x, out-of-range array reads) as 0 instead of fresh free inputs.
        #[arg(long)]
        x_zero: bool,
        /// Write `svmeta/v1` RTL semantic metadata JSON sidecar (RFC-000) to this path.
        #[arg(long)]
        emit_svmeta: Option<PathBuf>,
    },
    /// Run a JasperGold or VC Formal style Tcl script (or an interactive
    /// shell when no script is given).
    Shell {
        script: Option<PathBuf>,
        /// Command set: jg or vcf (default: detected from the script).
        #[arg(long)]
        flavor: Option<String>,
        /// Engine configuration TOML (default: $INFORMAL_ENGINES, ./config/engines.toml,
        /// ~/.config/informal/engines.toml, or built-in embedded defaults).
        #[arg(long)]
        engines: Option<PathBuf>,
        /// Scratch directory for generated models.
        #[arg(long, default_value = "informal_work")]
        workdir: PathBuf,
        /// Evaluate this Tcl before the script (repeatable).
        #[arg(short = 'c', long = "command")]
        commands: Vec<String>,
        /// Check the script instead of running it: nothing is elaborated
        /// or proved; every command and option informal would reject,
        /// ignore or does not know is listed with its line. Exit status 1
        /// when the script would not run to its end.
        #[arg(long)]
        check: bool,
        /// With --check: print the report as JSON.
        #[arg(long, requires = "check")]
        json: bool,
        /// Write structured JSON summary of proved/falsified/covered properties
        /// after executing the script (use `-` for stdout).
        #[arg(long, value_name = "PATH", conflicts_with = "check")]
        report_json: Option<PathBuf>,
        /// Write JUnit XML summary of proved/falsified/covered properties
        /// after executing the script.
        #[arg(long, value_name = "PATH", conflicts_with = "check")]
        junit: Option<PathBuf>,
        /// Exit with status 10 if any assertion has a counterexample (or cover is unreachable).
        #[arg(long, conflicts_with = "check")]
        fail_on_cex: bool,
        /// Write the certificate of every property the in-house engines
        /// settle into this directory, as `check --certificate` does for a
        /// model (docs/certificates.md).
        #[arg(long, value_name = "DIR", conflicts_with = "check")]
        certificate: Option<PathBuf>,
    },
    /// Serve one FPV session to an AI model as Model Context Protocol
    /// tools on standard input and output (docs/ai-interface.md). Replies
    /// are JSON; what the session prints goes to standard error.
    Mcp {
        /// What the model may do: read-only (read and prove), propose
        /// (changes wait for a person) or auto (changes apply at once,
        /// tagged AI-added; for an evaluation sandbox).
        #[arg(long, default_value = "propose")]
        mode: String,
        /// Scripts and design files are only opened below this directory.
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        engines: Option<PathBuf>,
        /// Scratch directory for generated models and traces.
        #[arg(long, default_value = "informal_work")]
        workdir: PathBuf,
        /// The longest time limit, in seconds, a prove call may ask for.
        #[arg(long, default_value_t = 300)]
        max_time: u64,
        /// Do not start a session: connect to the one a running desktop
        /// app serves and pass the messages through, so the model works
        /// on the session a person is looking at. Without a socket path,
        /// the most recently started app's. The app sets the mode; the
        /// other options are not used.
        #[arg(long, value_name = "SOCKET", num_args = 0..=1)]
        connect: Option<Option<PathBuf>>,
    },
    /// Shrink an AIGER model while two engines keep disagreeing on it, or
    /// while a test command keeps exiting 0 (delta debugging).
    Reduce {
        model: PathBuf,
        /// Two engine names; the model is kept interesting while they give
        /// the same two conflicting definitive verdicts as on the original.
        #[arg(long, value_delimiter = ',', num_args = 1)]
        disagree: Vec<String>,
        /// A shell command run on each candidate; `{}` is replaced by the
        /// candidate's path (else the path is appended). Exit 0 = keep.
        #[arg(long)]
        test: Option<String>,
        #[arg(long)]
        engines: Option<PathBuf>,
        /// Seconds per engine run (with --disagree).
        #[arg(long, default_value_t = 10)]
        timeout: u64,
        /// Where the reduced model is written (ASCII AIGER).
        #[arg(short, long, default_value = "reduced.aag")]
        out: PathBuf,
        /// Scratch directory for candidates.
        #[arg(long, default_value = "informal_work/reduce")]
        workdir: PathBuf,
    },
    /// Prove a property whose bad output is an OR of several terms part by
    /// part: one model per term, proved a few at a time with the
    /// invariant store carrying each certified invariant to the others,
    /// then the original with all of them (see docs/engines.md).
    Split {
        model: PathBuf,
        /// Wall-clock budget in seconds, for the terms and the original.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// Terms proved at once.
        #[arg(long, default_value_t = 4)]
        jobs: usize,
        /// Open OR nodes until there are this many terms.
        #[arg(long, default_value_t = 256)]
        max_terms: usize,
        /// Seconds per term in the first round; doubles every round.
        #[arg(long, default_value_t = 10)]
        slice: u64,
        /// Scratch directory for the term models and the private store.
        #[arg(long, default_value = "informal_work/split")]
        workdir: PathBuf,
        /// Only write the term models (kept in the scratch directory).
        #[arg(long)]
        write_only: bool,
    },
    /// Run engines over every model in a directory and log to the run database.
    Bench {
        dir: PathBuf,
        #[arg(long)]
        engines: Option<PathBuf>,
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Run every engine alone instead of the portfolio.
        #[arg(long)]
        each: bool,
        #[arg(long, default_value = "bench/runs.jsonl")]
        db: PathBuf,
        #[arg(long, value_delimiter = ',')]
        only: Vec<String>,
        /// Models checked at once. Keep it low with the rIC3 portfolio,
        /// which already uses 16 threads per model.
        #[arg(long, default_value_t = 1)]
        jobs: usize,
    },
    /// Batch equivalent-mutant filter via in-process Sequential Equivalence Checking (`check_sec`).
    EqFilter {
        /// Golden reference SystemVerilog file.
        #[arg(long)]
        golden: PathBuf,
        /// Top module name in both golden and mutant files.
        #[arg(long)]
        top: String,
        /// Clock signal name (empty for purely combinational modules).
        #[arg(long, default_value = "clk")]
        clock: String,
        /// Optional reset expression (e.g. `!rst_n`).
        #[arg(long)]
        reset: Option<String>,
        /// Use combinational keypoint LEC instead of full sequential SEC.
        #[arg(long)]
        lec: bool,
        /// X/Z modeling mode: `free`, `zero`, `gold_zero`, or `share`.
        #[arg(long, default_value = "zero")]
        x_mode: String,
        /// Per-mutant timeout in seconds.
        #[arg(long, default_value_t = 10)]
        timeout: u64,
        /// Engine configuration TOML (default: embedded defaults).
        #[arg(long)]
        engines: Option<PathBuf>,
        /// Scratch directory for miter models.
        #[arg(long, default_value = "informal_work/eq_filter")]
        workdir: PathBuf,
        /// Emit machine-readable JSON report to stdout.
        #[arg(long)]
        json: bool,
        /// Mutant SystemVerilog files to classify against `--golden`.
        mutants: Vec<PathBuf>,
    },
    /// Generate or verify single-source-of-truth Markdown reference manuals,
    /// `docs/reference/index.json`, and `llms.txt` from CLI, Tcl, and MCP registries.
    Docgen {
        /// Output directory for generated Markdown and JSON reference manuals.
        #[arg(long, default_value = "docs/reference")]
        out: PathBuf,
        /// Output path for AI documentation index (`llms.txt`); pass empty string to skip.
        #[arg(long, default_value = "llms.txt")]
        llms_out: PathBuf,
        /// Verify that generated files on disk match code without writing.
        #[arg(long)]
        check: bool,
    },
}

/// Convert a `--mem-gb` value into a 64-bit byte budget (`0.0` disables the
/// memory limit, matching the documented `--mem-gb 0` semantics).
///
/// Rejects negative values, `NaN`, non-finite values (`inf`/`-inf`), and
/// values that would overflow `u64` bytes.
pub fn mem_gb_to_bytes(gb: f64) -> anyhow::Result<u64> {
    if !gb.is_finite() || gb < 0.0 {
        bail!("invalid --mem-gb value {gb}: expected a finite non-negative number (0 = unlimited)");
    }
    if gb == 0.0 {
        return Ok(0);
    }
    let bytes = gb * 1e9;
    if !bytes.is_finite() || bytes >= (u64::MAX as f64) {
        bail!("invalid --mem-gb value {gb}: byte budget overflows 64-bit limit");
    }
    Ok((bytes as u64).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_gb_rejects_negative_nan_infinite_and_overflow() {
        for bad in [-1.0, -0.001, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let err = mem_gb_to_bytes(bad).unwrap_err();
            assert!(
                err.to_string().contains("--mem-gb"),
                "unexpected error for {bad}: {err}"
            );
        }
        // Values whose byte product exceeds u64::MAX (~1.84e19 bytes).
        for huge in [1e11, 2e10, f64::MAX] {
            let err = mem_gb_to_bytes(huge).unwrap_err();
            assert!(
                err.to_string().contains("overflow"),
                "expected overflow error for {huge}: {err}"
            );
        }
    }

    #[test]
    fn mem_gb_accepts_zero_and_valid_positive_values() {
        assert_eq!(mem_gb_to_bytes(0.0).unwrap(), 0);
        assert_eq!(mem_gb_to_bytes(2.5).unwrap(), 2_500_000_000);
        assert_eq!(mem_gb_to_bytes(16.0).unwrap(), 16_000_000_000);
        // Tiny positive budgets do not silently truncate to 0 (unlimited).
        assert_eq!(mem_gb_to_bytes(1e-12).unwrap(), 1);
    }

    #[test]
    fn mcp_connect_accepts_omitted_bare_and_explicit_socket() {
        let none = Cli::try_parse_from(["informal", "mcp"]).unwrap();
        match none.cmd {
            Cmd::Mcp { connect, .. } => assert_eq!(connect, None),
            _ => panic!("expected mcp subcommand"),
        }

        let bare = Cli::try_parse_from(["informal", "mcp", "--connect"]).unwrap();
        match bare.cmd {
            Cmd::Mcp { connect, .. } => assert_eq!(connect, Some(None)),
            _ => panic!("expected mcp subcommand"),
        }

        let explicit =
            Cli::try_parse_from(["informal", "mcp", "--connect", "/tmp/informal-app.sock"])
                .unwrap();
        match explicit.cmd {
            Cmd::Mcp { connect, .. } => {
                assert_eq!(connect, Some(Some(PathBuf::from("/tmp/informal-app.sock"))));
            }
            _ => panic!("expected mcp subcommand"),
        }

        let eq =
            Cli::try_parse_from(["informal", "mcp", "--connect=/tmp/informal-app.sock"]).unwrap();
        match eq.cmd {
            Cmd::Mcp { connect, .. } => {
                assert_eq!(connect, Some(Some(PathBuf::from("/tmp/informal-app.sock"))));
            }
            _ => panic!("expected mcp subcommand"),
        }

        let bare_before_flag =
            Cli::try_parse_from(["informal", "mcp", "--connect", "--mode", "auto"]).unwrap();
        match bare_before_flag.cmd {
            Cmd::Mcp { connect, mode, .. } => {
                assert_eq!(connect, Some(None));
                assert_eq!(mode, "auto");
            }
            _ => panic!("expected mcp subcommand"),
        }
    }
}
