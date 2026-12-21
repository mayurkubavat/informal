//! Script check mode (`informal shell --check`): what a JasperGold or VC
//! Formal script would get from informal, without elaborating or proving.
//!
//! While a check runs, the shell's commands record here instead of
//! failing: a rejected command or option is an `error` finding, an option
//! that is accepted and dropped an `ignored` one, a command informal does
//! not have an `unknown` one, and any other Tcl error (an unset variable, a
//! missing file) a `tcl` one. Each finding carries the script line of the
//! top-level command it came from.

use serde::Serialize;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// Severity / category of a finding recorded during `informal shell --check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// informal has the command but rejects this use (an unsupported
    /// option or construct): the script would stop here.
    Error,
    /// The command name is not one informal implements.
    Unknown,
    /// Accepted, with no effect.
    Ignored,
    /// A Tcl error outside informal's commands.
    Tcl,
}

/// A single diagnostic finding tied to a script file, line number, and command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Classification of the finding (error, unknown, ignored, or Tcl error).
    pub kind: Kind,
    /// Script file path where the top-level command appeared.
    pub file: String,
    /// 1-based line number of the top-level command in [`Finding::file`].
    pub line: u32,
    /// The command it is about (a vendor command name).
    pub command: String,
    /// Human-readable diagnostic message explaining the finding.
    pub message: String,
}

/// How often the script used one of informal's commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Uses {
    /// Number of invocations accepted and honoured by InFormal.
    pub honoured: u32,
    /// Number of invocations rejected due to unsupported options or arguments.
    pub rejected: u32,
}

/// Aggregated result of running [`super::Shell::check`] over a Tcl script tree.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Ordered list of findings encountered while walking the script.
    pub findings: Vec<Finding>,
    /// Per-command count of honoured vs. rejected invocations.
    pub commands: BTreeMap<String, Uses>,
}

impl Report {
    /// Count findings of a specific [`Kind`].
    pub fn count(&self, kind: Kind) -> usize {
        self.findings.iter().filter(|f| f.kind == kind).count()
    }

    /// True when the script would run to its end (ignored options aside).
    pub fn clean(&self) -> bool {
        self.findings.iter().all(|f| f.kind == Kind::Ignored)
    }

    /// One line per finding (`file:line: kind: message`), then a summary.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for f in &self.findings {
            let kind = match f.kind {
                Kind::Error => "error",
                Kind::Unknown => "unknown command",
                Kind::Ignored => "ignored",
                Kind::Tcl => "tcl error",
            };
            out += &format!("{}:{}: {kind}: {}\n", f.file, f.line, f.message);
        }
        let (honoured, rejected) = self
            .commands
            .values()
            .fold((0, 0), |(h, r), u| (h + u.honoured, r + u.rejected));
        out += &format!(
            "{} command(s) honoured, {} rejected, {} unknown, {} ignored option(s) or command(s), {} Tcl error(s)\n",
            honoured,
            rejected,
            self.count(Kind::Unknown),
            self.count(Kind::Ignored),
            self.count(Kind::Tcl)
        );
        out
    }
}

#[derive(Default)]
struct State {
    file: String,
    line: u32,
    /// First word of the top-level command being evaluated.
    word: String,
    report: Report,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// Return `true` when the current thread is executing inside [`super::Shell::check`].
pub fn active() -> bool {
    STATE.with(|s| s.borrow().is_some())
}

pub(super) fn start() {
    STATE.with(|s| *s.borrow_mut() = Some(State::default()));
}

pub(super) fn finish() -> Report {
    STATE.with(|s| s.borrow_mut().take().map(|s| s.report).unwrap_or_default())
}

/// The top-level command about to be evaluated.
pub(super) fn at(file: &str, line: u32, command: &str) {
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            st.file = file.to_string();
            st.line = line;
            st.word = command.split_whitespace().next().unwrap_or("").to_string();
        }
    });
}

pub(super) fn used(command: &str, ok: bool) {
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            let u = st.report.commands.entry(command.to_string()).or_default();
            if ok {
                u.honoured += 1;
            } else {
                u.rejected += 1;
            }
        }
    });
}

