//! Option parsing, diagnostic notes, and environment variable expansion for
//! `informal-compat` Tcl commands.
//!
//! # Invariants
//!
//! - [`Args::parse`] separates `-flag` options (by declared arity) from
//!   positional arguments. Options listed in `ignore` emit a non-fatal note
//!   and consume their declared argument count; if fewer than `n` trailing
//!   arguments remain, parsing returns an explicit error instead of panicking
//!   or slicing out of bounds.
//! - The POSIX/Tcl end-of-options sentinel `--` terminates option recognition
//!   so all subsequent tokens—including `-`-prefixed names—are preserved as
//!   positional arguments.
//! - Negative numeric literals (e.g. `-1`) are treated as positional values,
//!   not option flags.
//! - [`expand_env`] caches its compiled regular expression in a process-wide
//!   [`OnceLock`] so repeated filelist and path expansions do not recompile
//!   the regex.

use super::check;
use std::sync::OnceLock;

/// Emit a diagnostic note for an accepted-and-ignored vendor option or command.
///
/// During check mode (`informal shell --check`) the note is recorded as an
/// [`check::Kind::Ignored`] finding; during normal execution it is printed to
/// `stderr`.
pub(super) fn note(msg: &str) {
    if check::active() {
        let cmd = msg.split([':', ' ']).next().unwrap_or("");
        check::finding(check::Kind::Ignored, cmd, msg);
    } else {
        eprintln!("informal: {msg}");
    }
}

/// Command words after the name, with `-opt value` pairs pulled out.
pub(super) struct Args {
    pub(super) cmd: String,
    pub(super) pos: Vec<String>,
    pub(super) opts: Vec<(String, Vec<String>)>,
}

impl Args {
    /// Parse a Tcl argv slice (`a[0]` is the invoked command name).
    ///
    /// `arity` gives the number of values each supported option takes; options
    /// in `ignore` (with their arity) are validated for argument count and
    /// dropped with a [`note`]. A standalone `--` token stops option parsing
    /// and forwards every remaining token into [`Args::pos`].
    pub(super) fn parse(
        a: &[String],
        arity: &[(&str, usize)],
        ignore: &[(&str, usize)],
    ) -> Result<Args, String> {
        let cmd = a
            .first()
            .map(|s| s.rsplit("::").next().unwrap_or(s))
            .unwrap_or("")
            .to_string();
        let mut out = Args {
            cmd: cmd.clone(),
            pos: Vec::new(),
            opts: Vec::new(),
        };
        let mut i = 1;
        while i < a.len() {
            let w = &a[i];
            if w == "--" {
                out.pos.extend(a[i + 1..].iter().cloned());
                break;
            }
            if w.starts_with('-')
                && w.len() > 1
                && !w[1..].starts_with(|c: char| c.is_ascii_digit())
            {
                if let Some(&(_, n)) = arity.iter().find(|(o, _)| o == w) {
                    let end = i
                        .checked_add(1)
                        .and_then(|j| j.checked_add(n))
                        .filter(|&e| e <= a.len())
                        .ok_or_else(|| format!("{cmd}: option {w} needs {n} value(s)"))?;
                    out.opts.push((w.clone(), a[i + 1..end].to_vec()));
                    i = end;
                    continue;
                }
                if let Some(&(_, n)) = ignore.iter().find(|(o, _)| o == w) {
                    let end = i
                        .checked_add(1)
                        .and_then(|j| j.checked_add(n))
                        .filter(|&e| e <= a.len())
                        .ok_or_else(|| format!("{cmd}: option {w} needs {n} value(s)"))?;
                    note(&format!("{cmd}: ignoring {w} (vendor engine/GUI option)"));
                    i = end;
                    continue;
                }
                return Err(format!("{cmd}: unsupported option {w}"));
            }
            out.pos.push(w.clone());
            i += 1;
        }
        Ok(out)
    }

    pub(super) fn flag(&self, o: &str) -> bool {
        self.opts.iter().any(|(k, _)| k == o)
    }

