//! A real Tcl 8.6 interpreter, embedded through the C API.
//!
//! Formal verification scripts are ordinary Tcl (procs, `foreach`, `expr`,
//! `source`, namespaces), so the compatibility layer runs them in the real
//! interpreter rather than a look-alike, and only adds the tool commands.
//! Commands are Rust closures that take their words as strings and return a
//! string result or an error message.

#![warn(missing_docs)]

mod ffi_safe;

use std::path::Path;

/// What a command returns to Tcl.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    /// A plain string result.
    Str(String),
    /// A proper Tcl list, so scripts can `foreach` over it.
    List(Vec<String>),
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Str(s)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(s.into())
    }
}
impl From<()> for Value {
    fn from(_: ()) -> Self {
        Value::Str(String::new())
    }
}
impl From<Vec<String>> for Value {
    fn from(v: Vec<String>) -> Self {
        Value::List(v)
    }
}

/// A command body: gets the command words (`args[0]` is the name).
pub type Command = Box<dyn FnMut(&[String]) -> Result<Value, String>>;

/// A Tcl error from `eval`, with Tcl's `errorInfo` stack trace.
#[derive(Debug, Clone)]
pub struct TclError {
    /// Short error message returned by Tcl.
    pub message: String,
    /// Full Tcl `errorInfo` stack trace.
    pub info: String,
}

impl std::fmt::Display for TclError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.info)
    }
}
impl std::error::Error for TclError {}

/// One Tcl interpreter. Not `Send`: Tcl interpreters belong to one thread.
pub struct Interp {
    raw: ffi_safe::RawInterp,
}

/// Where the Rust command now running was called from: the script file and
/// line, from Tcl's `info frame` (Tcl 8.6 tracks lines for code read by
/// `source`, including loop and proc bodies defined in that file). `None`
/// outside a command callback, or when the call did not come from a file
/// (a console line, `eval` of a built string).
pub fn caller_location() -> Option<(String, u32)> {
    // The evaluated `info frame` runs one level below the command, so -1
    // is the command's own frame. Interpreter result state is preserved across
    // this query via `Tcl_SaveInterpState`/`Tcl_RestoreInterpState`.
    let text = ffi_safe::eval_in_current_preserving_result("info frame -1")?;
    let dict = list_words(&text);
    let get = |k: &str| {
        dict.chunks(2)
            .find(|kv| kv.len() == 2 && kv[0] == k)
            .map(|kv| kv[1].clone())
    };
    let file = get("file")?;
    let line = get("line")?.parse().ok()?;
    Some((file, line))
}

/// The script being sourced (`info script`) while a Rust command runs;
/// `None` outside a command or when no `source` is in progress.
pub fn current_script() -> Option<String> {
    ffi_safe::eval_in_current_preserving_result("info script").filter(|text| !text.is_empty())
}

/// Split a Tcl list the simple way `info frame` needs: words separated by
/// spaces, `{...}` groups (nested) kept whole without the outer braces.
fn list_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let mut w = String::new();
        if c == '{' {
            chars.next();
            let mut depth = 1;
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        w.push('\\');
                        if let Some(next) = chars.next() {
                            w.push(next);
                        }
                    }
                    '{' => {
                        depth += 1;
                        w.push(c);
                    }
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                        w.push(c);
                    }
                    _ => w.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                if c == '\\' {
                    chars.next();
                }
                if let Some(c) = chars.next() {
                    w.push(c);
                }
            }
        }
        out.push(w);
    }
    out
}

impl Interp {
    /// A fresh interpreter with the Tcl library loaded (so `parray`,
    /// `auto_load` and friends work when the library is installed).
    pub fn new() -> Self {
        Self {
            raw: ffi_safe::RawInterp::new(),
        }
    }

    /// Define (or replace) a command.
    pub fn register(&self, name: &str, cmd: Command) {
        self.raw.register(name, cmd);
    }

    /// Evaluate a script at global level.
    pub fn eval(&self, script: &str) -> Result<String, TclError> {
        self.raw.eval_global(script)
    }

    /// `source` a file (sets `info script`, so relative paths inside work
    /// the way Tcl scripts resolve them).
    pub fn eval_file(&self, path: &Path) -> Result<String, TclError> {
        self.raw.eval_file(path)
    }

    /// Read a global Tcl variable, returning `None` if it is unset.
    pub fn get_var(&self, name: &str) -> Option<String> {
        self.raw.get_var(name)
    }

    /// Set a global Tcl variable to `value`.
    pub fn set_var(&self, name: &str, value: &str) {
        self.raw.set_var(name, value);
    }

    /// True when `script` is a complete command (no open braces or quotes);
    /// the REPL keeps reading lines until it is.
    pub fn is_complete(script: &str) -> bool {
        ffi_safe::RawInterp::is_complete(script)
    }
}