pub(super) fn finding(kind: Kind, command: &str, message: &str) {
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            let f = Finding {
                kind,
                file: st.file.clone(),
                line: st.line,
                command: command.to_string(),
                message: message.to_string(),
            };
            st.report.findings.push(f);
        }
    });
}

/// A Tcl error that ended a top-level command.
pub(super) fn tcl_error(message: &str) {
    let first = message.lines().next().unwrap_or("");
    match first.strip_prefix("invalid command name ") {
        Some(name) => {
            let name = name.trim_matches('"');
            finding(
                Kind::Unknown,
                name,
                &format!("{name}: not an informal command"),
            );
        }
        None => {
            let word = STATE.with(|s| s.borrow().as_ref().map(|s| s.word.clone()));
            finding(Kind::Tcl, &word.unwrap_or_default(), first);
        }
    }
}

/// The Tcl side of check mode: read a file, evaluate each complete
/// top-level command on its own, and report Tcl errors instead of stopping.
pub(super) const DRIVER: &str = r##"
proc ::informal::check_open {file} {
    if {[llength [info commands ::informal::tcl_open]]} { return [::informal::tcl_open $file r] }
    return [open $file r]
}
proc ::informal::check_run {file} {
    # Relative to the working directory, else to the script that names it.
    set here [file dirname [info script]]
    if {![file exists $file] && [file exists [file join $here $file]]} {
        set file [file join $here $file]
    }
    if {[catch {::informal::check_open $file} ch]} {
        ::informal::check_fail "cannot read $file"
        return
    }
    set text [read $ch]
    close $ch
    set saved [info script]
    info script $file
    set cmd ""
    set start 1
    set n 0
    foreach line [split $text \n] {
        incr n
        if {$cmd eq ""} { set start $n }
        append cmd $line \n
        if {![info complete $cmd] || [string index $line end] eq "\\"} continue
        if {[string trim $cmd] ne "" && [string index [string trimleft $cmd] 0] ne "#"} {
            ::informal::check_at $file $start [string trim $cmd]
            # An environment variable that is not set here is reported once
            # and given a placeholder, so the command is still checked.
            for {set try 0} {$try < 20} {incr try} {
                if {![catch {uplevel #0 $cmd} msg]} break
                if {[regexp {^can't read "(?:::)?env\((\w+)\)": no such variable} $msg -> var]} {
                    set ::env($var) "\${$var}"
                    ::informal::check_fail "environment variable $var is not set"
                    continue
                }
                ::informal::check_fail $msg
                break
            }
        }
        set cmd ""
    }
    if {[string trim $cmd] ne ""} {
        ::informal::check_at $file $start [string trim $cmd]
        ::informal::check_fail "the command is not complete (unbalanced braces or quotes)"
    }
    info script $saved
}
rename ::source ::informal::tcl_source
proc ::source {args} { ::informal::check_run [lindex $args end] }
rename ::exit ::informal::tcl_exit
proc ::exit {args} {}
# A check has no side effects: nothing is executed, written, deleted or
# moved. (This guards against what a flow script does in passing; it is not
# a sandbox for a hostile script.)
foreach c {exec socket load cd} {
    rename ::$c {}
    proc ::$c {args} [list ::informal::check_note $c "$c: not run in check mode"]
}
# The script's own messages are not part of the report.
rename ::puts ::informal::tcl_puts
proc ::puts {args} {
    set a $args
    if {[lindex $a 0] eq "-nonewline"} { set a [lrange $a 1 end] }
    if {[llength $a] == 2 && [lindex $a 0] ni {stdout stderr}} { ::informal::tcl_puts {*}$args }
}
rename ::open ::informal::tcl_open
proc ::open {name {mode r} args} {
    if {$mode in {r RDONLY}} { return [::informal::tcl_open $name r] }
    ::informal::check_note open "open $name $mode: nothing is written in check mode"
    return [::informal::tcl_open /dev/null w]
}
rename ::file ::informal::tcl_file
proc ::file {sub args} {
    foreach w {delete mkdir copy rename link attributes tempfile} {
        if {$sub ne "" && [string first $sub $w] == 0 && $sub ni {d m c r l a t}} {
            ::informal::check_note file "file $sub: not done in check mode"
            return ""
        }
    }
    uplevel 1 [list ::informal::tcl_file $sub {*}$args]
}
"##;
