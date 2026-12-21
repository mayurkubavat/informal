//! Delta-debugging subcommand (`informal reduce`) and POSIX shell quoting.

use crate::engines;
use anyhow::{bail, Context};
use informal_engine::{CheckRequest, ModelFormat, Verdict};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Options for `informal reduce`.
pub struct ReduceOpts {
    /// Input AIGER model (`.aig` or `.aag`) to shrink.
    pub model: PathBuf,
    /// Two engine names whose conflicting definitive verdicts define interestingness.
    pub disagree: Vec<String>,
    /// Optional shell test command (exit 0 = interesting).
    pub test: Option<String>,
    /// Optional engine configuration TOML path.
    pub engines: Option<PathBuf>,
    /// Per-engine timeout in seconds (used with `disagree`).
    pub timeout: u64,
    /// Destination path for the reduced ASCII AIGER model.
    pub out: PathBuf,
    /// Scratch directory for intermediate candidates.
    pub workdir: PathBuf,
}

/// Wrap `s` in POSIX single quotes, escaping embedded single quotes as `'\''`.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Build the `sh -c` test command for `candidate`, POSIX-quoting the path before
/// substituting `{}` (or appending it when `{}` is absent).
pub fn format_test_command(template: &str, candidate: &Path) -> String {
    let quoted = shell_quote(&candidate.display().to_string());
    if template.contains("{}") {
        template.replace("{}", &quoted)
    } else {
        format!("{template} {quoted}")
    }
}

/// Execute `informal reduce`: see [`informal_aig::reduce`].
pub fn run_reduce(opts: ReduceOpts) -> anyhow::Result<()> {
    use informal_aig::reduce;
    if !matches!(
        opts.model.extension().and_then(|e| e.to_str()),
        Some("aig" | "aag")
    ) {
        // A bit-blasted Btor2 model may carry non-constant initial values,
        // which AIGER cannot hold: the candidates would mean something else.
        bail!("reduce takes AIGER models (.aig, .aag)");
    }
    let g = informal_aig::load(&opts.model)?;
    std::fs::create_dir_all(&opts.workdir)?;
    let cand = opts.workdir.join("candidate.aig");
    let write = |h: &informal_aig::Aig| std::fs::write(&cand, informal_aig::aiger::write_binary(h));

    let mut check: Box<dyn FnMut(&informal_aig::Aig) -> bool> =
        match (opts.test.as_deref(), opts.disagree.len()) {
            (Some(template), 0) => {
                let cmd = format_test_command(template, &cand);
                Box::new(move |h| {
                    write(h).is_ok()
                        && std::process::Command::new("sh")
                            .arg("-c")
                            .arg(&cmd)
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status()
                            .is_ok_and(|s| s.success())
                })
            }
            (None, 2) => {
                let pair = engines::load_engines(opts.engines.as_deref(), &opts.disagree, false)?;
                let pair: Vec<_> = opts
                    .disagree
                    .iter()
                    .map(|n| pair.iter().find(|e| e.name() == n).cloned())
                    .collect::<Option<_>>()
                    .with_context(|| format!("engines {:?} not both found", opts.disagree))?;
                let req = CheckRequest::new(
                    cand.clone(),
                    ModelFormat::Aiger,
                    Duration::from_secs(opts.timeout),
                );
                let run = move |h: &informal_aig::Aig| -> Option<(Verdict, Verdict)> {
                    write(h).ok()?;
                    let mut v = Vec::new();
                    for e in &pair {
                        let ctx = informal_engine::RunContext::new(req.timeout);
                        let r = e.check(&req, &ctx).ok()?;
                        if !r.verdict.is_definitive() {
                            return None;
                        }
                        v.push(r.verdict);
                    }
                    let b = v.pop()?;
                    Some((v.pop()?, b))
                };
                let kind = |v: &Verdict| matches!(v, Verdict::Safe);
                let (a0, b0) = run(&g)
                    .context("the engines do not both give a definitive verdict on the original")?;
                if kind(&a0) == kind(&b0) {
                    bail!(
                        "{} and {} agree on the original ({})",
                        opts.disagree[0],
                        opts.disagree[1],
                        a0.label()
                    );
                }
                eprintln!(
                    "original: {} says {}, {} says {}",
                    opts.disagree[0],
                    a0.label(),
                    opts.disagree[1],
                    b0.label()
                );
                Box::new(move |h| {
                    run(h).is_some_and(|(a, b)| kind(&a) == kind(&a0) && kind(&b) == kind(&b0))
                })
            }
            _ => bail!("give either --disagree A,B or --test CMD"),
        };
    if opts.test.is_some() && !check(&g) {
        bail!("the test command does not succeed on the original model");
    }
    let (i, l, a) = reduce::size(&g);
    eprintln!("original: {i} inputs, {l} latches, {a} ANDs");
    let (h, tests) = reduce::reduce(&g, &mut check, |m| eprintln!("  {m}"));
    let (i, l, a) = reduce::size(&h);
    std::fs::write(&opts.out, informal_aig::aiger::write_ascii(&h))?;
    eprintln!(
        "reduced:  {i} inputs, {l} latches, {a} ANDs after {tests} tests -> {}",
        opts.out.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_escapes_metacharacters_and_single_quotes() {
        assert_eq!(shell_quote("plain.aig"), "'plain.aig'");
        assert_eq!(shell_quote("/tmp/a b/c.aig"), "'/tmp/a b/c.aig'");
        assert_eq!(shell_quote("it's.aig"), "'it'\\''s.aig'");
        assert_eq!(
            shell_quote("/tmp/$HOME/$(id);echo hi`uname`.aig"),
            "'/tmp/$HOME/$(id);echo hi`uname`.aig'"
        );
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn format_test_command_substitutes_or_appends_quoted_path() {
        let p = Path::new("/tmp/dir with spaces/it's $1.aig");
        let expected_q = "'/tmp/dir with spaces/it'\\''s $1.aig'";
        assert_eq!(
            format_test_command("checker --in {} --dup {}", p),
            format!("checker --in {expected_q} --dup {expected_q}")
        );
        assert_eq!(
            format_test_command("checker", p),
            format!("checker {expected_q}")
        );
    }

    #[cfg(unix)]
    #[test]
    fn shell_quote_preserves_literal_path_through_sh() {
        let tricky = "/tmp/my dir/it's $HOME $(echo NOPE);`id`";
        let cmd = format_test_command("printf '%s' {}", Path::new(tricky));
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&cmd)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8(out.stdout).unwrap(), tricky);
    }
}
