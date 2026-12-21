//! Shared application state, worker dispatch, and sandboxed file/tool helpers.
//!
//! Holds the global caches (`DESIGN_FILES`, `PROP_NAMES`, `FLAVOR`,
//! `LAST_SESSION`) that let lightweight queries (`read_text`, `shell_complete`,
//! `ask`) answer immediately without queueing behind an active prove on the
//! shell worker thread.

use crate::ai;
use informal_fpv::{EngineLine, Flavor, ProveProgress, ProveSink, Reply, Request, Worker};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tauri::{AppHandle, Emitter, Manager};

/// Default relative working directory when the session has not reported one.
pub(crate) const WORKDIR: &str = "informal_work";

/// Set once the Tauri window exists; events emitted earlier (such as a
/// startup script's prove) are dropped safely.
pub(crate) static APP: OnceLock<AppHandle> = OnceLock::new();

/// Design file paths from the latest session snapshot, used by `read_text`.
pub(crate) static DESIGN_FILES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Property names from the latest session snapshot, used by `shell_complete`.
pub(crate) static PROP_NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Active Tcl flavor (`jg` or `vcf`), readable while a prove runs.
pub(crate) static FLAVOR: Mutex<Flavor> = Mutex::new(Flavor::Jg);

/// Full session JSON from the latest reply, used by Ask mode and `active_workdir`.
pub(crate) static LAST_SESSION: Mutex<serde_json::Value> = Mutex::new(serde_json::Value::Null);

/// Lock a mutex, recovering the inner guard if a previous holder panicked.
pub(crate) fn lock_or_recover<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Payload emitted for `"console-line"` events.
#[derive(Clone, Serialize)]
struct ConsoleLine<'a> {
    /// Line text from the shell or engine.
    text: &'a str,
    /// Stream classification: `"out"` or `"err"`.
    kind: &'static str,
}

/// Forwards prove progress, console lines, and engine logs from the shell
/// worker to both the Tauri window and the MCP/AI state.
pub(crate) struct EventSink(pub(crate) Arc<informal_mcp::State>);

impl ProveSink for EventSink {
    fn progress(&self, p: &ProveProgress) {
        self.0.progress(p);
        if let Some(app) = APP.get() {
            let _ = app.emit("prove-progress", p);
        }
    }

    fn line(&self, text: &str, err: bool) {
        self.0.line(text, err);
        if let Some(app) = APP.get() {
            let kind = if err { "err" } else { "out" };
            let _ = app.emit("console-line", ConsoleLine { text, kind });
        }
    }

    fn engine_log(&self, l: &EngineLine) {
        if let Some(app) = APP.get() {
            let _ = app.emit("engine-log", l);
        }
    }
}

/// Locate `config/engines.toml` from `INFORMAL_ENGINES`, by walking up from the
/// current directory, or from the checkout this binary was built from.
pub(crate) fn engines_config() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("INFORMAL_ENGINES") {
        return Some(p.into());
    }
    if let Ok(mut dir) = std::env::current_dir() {
        loop {
            let c = dir.join("config/engines.toml");
            if c.is_file() {
                return Some(c);
            }
            if !dir.pop() {
                break;
            }
        }
    }
    // When launched from macOS Finder / Dock / Spotlight, current_dir is `/`:
    // fall back to the checkout this binary was built from when present.
    let built_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/engines.toml");
    if built_root.is_file() {
        return Some(built_root);
    }
    None
}

/// Refresh cached `DESIGN_FILES`, `LAST_SESSION`, and `PROP_NAMES` from a
/// session JSON payload.
pub(crate) fn update_caches(session: &serde_json::Value) {
    if let Some(a) = session["design"]["files"].as_array() {
        let files = a
            .iter()
            .filter_map(|f| f.as_str().map(PathBuf::from))
            .collect();
        *lock_or_recover(&DESIGN_FILES) = files;
    }
    if !session.is_null() {
        *lock_or_recover(&LAST_SESSION) = session.clone();
    }
    if let Some(a) = session["props"].as_array() {
        let names = a
            .iter()
            .filter_map(|p| p["name"].as_str().map(String::from))
            .collect();
        *lock_or_recover(&PROP_NAMES) = names;
    }
}

