//! Source locations and diagnostic records for UPF/CPF parsing and resolution.

use serde::{Deserialize, Serialize};

/// Source location captured from Tcl `info frame -1` via `informal_tcl::caller_location()`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UpfLoc {
    /// Source file path.
    pub file: String,
    /// 1-based line number within `file`.
    pub line: u32,
}

impl UpfLoc {
    /// Captures the current Tcl caller file and line, if running inside a sourced script.
    pub fn from_tcl() -> Option<Self> {
        informal_tcl::caller_location().map(|(file, line)| Self { file, line })
    }

    /// Formats an optional `UpfLoc` as `file:line` or `<inline>:0`.
    pub fn display_opt(loc: Option<&Self>) -> String {
        match loc {
            Some(l) => format!("{}:{}", l.file, l.line),
            None => "<inline>:0".to_string(),
        }
    }
}

/// Severity level of a UPF/CPF parse or resolution diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagSeverity {
    /// Hard error indicating invalid or inconsistent power intent.
    Error,
    /// Warning highlighting risky or potentially ambiguous intent.
    Warning,
    /// Informational note.
    Note,
}

/// Diagnostic emitted during UPF/CPF parsing or two-phase resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpfDiag {
    /// Stable rule or diagnostic identifier (e.g. `UPF_W001`).
    pub rule_id: String,
    /// Diagnostic severity.
    pub severity: DiagSeverity,
    /// Human-readable diagnostic message.
    pub message: String,
    /// Source file and line where the diagnostic originated, if known.
    pub loc: Option<UpfLoc>,
}