impl Default for Interp {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn evaluates_tcl() {
        let i = Interp::new();
        assert_eq!(i.eval("expr {6 * 7}").unwrap(), "42");
        assert_eq!(
            i.eval("proc sq {x} {expr {$x*$x}}; set r {}; foreach v {1 2 3} {lappend r [sq $v]}; set r")
                .unwrap(),
            "1 4 9"
        );
    }

    #[test]
    fn rust_commands_get_words_and_return_lists() {
        let i = Interp::new();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s = seen.clone();
        i.register(
            "assert",
            Box::new(move |a| {
                s.borrow_mut().push(a.to_vec());
                Ok(vec!["p 1".to_string(), "q".to_string()].into())
            }),
        );
        let out = i
            .eval("set n x; assert -name $n {a |-> b}; llength [assert]")
            .unwrap();
        assert_eq!(out, "2");
        assert_eq!(seen.borrow()[0], ["assert", "-name", "x", "a |-> b"]);
    }

    /// A command that evaluates Tcl which calls the same command gets an
    /// error from the inner call (not a second `&mut` to its closure).
    #[test]
    fn a_command_that_reaches_itself_is_an_error() {
        let i = Interp::new();
        i.register(
            "again",
            Box::new(|_| {
                let inner = ffi_safe::eval_in_current("again").expect("active interp");
                let msg = inner.expect_err("reentrant call must fail");
                assert!(msg.contains("called from inside itself"), "{msg}");
                Ok(Value::Str("inner true".into()))
            }),
        );
        assert_eq!(i.eval("again").unwrap(), "inner true");
        // And it is callable again afterwards.
        assert_eq!(i.eval("again").unwrap(), "inner true");
    }

    #[test]
    fn nested_distinct_commands_restore_current_interp_and_reentrancy_fails_cleanly() {
        let i = Interp::new();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let calls_outer = Rc::clone(&calls);
        let calls_inner = Rc::clone(&calls);

        i.register(
            "outer",
            Box::new(move |_| {
                calls_outer.borrow_mut().push("outer-start");
                let res = ffi_safe::eval_in_current("inner").expect("active interp");
                assert_eq!(res.unwrap(), "inner-ok");
                // After inner returns, CURRENT must still point to this interpreter
                // and re-entering outer must still be rejected cleanly.
                let reenter = ffi_safe::eval_in_current("outer").expect("active interp");
                assert!(reenter
                    .unwrap_err()
                    .contains("outer: called from inside itself"));
                calls_outer.borrow_mut().push("outer-end");
                Ok(Value::Str("outer-ok".into()))
            }),
        );
        i.register(
            "inner",
            Box::new(move |_| {
                calls_inner.borrow_mut().push("inner");
                assert!(ffi_safe::has_current_interp());
                Ok(Value::Str("inner-ok".into()))
            }),
        );

        assert_eq!(i.eval("outer").unwrap(), "outer-ok");
        assert!(!ffi_safe::has_current_interp());
        assert_eq!(*calls.borrow(), ["outer-start", "inner", "outer-end"]);
        // Subsequent invocations succeed with clean state.
        assert_eq!(i.eval("outer").unwrap(), "outer-ok");
    }

    #[test]
    fn panicking_command_restores_busy_and_current_guards() {
        let i = Interp::new();
        let attempt = Rc::new(RefCell::new(0_u32));
        let attempt_cb = Rc::clone(&attempt);

        i.register(
            "flaky",
            Box::new(move |_| {
                let mut n = attempt_cb.borrow_mut();
                *n += 1;
                if *n == 1 {
                    panic!("boom inside callback");
                }
                Ok(Value::Str(format!("recovered-{}", *n)))
            }),
        );

        let err = i.eval("flaky").unwrap_err();
        assert_eq!(err.message, "internal error in command flaky");
        assert!(
            !ffi_safe::has_current_interp(),
            "CURRENT must be restored after caught panic"
        );
        // Subsequent call must succeed, proving `Slot::busy` was cleared on unwind.
        assert_eq!(i.eval("flaky").unwrap(), "recovered-2");
        assert!(!ffi_safe::has_current_interp());
    }

    #[test]
    fn caller_location_and_current_script_preserve_interp_result() {
        let i = Interp::new();
        i.register(
            "probe",
            Box::new(|_| {
                assert!(ffi_safe::set_current_result_for_test("preexisting-result"));
                let _ = caller_location();
                assert_eq!(
                    ffi_safe::get_current_result_for_test().as_deref(),
                    Some("preexisting-result")
                );
                let _ = current_script();
                assert_eq!(
                    ffi_safe::get_current_result_for_test().as_deref(),
                    Some("preexisting-result")
                );
                Ok(Value::Str("preserved".into()))
            }),
        );
        assert_eq!(i.eval("probe").unwrap(), "preserved");
    }

