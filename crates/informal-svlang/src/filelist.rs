//! Simulator file-list (`-f`, `-F`, `-C`, `+incdir+`, `+define+`, `-v`, `-y`,
//! `+libext+`, `-timescale`, `$VAR` expansion) helpers backed by
//! `svlang::source::FileList` (decision D14).

use std::path::Path;

pub use svlang::source::{
    Diagnostic as FileListDiagnostic, Dialect, Env, FileList, Item as FileListItem,
    Origin as FileListOrigin, ProcessEnv, Severity as FileListSeverity,
};

/// Parse simulator-style compile arguments and `-f` / `-F` / `-C` file lists
/// relative to `cwd` using [`svlang::source::FileList`] with `Dialect::Any` and
/// the current process environment.
pub fn parse_filelist_args<I, S>(args: I, cwd: &Path) -> FileList
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    FileList::read_args(args, cwd, Dialect::Any, &ProcessEnv)
}
