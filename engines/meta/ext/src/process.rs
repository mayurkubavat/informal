//! Child-process lifecycle, systemd scope guards, and in-memory AIGER staging.

use informal_engine::RunContext;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

/// In the child before `exec`: die with the thread that started it.
///
/// The process-group kill covers a timeout, a cancel, and a normal end, but not
/// `informal` itself being killed externally; setting `PR_SET_PDEATHSIG` ensures
/// no orphaned engine outlives its parent on Linux.
#[cfg(target_os = "linux")]
pub fn die_with_parent(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    let parent = std::process::id() as libc::pid_t;
    // SAFETY: only async-signal-safe calls between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // The parent may have died before the call above.
            if libc::getppid() != parent {
                libc::_exit(1);
            }
            Ok(())
        });
    }
}

/// No-op on non-Linux targets where `PR_SET_PDEATHSIG` is unavailable.
#[cfg(not(target_os = "linux"))]
pub fn die_with_parent(_cmd: &mut Command) {}

/// Kill the engine's whole process group (the engine and its children) BEFORE reaping.
pub(crate) fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: plain syscall on a process group id we created, called before `wait()`.
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

/// Stop a named systemd user scope without waiting; errors (already gone) are ignored.
fn stop_scope(unit: &str) {
    let _ = Command::new("systemctl")
        .args(["--user", "--no-block", "stop", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// RAII guard that stops a named `systemd-run --user --scope` unit on drop so
/// empty/leaked scopes never linger after errors, panics, or early cancellation.
pub(crate) struct ScopeGuard(String);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        stop_scope(&self.0);
    }
}

/// True when `systemd-run --user --scope` works here (checked once).
pub(crate) fn scopes_available() -> bool {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OK.get_or_init(|| {
        cfg!(target_os = "linux")
            && Command::new("systemd-run")
                .args(["--user", "--scope", "--quiet", "--collect", "true"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
    })
}

/// `--slice=rdev.slice` when that user unit exists, so a cluster job queue sees
/// an engine's scope and accounts for it inside the active job.
pub(crate) fn rdev_slice() -> Option<&'static str> {
    static OK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    OK.get_or_init(|| {
        Command::new("systemctl")
            .args(["--user", "cat", "rdev.slice"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
    .then_some("--slice=rdev.slice")
}

/// Build a [`Command`] wrapped in a uniquely named `systemd-run --user --scope`
/// with a clamped memory cap (`>= 1M`) when `limit_mb` is `Some` and user scopes
/// are available. Returns `(command, Option<ScopeGuard>)`.
pub(crate) fn scoped_command(
    program: &std::ffi::OsStr,
    tag: &str,
    limit_mb: Option<u64>,
) -> (Command, Option<ScopeGuard>) {
    let Some(mb) = limit_mb.filter(|_| scopes_available()) else {
        return (Command::new(program), None);
    };
    static SCOPES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let sanitized = tag.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "_");
    let unit = format!(
        "informal-{}-{}-{}.scope",
        std::process::id(),
        sanitized,
        SCOPES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let clamped_mb = mb.max(1);
    let mut c = Command::new("systemd-run");
    c.args(["--user", "--scope", "--quiet", "--collect"])
        .arg(format!("--unit={unit}"))
        .args(rdev_slice())
        .arg(format!("-pMemoryMax={clamped_mb}M"))
        .arg("-pMemorySwapMax=0")
        .arg(program);
    (c, Some(ScopeGuard(unit)))
}

/// A preprocessed or converted AIGER model held for a child process.
pub(crate) struct Staged {
    pub(crate) path: String,
    _file: std::fs::File,
    /// A real temporary file to remove when the run ends (not Linux).
    #[cfg(not(target_os = "linux"))]
    unlink: bool,
}

#[cfg(not(target_os = "linux"))]
impl Drop for Staged {
    fn drop(&mut self) {
        if self.unlink {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn stop_reason(ctx: &RunContext) -> &'static str {
    if ctx.cancel.is_cancelled() && !informal_engine::memory::was_shed(&ctx.cancel) {
        "cancelled"
    } else {
        ctx.stop_reason()
    }
}

pub(crate) fn is_ascii_aiger(path: &Path) -> bool {
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 4];
    f.read_exact(&mut hdr).is_ok() && &hdr == b"aag "
}

/// Load a model at bit level (bit-blasting Btor2 when needed), optionally
/// simplify it, lower any expression latch resets into AIGER 1.9 constraints,
/// and write binary AIGER to an anonymous in-memory file (Linux `memfd`) or
/// temporary `.aig` file. Returns `(staged, layout_changed)`.
pub(crate) fn stage_aiger(
    model: &Path,
    preprocess: bool,
    ctx: &RunContext,
) -> Result<(Staged, bool), String> {
    if ctx.should_stop() {
        return Err(stop_reason(ctx).into());
    }
    let g = informal_aig::load(model).map_err(|e| format!("bit-blast to AIGER failed: {e:#}"))?;
    let orig_latches = g.latches.len();
    let s = if preprocess {
        let Some((s, _)) = informal_aig::preprocess::simplify_until(&g, &|| ctx.should_stop())
        else {
            return Err(stop_reason(ctx).into());
        };
        s
    } else {
        g
    };
    if ctx.should_stop() {
        return Err(stop_reason(ctx).into());
    }
    let s = informal_aig::aiger::lower_expr_inits(&s);
    let layout_changed = preprocess || s.latches.len() != orig_latches;
    let bytes = informal_aig::aiger::write_binary(&s);
    stage_bytes(&bytes)
        .map(|staged| (staged, layout_changed))
        .ok_or_else(|| "staging AIGER model failed".into())
}

#[cfg(target_os = "linux")]
fn stage_bytes(bytes: &[u8]) -> Option<Staged> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    let name = std::ffi::CString::new("informal-model").ok()?;
    // No MFD_CLOEXEC: the engine process must inherit the descriptor.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), 0) };
    if fd < 0 {
        return None;
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(bytes).ok()?;
    Some(Staged {
        path: format!("/proc/self/fd/{fd}"),
        _file: file,
    })
}

#[cfg(not(target_os = "linux"))]
fn stage_bytes(bytes: &[u8]) -> Option<Staged> {
    // A process-wide counter, not a pointer: two staged models in a row
    // may reuse an address. The file is removed when `Staged` drops.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("informal-model-{}-{n}.aig", std::process::id()));
    std::fs::write(&path, bytes).ok()?;
    let file = std::fs::File::open(&path).ok()?;
    Some(Staged {
        path: path.to_string_lossy().into_owned(),
        _file: file,
        unlink: true,
    })
}