    #[test]
    fn errors_carry_the_message_and_stack() {
        let i = Interp::new();
        i.register("boom", Box::new(|_| Err("bad option".into())));
        let e = i.eval("proc f {} {boom}; f").unwrap_err();
        assert_eq!(e.message, "bad option");
        assert!(e.info.contains("\"f\""), "{}", e.info);
        // The interpreter is still usable after an error.
        assert_eq!(i.eval("set x 1").unwrap(), "1");
    }

    #[test]
    fn caller_location_from_sourced_files() {
        let dir = std::env::temp_dir().join(format!("informal-tcl-loc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Tcl reports the resolved path: on macOS the temp dir under /var is
        // a link to /private/var.
        let dir = dir.canonicalize().unwrap();
        let f = dir.join("s.tcl");
        std::fs::write(
            &f,
            "# header\nhere a\n\nforeach x {1 2} {\n    here b$x\n}\nproc p {} {\n  here c\n}\np\n",
        )
        .unwrap();
        let i = Interp::new();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let s = seen.clone();
        i.register(
            "here",
            Box::new(move |a| {
                s.borrow_mut().push((a[1].clone(), caller_location()));
                Ok(().into())
            }),
        );
        i.eval_file(&f).unwrap();
        i.eval("here d").unwrap();
        let file = f.to_string_lossy().into_owned();
        let at = |n| Some((file.clone(), n));
        assert_eq!(
            *seen.borrow(),
            [
                ("a".to_string(), at(2)),
                ("b1".to_string(), at(5)),
                ("b2".to_string(), at(5)),
                ("c".to_string(), at(8)),
                ("d".to_string(), None),
            ]
        );
        assert_eq!(caller_location(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn completeness() {
        assert!(Interp::is_complete("set a {b c}"));
        assert!(!Interp::is_complete("proc f {} {"));
    }

    #[test]
    fn self_deleting_and_reregistering_command_is_safe() {
        // Self-deletion via `rename self_del {}` inside the running callback.
        let i = Interp::new();
        i.register(
            "self_del",
            Box::new(|_| {
                let res = ffi_safe::eval_in_current("rename self_del {}").expect("active interp");
                assert!(res.is_ok());
                Ok(Value::Str("deleted".into()))
            }),
        );
        assert_eq!(i.eval("self_del").unwrap(), "deleted");
        assert!(i.eval("self_del").is_err());

        // Self-replacement via re-registering the same command name mid-call.
        let i = Rc::new(Interp::new());
        let i_clone = Rc::clone(&i);
        i.register(
            "self_swap",
            Box::new(move |_| {
                i_clone.register("self_swap", Box::new(|_| Ok(Value::Str("v2".into()))));
                Ok(Value::Str("v1".into()))
            }),
        );
        assert_eq!(i.eval("self_swap").unwrap(), "v1");
        assert_eq!(i.eval("self_swap").unwrap(), "v2");
    }

    #[test]
    fn list_words_handles_escaped_braces_and_backslashes() {
        assert_eq!(list_words(r"{a \{ b} c"), vec![r"a \{ b", "c"]);
        assert_eq!(list_words(r"{a \} b} c"), vec![r"a \} b", "c"]);
        assert_eq!(list_words(r"{foo\\} bar"), vec![r"foo\\", "bar"]);
        assert_eq!(
            list_words(r"{outer {inner \} mid} end} tail"),
            vec![r"outer {inner \} mid} end", "tail"]
        );
        assert_eq!(
            list_words(r"file {/tmp/a\{b\}/s.tcl} line 42"),
            vec!["file", r"/tmp/a\{b\}/s.tcl", "line", "42"]
        );
    }

    #[test]
    fn empty_values_and_utf8_roundtrip_cleanly() {
        let i = Interp::new();
        assert_eq!(i.eval("").unwrap(), "");
        i.register("empty_str", Box::new(|_| Ok(Value::Str(String::new()))));
        i.register("empty_list", Box::new(|_| Ok(Value::List(Vec::new()))));
        i.register(
            "echo_utf8",
            Box::new(|args| Ok(Value::Str(args[1..].join("|")))),
        );
        assert_eq!(i.eval("empty_str").unwrap(), "");
        assert_eq!(i.eval("llength [empty_list]").unwrap(), "0");
        assert_eq!(i.eval("echo_utf8 αβγ 日本語").unwrap(), "αβγ|日本語");
        i.set_var("utf8_var", "λ-calc");
        assert_eq!(i.get_var("utf8_var").as_deref(), Some("λ-calc"));
        assert_eq!(i.get_var("definitely_unset_var"), None);
    }
}