/// Dispatch one request to the shell worker thread and refresh global caches.
pub(crate) async fn call(w: &Worker, req: Request) -> Reply {
    let w = w.clone();
    // While a command of the person's runs or waits, an agent's mutating tools
    // answer "busy" at once.
    let held = matches!(req, Request::Eval(_) | Request::Source(_))
        .then(|| {
            APP.get()
                .and_then(|a| a.try_state::<ai::Ai>().map(|ai| ai.api.state().foreign()))
        })
        .flatten();
    let r = tauri::async_runtime::spawn_blocking(move || {
        let _held = held;
        w.call(req)
    })
    .await
    .unwrap_or_else(|e| Reply {
        ok: false,
        result: e.to_string(),
        session: serde_json::Value::Null,
    });
    update_caches(&r.session);
    r
}

/// Return the session's active work directory (`LAST_SESSION["workdir"]` when
/// known, else the default relative [`WORKDIR`]).
pub(crate) fn active_workdir() -> PathBuf {
    let g = lock_or_recover(&LAST_SESSION);
    g.get("workdir")
        .and_then(|w| w.as_str())
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from(WORKDIR))
}

/// Quote `s` as a single literal Tcl 8.6 word.
///
/// Plain identifier/path tokens that do not start with `-` are returned as-is;
/// all other strings (including strings containing unbalanced `{`/`}`, spaces,
/// quotes, `$`, `[`, `]`, or `\`) are double-quoted with Tcl metacharacters
/// backslash-escaped so brace injection is impossible.
pub(crate) fn tcl_quote(s: &str) -> String {
    if !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'/' | b'-'))
    {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' | '"' | '$' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Read a `.vcd` or `.fst` trace file as text after validating it lies inside `workdir`.
pub(crate) fn trace_in(workdir: &Path, path: &Path) -> Result<String, String> {
    let p = vcd_in(workdir, path)?;
    std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", path.display()))
}

/// Canonical path of `path` when it is an existing `.vcd` or `.fst` file inside
/// `workdir` (symlinks and `..` resolved first), else an error.
pub(crate) fn vcd_in(workdir: &Path, path: &Path) -> Result<PathBuf, String> {
    let shown = path.display();
    let root = std::fs::canonicalize(workdir).map_err(|e| format!("{}: {e}", workdir.display()))?;
    let p = std::fs::canonicalize(path).map_err(|e| format!("{shown}: {e}"))?;
    let is_trace_ext = p.extension().is_some_and(|e| e == "vcd" || e == "fst");
    if !p.starts_with(&root) || !is_trace_ext || !p.is_file() {
        return Err(format!("{shown}: not a trace in {}", root.display()));
    }
    Ok(p)
}

/// Locate an executable named `name` on `path`.
///
/// Only plain executable names (`[A-Za-z0-9_-]+`) are accepted; any path
/// separator or shell metacharacter is rejected.
pub(crate) fn find_on_path(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    std::env::split_paths(path?)
        .map(|d| d.join(name))
        .find(|f| {
            use std::os::unix::fs::PermissionsExt;
            f.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Spawn `program` with one path argument in its own process group and reap it
/// asynchronously so no zombie process remains.
pub(crate) fn spawn_detached(program: &Path, arg: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut child = Command::new(program)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Read a text file only when it resides under `root` or appears in `files`.
pub(crate) fn text_in(root: &Path, files: &[PathBuf], path: &Path) -> Result<String, String> {
    let shown = path.display();
    let p = std::fs::canonicalize(path).map_err(|e| format!("{shown}: {e}"))?;
    let root = std::fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let listed = files
        .iter()
        .any(|f| std::fs::canonicalize(f).is_ok_and(|f| f == p));
    if !p.starts_with(&root) && !listed {
        return Err(format!(
            "{shown}: not under {} or in the design files",
            root.display()
        ));
    }
    std::fs::read_to_string(&p).map_err(|e| format!("{shown}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::{find_on_path, spawn_detached, tcl_quote, text_in, trace_in, vcd_in};

    #[test]
    fn tcl_quote_handles_braces_and_metachars() {
        assert_eq!(tcl_quote("foo/bar.sv"), "foo/bar.sv");
        assert_eq!(tcl_quote("a_never9"), "a_never9");
        assert_eq!(tcl_quote(""), "\"\"");
        assert_eq!(tcl_quote("-flag"), "\"-flag\"");
        assert_eq!(
            tcl_quote("dir with spaces/a} ; exec id ; {b.sv"),
            "\"dir with spaces/a} ; exec id ; {b.sv\""
        );
        assert_eq!(
            tcl_quote(r#"a$b[exec id]"c\d"#),
            r#""a\$b\[exec id\]\"c\\d""#
        );
    }

    #[test]
    fn text_reads_only_the_repo_and_design_files() {
        let base = std::env::temp_dir().join(format!("informal-app-text-{}", std::process::id()));
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join("tests")).unwrap();
        std::fs::write(repo.join("tests/run.tcl"), "assert -name a {x}\n").unwrap();
        std::fs::write(base.join("ip.sv"), "module ip; endmodule\n").unwrap();
        std::fs::write(base.join("secret.txt"), "no").unwrap();
        let files = vec![base.join("ip.sv")];
        assert!(text_in(&repo, &files, &repo.join("tests/run.tcl"))
            .unwrap()
            .contains("assert"));
        assert!(text_in(&repo, &files, &base.join("ip.sv"))
            .unwrap()
            .contains("module ip"));
        assert!(text_in(&repo, &files, &base.join("secret.txt")).is_err());
        assert!(text_in(&repo, &files, &repo.join("../secret.txt")).is_err());
        assert!(text_in(&repo, &[], &base.join("ip.sv")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn trace_reads_only_vcd_inside_the_workdir() {
        let base = std::env::temp_dir().join(format!("informal-app-trace-{}", std::process::id()));
        let work = base.join("informal_work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join("a.vcd"), "$enddefinitions $end\n").unwrap();
        std::fs::write(work.join("prop_0.btor2"), "1 sort bitvec 1\n").unwrap();
        std::fs::write(base.join("outside.vcd"), "x").unwrap();
        assert!(trace_in(&work, &work.join("a.vcd"))
            .unwrap()
            .contains("$enddefinitions"));
        assert!(trace_in(&work, &work.join("prop_0.btor2")).is_err());
        assert!(trace_in(&work, &work.join("../outside.vcd")).is_err());
        assert!(trace_in(&work, &base.join("outside.vcd")).is_err());
        assert!(trace_in(&work, &work.join("missing.vcd")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn surfer_opens_only_vcd_inside_the_workdir() {
        let base = std::env::temp_dir().join(format!("informal-app-surfer-{}", std::process::id()));
        let work = base.join("informal_work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::write(work.join("a.vcd"), "$enddefinitions $end\n").unwrap();
        std::fs::write(work.join("prop_0.btor2"), "1 sort bitvec 1\n").unwrap();
        std::fs::write(base.join("outside.vcd"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("outside.vcd"), work.join("link.vcd")).unwrap();
        let ok = vcd_in(&work, &work.join("a.vcd")).unwrap();
        assert!(ok.is_absolute() && ok.ends_with("informal_work/a.vcd"));
        assert!(vcd_in(&work, &work.join("sub/../a.vcd")).is_ok());
        for bad in [
            "prop_0.btor2",
            "../outside.vcd",
            "link.vcd",
            "missing.vcd",
            "sub",
        ] {
            assert!(
                vcd_in(&work, &work.join(bad)).is_err(),
                "{bad} must be refused"
            );
        }
        assert!(vcd_in(&work, &base.join("outside.vcd")).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn tools_are_found_on_path_by_plain_name_only() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("informal-app-path-{}", std::process::id()));
        let (bin, other) = (base.join("bin"), base.join("other"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let exe = bin.join("surfer");
        std::fs::write(
            &exe,
            "#!/bin/sh\necho \"$1\" > \"$(dirname \"$0\")/opened\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(other.join("surfer"), "not executable").unwrap();
        let path = std::env::join_paths([&other, &bin]).unwrap();
        assert_eq!(find_on_path("surfer", Some(&path)), Some(exe.clone()));
        assert_eq!(
            find_on_path("surfer", Some(&std::env::join_paths([&other]).unwrap())),
            None
        );
        assert_eq!(find_on_path("../bin/surfer", Some(&path)), None);
        assert_eq!(find_on_path("", Some(&path)), None);
        assert_eq!(find_on_path("surfer", None), None);
        // The detached spawn runs the tool with the trace path and returns.
        spawn_detached(&exe, &base.join("t.vcd")).unwrap();
        let opened = bin.join("opened");
        let t = std::time::Instant::now();
        while !opened.exists() && t.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            std::fs::read_to_string(&opened).unwrap().trim(),
            base.join("t.vcd").display().to_string()
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