    pub(super) fn val(&self, o: &str) -> Option<&str> {
        self.opts
            .iter()
            .rev()
            .find(|(k, _)| k == o)
            .and_then(|(_, v)| v.first())
            .map(String::as_str)
    }

    pub(super) fn all<'a>(&'a self, o: &'a str) -> impl Iterator<Item = &'a Vec<String>> + 'a {
        self.opts
            .iter()
            .filter(move |(k, _)| k == o)
            .map(|(_, v)| v)
    }
}

/// Expand `$VAR`, `${VAR}`, and `$(VAR)` from the environment, as filelists allow.
pub(super) fn expand_env(s: &str) -> String {
    static ENV_RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = ENV_RE.get_or_init(|| {
        regex::Regex::new(r"\$\{(\w+)\}|\$\((\w+)\)|\$(\w+)").expect("valid env var regex")
    });
    re.replace_all(s, |c: &regex::Captures| {
        let k = c.get(1).or(c.get(2)).or(c.get(3)).unwrap().as_str();
        std::env::var(k).unwrap_or_default()
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn truncated_ignored_option_at_end_returns_error_without_panicking() {
        let argv = words(&["elaborate", "-top", "dut", "-loop_limit"]);
        let err = Args::parse(&argv, &[("-top", 1)], &[("-loop_limit", 1)])
            .err()
            .expect("missing value for ignored option must fail cleanly");
        assert!(
            err.contains("elaborate: option -loop_limit needs 1 value(s)"),
            "unexpected error: {err}"
        );

        let argv2 = words(&["cmd", "-ign2", "only_one"]);
        let err2 = Args::parse(&argv2, &[], &[("-ign2", 2)])
            .err()
            .expect("truncated 2-arg ignored option must fail cleanly");
        assert!(
            err2.contains("cmd: option -ign2 needs 2 value(s)"),
            "unexpected error: {err2}"
        );

        // Properly supplied ignored options succeed and advance cleanly.
        let ok = Args::parse(
            &words(&["elaborate", "-loop_limit", "64", "-top", "dut"]),
            &[("-top", 1)],
            &[("-loop_limit", 1)],
        )
        .expect("complete ignored option should succeed");
        assert_eq!(ok.val("-top"), Some("dut"));
        assert!(ok.pos.is_empty());
    }

    #[test]
    fn double_dash_ends_option_parsing_for_dash_prefixed_positionals() {
        let parsed = Args::parse(
            &words(&["assert", "-name", "a1", "--", "-expr_like", "--", "-z"]),
            &[("-name", 1)],
            &[],
        )
        .expect("-- should treat trailing dash-prefixed tokens as positional");
        assert_eq!(parsed.val("-name"), Some("a1"));
        assert_eq!(parsed.pos, vec!["-expr_like", "--", "-z"]);

        // Trailing `--` with no following arguments is allowed.
        let trailing = Args::parse(&words(&["cmd", "-f", "--"]), &[("-f", 0)], &[])
            .expect("trailing -- should succeed");
        assert!(trailing.flag("-f"));
        assert!(trailing.pos.is_empty());
    }

    #[test]
    fn expand_env_expands_all_syntaxes_and_reuses_cached_regex() {
        let k1 = format!("INFORMAL_ARGS_TEST_A_{}", std::process::id());
        let k2 = format!("INFORMAL_ARGS_TEST_B_{}", std::process::id());
        let unset = format!("INFORMAL_ARGS_UNSET_{}", std::process::id());
        std::env::set_var(&k1, "/rtl/base");
        std::env::set_var(&k2, "top.sv");
        std::env::remove_var(&unset);

        let input = format!("${k1}/${{{k2}}}/$({k2})/${unset}/plain");
        let first = expand_env(&input);
        let second = expand_env(&input);
        assert_eq!(first, "/rtl/base/top.sv/top.sv//plain");
        assert_eq!(second, first);
        assert_eq!(expand_env("no_vars_here"), "no_vars_here");

        std::env::remove_var(&k1);
        std::env::remove_var(&k2);
    }
}
