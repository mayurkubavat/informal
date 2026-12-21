//! Tcl shell (`informal shell`) and Model Context Protocol server (`informal mcp`).

use crate::{engines, repl, report};
use anyhow::{bail, Context};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Options for `informal shell`.
pub struct ShellOpts {
    /// Optional Tcl script to execute (interactive REPL if omitted).
    pub script: Option<PathBuf>,
    /// Optional command flavor (`jg` or `vcf`; auto-detected if omitted).
    pub flavor: Option<String>,
    /// Optional engine configuration TOML path.
    pub engines: Option<PathBuf>,
    /// Scratch directory for generated formal models.
    pub workdir: PathBuf,
    /// Inline Tcl commands evaluated before sourcing `script`.
    pub commands: Vec<String>,
    /// Lint/check the script without elaborating or proving.
    pub check: bool,
    /// With `check`: emit the check report as JSON.
    pub json: bool,
    /// Optional output path for a structured JSON property report (`-` for stdout).
    pub report_json: Option<PathBuf>,
    /// Optional output path for a JUnit XML property report.
    pub junit: Option<PathBuf>,
    /// Exit with status 10 if any assertion has a CEX or cover is unreachable.
    pub fail_on_cex: bool,
    /// Optional directory where settled property certificates are written.
    pub certificate: Option<PathBuf>,
    /// Whether to isolate in-house engines in child processes.
    pub isolate: bool,
}

/// Execute `informal shell` in check mode, batch mode, or interactive REPL mode.
pub fn run_shell(opts: ShellOpts) -> anyhow::Result<()> {
    let text = match &opts.script {
        Some(p) => {
            std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?
        }
        None => String::new(),
    };
    let flavor = match opts.flavor.as_deref() {
        Some(f) => informal_fpv::Flavor::parse(f)
            .with_context(|| format!("unknown flavor {f} (jg or vcf)"))?,
        None => informal_fpv::detect_flavor(&text),
    };
    if opts.check {
        let script = opts.script.context("--check needs a script")?;
        let session = informal_fpv::Session::new(Vec::new(), opts.workdir);
        let shell = informal_fpv::Shell::new(session, flavor);
        let report = shell.check(&script);
        if opts.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print!("{}", report.text());
        }
        std::process::exit(if report.clean() { 0 } else { 1 });
    }
    let mut loaded = informal_engines_ext::load_or_default(opts.engines.as_deref())?;
    loaded.extend(engines::in_house(opts.isolate)?);
    let mut session = informal_fpv::Session::new(loaded, opts.workdir);
    session.certificates = opts.certificate;
    if opts.script.is_none() && opts.commands.is_empty() {
        repl::run(session, flavor, &opts.commands)?;
    } else {
        let shell = informal_fpv::Shell::new(session, flavor);
        for c in &opts.commands {
            if let Err(e) = shell.eval(c) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        if let Some(p) = &opts.script {
            if let Err(e) = shell.source(p) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        if opts.report_json.is_some() || opts.junit.is_some() || opts.fail_on_cex {
            let s = shell.session.borrow();
            let rep = report::write_shell_reports(
                &s,
                opts.report_json.as_deref(),
                opts.junit.as_deref(),
            )?;
            if opts.fail_on_cex && (rep.summary.cex > 0 || rep.summary.unreachable > 0) {
                std::process::exit(10);
            }
        }
    }
    Ok(())
}

/// Options for `informal mcp`.
pub struct McpOpts {
    /// Permission mode (`read-only`, `propose`, or `auto`).
    pub mode: String,
    /// Workspace root below which scripts and design files may be opened.
    pub root: PathBuf,
    /// Optional engine configuration TOML path.
    pub engines: Option<PathBuf>,
    /// Scratch directory for generated models and traces.
    pub workdir: PathBuf,
    /// Maximum time limit (in seconds) allowed per `prove` call.
    pub max_time: u64,
    /// Optional socket relay target (`Some(None)` selects newest desktop socket).
    pub connect: Option<Option<PathBuf>>,
    /// Whether to isolate in-house engines in child processes.
    pub isolate: bool,
}

/// Execute `informal mcp`, either relaying to a desktop workbench socket or
/// serving a standalone FPV session over stdio.
pub fn run_mcp(opts: McpOpts) -> anyhow::Result<()> {
    if let Some(socket) = opts.connect {
        let socket = match socket {
            Some(s) if !s.as_os_str().is_empty() => s,
            _ => informal_mcp::socket::newest().with_context(|| {
                format!(
                    "no desktop app is serving a session (no socket in {})",
                    informal_mcp::socket::dir().display()
                )
            })?,
        };
        return relay(&socket);
    }
    let mode = informal_mcp::Mode::parse(&opts.mode)
        .with_context(|| format!("unknown mode {} (read-only, propose or auto)", opts.mode))?;
    let mut all = match &opts.engines {
        Some(p) if !p.is_file() => {
            eprintln!(
                "informal: no {}: using the in-house engines only",
                p.display()
            );
            Vec::new()
        }
        other => informal_engines_ext::load_or_default(other.as_deref())?,
    };
    all.extend(engines::in_house(opts.isolate)?);
    let out = protocol_output()?;
    let api = informal_mcp::Api::spawn(
        all,
        opts.workdir.clone(),
        informal_mcp::Options {
            mode,
            root: opts.root,
            workdir: opts.workdir,
            max_time: Duration::from_secs(opts.max_time.max(1)),
        },
    );
    informal_mcp::serve(std::sync::Arc::new(api), std::io::stdin().lock(), out)?;
    Ok(())
}

/// Where the protocol's messages go: the process's standard output, which
/// from here on is no longer file descriptor 1. Tcl's `puts`, the report
/// tables and anything an engine prints write there, and would corrupt the
/// message stream, so descriptor 1 now leads to standard error.
#[cfg(unix)]
fn protocol_output() -> anyhow::Result<std::fs::File> {
    use std::os::fd::FromRawFd;
    // SAFETY: plain descriptor calls; `saved` is a fresh descriptor that
    // nothing else owns, so the File may own it.
    unsafe {
        let saved = libc::dup(1);
        if saved < 0 || libc::dup2(2, 1) < 0 {
            bail!("cannot redirect standard output");
        }
        Ok(std::fs::File::from_raw_fd(saved))
    }
}

/// `informal mcp --connect`: standard input to the socket, the socket to
/// standard output, until either side ends.
#[cfg(unix)]
fn relay(socket: &Path) -> anyhow::Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    /// Plain reads and writes, each piece passed on at once (the messages
    /// are lines, and the other side waits for each).
    fn pass(mut from: impl Read, mut to: impl Write) -> std::io::Result<()> {
        let mut buf = [0u8; 64 * 1024];
        loop {
            match from.read(&mut buf)? {
                0 => return Ok(()),
                n => {
                    to.write_all(&buf[..n])?;
                    to.flush()?;
                }
            }
        }
    }
    let stream = UnixStream::connect(socket)
        .with_context(|| format!("connecting to {}", socket.display()))?;
    let to_app = stream.try_clone()?;
    std::thread::spawn(move || {
        let _ = pass(std::io::stdin().lock(), &to_app);
        // End of input: tell the app, which then ends its side.
        let _ = to_app.shutdown(std::net::Shutdown::Write);
    });
    pass(stream, std::io::stdout().lock())?;
    Ok(())
}

#[cfg(not(unix))]
fn relay(_socket: &Path) -> anyhow::Result<()> {
    bail!("--connect needs a Unix socket")
}

#[cfg(not(unix))]
fn protocol_output() -> anyhow::Result<std::io::Stdout> {
    Ok(std::io::stdout())
}
