//! Audited, narrow FFI boundary around the embedded Tcl 8.6 C API.
//!
//! All `unsafe` operations in `informal-tcl` live in this module. Every raw C
//! call is wrapped with checked length conversions, null-pointer checks,
//! panic-safe `extern "C"` boundaries, and RAII `Drop` guards for thread-local
//! interpreter state, command reentrancy flags, and saved interpreter results.

#![warn(unsafe_op_in_unsafe_fn)]

use std::cell::{Cell, UnsafeCell};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::ptr;
use std::rc::Rc;
use std::sync::Once;

use crate::{Command, TclError, Value};

#[allow(non_camel_case_types)]
mod ffi {
    use super::*;

    #[repr(C)]
    pub struct Tcl_Interp {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct Tcl_Obj {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct Tcl_InterpState_ {
        _private: [u8; 0],
    }

    pub type Tcl_InterpState = *mut Tcl_InterpState_;

    pub type ObjCmdProc = unsafe extern "C" fn(
        data: *mut c_void,
        interp: *mut Tcl_Interp,
        objc: c_int,
        objv: *const *mut Tcl_Obj,
    ) -> c_int;

    pub type CmdDeleteProc = unsafe extern "C" fn(data: *mut c_void);

    pub const TCL_OK: c_int = 0;
    pub const TCL_ERROR: c_int = 1;
    pub const TCL_GLOBAL_ONLY: c_int = 1;
    pub const TCL_EVAL_GLOBAL: c_int = 0x020000;

    extern "C" {
        pub fn Tcl_FindExecutable(argv0: *const c_char);
        pub fn Tcl_CreateInterp() -> *mut Tcl_Interp;
        pub fn Tcl_DeleteInterp(interp: *mut Tcl_Interp);
        pub fn Tcl_Init(interp: *mut Tcl_Interp) -> c_int;
        pub fn Tcl_EvalEx(
            interp: *mut Tcl_Interp,
            script: *const c_char,
            len: c_int,
            flags: c_int,
        ) -> c_int;
        pub fn Tcl_EvalFile(interp: *mut Tcl_Interp, path: *const c_char) -> c_int;
        pub fn Tcl_GetStringResult(interp: *mut Tcl_Interp) -> *const c_char;
        pub fn Tcl_ResetResult(interp: *mut Tcl_Interp);
        pub fn Tcl_SaveInterpState(interp: *mut Tcl_Interp, status: c_int) -> Tcl_InterpState;
        pub fn Tcl_RestoreInterpState(interp: *mut Tcl_Interp, state: Tcl_InterpState) -> c_int;
        pub fn Tcl_SetObjResult(interp: *mut Tcl_Interp, obj: *mut Tcl_Obj);
        pub fn Tcl_NewStringObj(bytes: *const c_char, len: c_int) -> *mut Tcl_Obj;
        pub fn Tcl_NewListObj(objc: c_int, objv: *const *mut Tcl_Obj) -> *mut Tcl_Obj;
        pub fn Tcl_GetStringFromObj(obj: *mut Tcl_Obj, len: *mut c_int) -> *const c_char;
        pub fn Tcl_GetVar2(
            interp: *mut Tcl_Interp,
            name: *const c_char,
            index: *const c_char,
            flags: c_int,
        ) -> *const c_char;
        pub fn Tcl_SetVar2(
            interp: *mut Tcl_Interp,
            name: *const c_char,
            index: *const c_char,
            value: *const c_char,
            flags: c_int,
        ) -> *const c_char;
        pub fn Tcl_CreateObjCommand(
            interp: *mut Tcl_Interp,
            name: *const c_char,
            proc_: ObjCmdProc,
            data: *mut c_void,
            delete: Option<CmdDeleteProc>,
        ) -> *mut c_void;
        pub fn Tcl_CommandComplete(cmd: *const c_char) -> c_int;
    }
}

thread_local! {
    /// The interpreter running the innermost Rust command, for
    /// [`crate::caller_location`] and [`crate::current_script`]. Commands can
    /// nest (a command that evaluates Tcl which calls another), so
    /// [`CurrentInterpGuard`] always restores the previous value on drop.
    static CURRENT: Cell<*mut ffi::Tcl_Interp> = const { Cell::new(ptr::null_mut()) };
}

/// RAII guard that sets the thread-local active interpreter pointer and
/// unconditionally restores the previous value on drop (including early
/// returns and caught panics).
struct CurrentInterpGuard {
    prev: *mut ffi::Tcl_Interp,
}

impl CurrentInterpGuard {
    fn enter(interp: *mut ffi::Tcl_Interp) -> Self {
        let prev = CURRENT.with(|c| c.replace(interp));
        Self { prev }
    }
}

impl Drop for CurrentInterpGuard {
    fn drop(&mut self) {
        CURRENT.with(|c| c.set(self.prev));
    }
}

/// RAII guard that marks a registered command slot as executing and
/// unconditionally clears the flag on drop (including early returns and caught
/// panics), preventing aliased `&mut` access on reentrant calls.
struct BusyGuard<'a> {
    flag: &'a Cell<bool>,
}

impl<'a> BusyGuard<'a> {
    fn try_acquire(flag: &'a Cell<bool>) -> Option<Self> {
        if flag.replace(true) {
            None
        } else {
            Some(Self { flag })
        }
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

/// RAII guard that saves a Tcl interpreter's result and return options via
/// `Tcl_SaveInterpState` and restores them on drop.
struct SavedInterpStateGuard {
    interp: *mut ffi::Tcl_Interp,
    state: ffi::Tcl_InterpState,
}

impl SavedInterpStateGuard {
    /// Save the interpreter's current result and return options.
    ///
    /// # Safety
    /// `interp` must be a valid, non-null `Tcl_Interp` pointer on the owning
    /// thread that remains alive for the lifetime of the returned guard.
    unsafe fn save(interp: *mut ffi::Tcl_Interp) -> Self {
        // SAFETY: caller guarantees `interp` is a live interpreter on this thread.
        let state = unsafe { ffi::Tcl_SaveInterpState(interp, ffi::TCL_OK) };
        Self { interp, state }
    }
}

impl Drop for SavedInterpStateGuard {
    fn drop(&mut self) {
        if !self.state.is_null() {
            // SAFETY: `self.interp` outlives this guard and `self.state` was
            // produced by `Tcl_SaveInterpState` for this interpreter.
            unsafe {
                let _ = ffi::Tcl_RestoreInterpState(self.interp, self.state);
            }
        } else {
            // SAFETY: fallback if Tcl could not allocate a saved state; `self.interp`
            // is live on this thread.
            unsafe {
                ffi::Tcl_ResetResult(self.interp);
            }
        }
    }
}

/// Convert a Rust `usize` length or count into Tcl's signed `c_int`, failing
/// cleanly instead of wrapping negative (which causes Tcl C APIs to scan for a
/// NUL terminator past non-NUL-terminated Rust buffers).
pub(crate) fn checked_c_int(len: usize, what: &str) -> Result<c_int, String> {
    c_int::try_from(len)
        .map_err(|_| format!("{what} ({len}) exceeds Tcl C API limit ({})", c_int::MAX))
}

fn cstr(s: &str) -> CString {
    // Tcl C API parameters taking NUL-terminated `const char *` cannot hold NUL;
    // replace rather than panic.
    CString::new(s.replace('\0', "\\0")).expect("NUL removed")
}

/// Return a valid non-null C byte pointer for a Rust `&str`. For empty strings
/// this points to a static NUL byte rather than a dangling slice pointer.
fn str_c_ptr(s: &str) -> *const c_char {
    if s.is_empty() {
        c"".as_ptr()
    } else {
        s.as_ptr().cast::<c_char>()
    }
}

/// Convert a raw `(ptr, len)` pair returned by Tcl into an owned UTF-8 `String`,
/// safely returning an empty string if `ptr` is null or `len` is non-positive.
///
/// # Safety
/// If `ptr` is non-null and `len > 0`, `ptr` must point to at least `len`
/// readable bytes that remain valid for the duration of this call.
unsafe fn raw_bytes_to_string(ptr: *const c_char, len: c_int) -> String {
    if ptr.is_null() || len <= 0 {
        return String::new();
    }
    let len_usize = usize::try_from(len).unwrap_or(0);
    // SAFETY: `ptr` is non-null, `len > 0`, and caller guarantees `len_usize`
    // readable bytes at `ptr`.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len_usize) };
    String::from_utf8_lossy(bytes).into_owned()
}

/// Convert a nullable NUL-terminated C string pointer into an owned `String`.
///
/// # Safety
/// If `ptr` is non-null, it must point to a valid NUL-terminated C string that
/// remains immutable for the duration of this call.
unsafe fn c_str_ptr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: `ptr` is non-null and caller guarantees valid NUL termination.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

/// Read the interpreter's current string result safely, handling null pointers.
///
/// # Safety
/// `interp` must be a valid, non-null `Tcl_Interp` pointer on the owning thread.
unsafe fn interp_string_result(interp: *mut ffi::Tcl_Interp) -> String {
    // SAFETY: caller guarantees `interp` is live on this thread.
    let ptr = unsafe { ffi::Tcl_GetStringResult(interp) };
    // SAFETY: Tcl returns either null or a valid NUL-terminated string owned by
    // `interp`, valid until the next interpreter call.
    unsafe { c_str_ptr_to_string(ptr) }
}

/// Read a `Tcl_Obj`'s string representation safely.
///
/// # Safety
/// If `obj` is non-null, it must be a valid `Tcl_Obj` pointer on the owning thread.
unsafe fn obj_string(obj: *mut ffi::Tcl_Obj) -> String {
    if obj.is_null() {
        return String::new();
    }
    let mut len: c_int = 0;
    // SAFETY: `obj` is non-null and valid; `len` is a valid out-pointer.
    let p = unsafe { ffi::Tcl_GetStringFromObj(obj, &mut len) };
    // SAFETY: Tcl returns either null or a pointer to `len` valid bytes owned
    // by `obj`.
    unsafe { raw_bytes_to_string(p, len) }
}

/// Allocate a new `Tcl_Obj` holding `s`, rejecting strings whose byte length
/// exceeds `c_int::MAX`.
fn new_string_obj(s: &str) -> Result<*mut ffi::Tcl_Obj, String> {
    let len = checked_c_int(s.len(), "string length")?;
    let ptr = str_c_ptr(s);
    // SAFETY: `ptr` is valid for `len` bytes (`len >= 0`), and Tcl copies the
    // bytes into a newly allocated `Tcl_Obj`.
    let obj = unsafe { ffi::Tcl_NewStringObj(ptr, len) };
    if obj.is_null() {
        return Err("Tcl_NewStringObj returned null".into());
    }
    Ok(obj)
}

/// Allocate a new Tcl list object from `items`, validating all counts and
/// element byte lengths up front so no intermediate `Tcl_Obj` leaks on error.
fn new_list_obj(items: &[String]) -> Result<*mut ffi::Tcl_Obj, String> {
    let objc = checked_c_int(items.len(), "list length")?;
    for item in items {
        checked_c_int(item.len(), "list element length")?;
    }
    let mut objs = Vec::with_capacity(items.len());
    for item in items {
        objs.push(new_string_obj(item)?);
    }
    let objv = if objs.is_empty() {
        ptr::null()
    } else {
        objs.as_ptr()
    };
    // SAFETY: `objc` equals `objs.len()`, `objv` is null when `objc == 0` or
    // points to `objc` valid newly-created `Tcl_Obj` pointers whose ownership
    // transfers into the returned list object.
    let list = unsafe { ffi::Tcl_NewListObj(objc, objv) };
    if list.is_null() {
        return Err("Tcl_NewListObj returned null".into());
    }
    Ok(list)
}

/// Set `interp`'s result to an error message and return `TCL_ERROR`.
///
/// # Safety
/// `interp` must be a valid, non-null `Tcl_Interp` pointer on the owning thread.
unsafe fn set_error_result(interp: *mut ffi::Tcl_Interp, msg: &str) -> c_int {
    let obj = new_string_obj(msg)
        .or_else(|_| new_string_obj("error message exceeds Tcl C API length limit"));
    if let Ok(obj) = obj {
        // SAFETY: `interp` is live and `obj` is a valid `Tcl_Obj` whose
        // ownership transfers to `interp`.
        unsafe {
            ffi::Tcl_SetObjResult(interp, obj);
        }
    }
    ffi::TCL_ERROR
}

/// Evaluate `script` in `interp` with the given Tcl flags, rejecting scripts
/// whose byte length exceeds `c_int::MAX`.
///
/// # Safety
/// `interp` must be a valid, non-null `Tcl_Interp` pointer on the owning thread.
unsafe fn eval_ex(
    interp: *mut ffi::Tcl_Interp,
    script: &str,
    flags: c_int,
) -> Result<c_int, String> {
    let len = checked_c_int(script.len(), "script length")?;
    let ptr = str_c_ptr(script);
    // SAFETY: `interp` is valid on this thread and `ptr` is readable for `len`
    // bytes (`len >= 0`).
    Ok(unsafe { ffi::Tcl_EvalEx(interp, ptr, len, flags) })
}

/// A registered command, with a busy flag that is held via [`BusyGuard`] while
/// it executes so reentrant calls cannot create a second `&mut` to the closure.
struct Slot {
    busy: Cell<bool>,
    cmd: UnsafeCell<Command>,
}

/// Inner Rust implementation of [`trampoline`], executed inside `catch_unwind`
/// so panics can never unwind across the `extern "C"` boundary.
///
/// # Safety
/// `data` must be a valid pointer obtained from `Rc::into_raw` for a live
/// `Slot`; `interp` must be a valid `Tcl_Interp`; if `objc > 0`, `objv` must
/// point to `objc` valid `Tcl_Obj` pointers.
unsafe fn trampoline_inner(
    data: *mut c_void,
    interp: *mut ffi::Tcl_Interp,
    objc: c_int,
    objv: *const *mut ffi::Tcl_Obj,
) -> c_int {
    if interp.is_null() {
        return ffi::TCL_ERROR;
    }
    if data.is_null() {
        // SAFETY: `interp` was verified non-null above.
        return unsafe { set_error_result(interp, "internal error: null command data") };
    }
    if objc <= 0 || objv.is_null() {
        // SAFETY: `interp` was verified non-null above.
        return unsafe { set_error_result(interp, "internal error: missing command name") };
    }

    let raw = data as *const Slot;
    // Hold our own strong reference for the duration of the call so that a
    // command deleting or re-registering itself (which invokes `drop_command`
    // synchronously) cannot free `Slot` while `cmd(&args)` or `slot.busy` is
    // still in use.
    // SAFETY: `raw` points to a live `Rc<Slot>` owned by Tcl until `drop_command`
    // runs; incrementing the strong count before constructing `Rc::from_raw`
    // keeps Tcl's reference balanced with our temporary guard `Rc`.
    let slot = unsafe {
        Rc::increment_strong_count(raw);
        Rc::from_raw(raw)
    };

    let arg_count = usize::try_from(objc).unwrap_or(0);
    let mut args = Vec::with_capacity(arg_count);
    for i in 0..arg_count {
        // SAFETY: `objc > 0` and `objv` is non-null with `arg_count` valid
        // entries guaranteed by Tcl.
        let obj = unsafe { *objv.add(i) };
        // SAFETY: each element in `objv[0..objc]` is a valid `Tcl_Obj` pointer.
        args.push(unsafe { obj_string(obj) });
    }
    let cmd_name = args.first().map(String::as_str).unwrap_or("<unknown>");

    let out = {
        let _busy = match BusyGuard::try_acquire(&slot.busy) {
            Some(guard) => guard,
            None => {
                let msg = format!("{cmd_name}: called from inside itself");
                // SAFETY: `interp` is live on this thread.
                return unsafe { set_error_result(interp, &msg) };
            }
        };
        let _current = CurrentInterpGuard::enter(interp);
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: `_busy` exclusively owns the busy flag for `slot`, so no
            // other reference to `slot.cmd` exists for this duration.
            let cmd = unsafe { &mut *slot.cmd.get() };
            cmd(&args)
        }))
        .unwrap_or_else(|_| Err(format!("internal error in command {cmd_name}")))
    };

    drop(slot);

    match out {
        Ok(Value::Str(s)) => match new_string_obj(&s) {
            Ok(obj) => {
                // SAFETY: `interp` is live and `obj` transfers to `interp`.
                unsafe {
                    ffi::Tcl_SetObjResult(interp, obj);
                }
                ffi::TCL_OK
            }
            Err(e) => {
                // SAFETY: `interp` is live on this thread.
                unsafe { set_error_result(interp, &e) }
            }
        },
        Ok(Value::List(items)) => match new_list_obj(&items) {
            Ok(obj) => {
                // SAFETY: `interp` is live and `obj` transfers to `interp`.
                unsafe {
                    ffi::Tcl_SetObjResult(interp, obj);
                }
                ffi::TCL_OK
            }
            Err(e) => {
                // SAFETY: `interp` is live on this thread.
                unsafe { set_error_result(interp, &e) }
            }
        },
        Err(e) => {
            // SAFETY: `interp` is live on this thread.
            unsafe { set_error_result(interp, &e) }
        }
    }
}

unsafe extern "C" fn trampoline(
    data: *mut c_void,
    interp: *mut ffi::Tcl_Interp,
    objc: c_int,
    objv: *const *mut ffi::Tcl_Obj,
) -> c_int {
    // Wrap the entire FFI entrypoint in `catch_unwind` so no Rust panic can
    // ever unwind into Tcl's C stack.
    match catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Tcl invokes `trampoline` with valid `data`, `interp`, `objc`,
        // and `objv`; null/bounds checks happen inside `trampoline_inner`.
        unsafe { trampoline_inner(data, interp, objc, objv) }
    })) {
        Ok(code) => code,
        Err(_) => {
            if !interp.is_null() {
                // SAFETY: `interp` is non-null and live on this thread.
                let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
                    set_error_result(interp, "internal panic in command trampoline")
                }));
            }
            ffi::TCL_ERROR
        }
    }
}

unsafe extern "C" fn drop_command(data: *mut c_void) {
    if data.is_null() {
        return;
    }
    // Prevent a panicking `Drop` impl inside a user command closure from
    // unwinding into Tcl's C teardown path.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `data` was created by `Rc::into_raw` in `RawInterp::register`
        // and Tcl invokes `drop_command` exactly once when the command is deleted.
        unsafe {
            drop(Rc::from_raw(data as *const Slot));
        }
    }));
}

/// Owned wrapper around a raw `Tcl_Interp` pointer.
///
/// Not `Send` or `Sync`: Tcl interpreters belong to the thread that created them.
pub(crate) struct RawInterp {
    raw: *mut ffi::Tcl_Interp,
}

impl RawInterp {
    /// Create and initialize a new Tcl 8.6 interpreter.
    pub(crate) fn new() -> Self {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let exe = std::env::current_exe()
                .ok()
                .and_then(|p| p.to_str().map(cstr))
                .unwrap_or_else(|| cstr("informal"));
            // SAFETY: `exe` is a valid NUL-terminated `CString`; `Once` ensures
            // process-wide single initialization.
            unsafe {
                ffi::Tcl_FindExecutable(exe.as_ptr());
            }
        });
        // SAFETY: `Tcl_CreateInterp` takes no arguments and returns either a new
        // interpreter owned by this thread or null on allocation failure.
        let raw = unsafe { ffi::Tcl_CreateInterp() };
        assert!(!raw.is_null(), "Tcl_CreateInterp failed");
        // A missing init.tcl only loses library procs, not the core language.
        // SAFETY: `raw` was verified non-null above.
        if unsafe { ffi::Tcl_Init(raw) } != ffi::TCL_OK {
            // SAFETY: `raw` is live on this thread.
            unsafe {
                ffi::Tcl_ResetResult(raw);
            }
        }
        Self { raw }
    }

    /// Define (or replace) a Rust command on this interpreter.
    pub(crate) fn register(&self, name: &str, cmd: Command) {
        let data = Rc::into_raw(Rc::new(Slot {
            busy: Cell::new(false),
            cmd: UnsafeCell::new(cmd),
        })) as *mut c_void;
        let name = cstr(name);
        // SAFETY: `self.raw` is live, `name` is NUL-terminated, and ownership of
        // `data` transfers to Tcl (released by `drop_command`) when the returned
        // command token is non-null.
        let token = unsafe {
            ffi::Tcl_CreateObjCommand(
                self.raw,
                name.as_ptr(),
                trampoline,
                data,
                Some(drop_command),
            )
        };
        if token.is_null() {
            // Tcl did not register the command or take ownership of `data`, so
            // reclaim the `Rc<Slot>` to avoid leaking it.
            // SAFETY: `data` was just produced by `Rc::into_raw` and Tcl did not
            // store it or call `drop_command`.
            unsafe {
                drop(Rc::from_raw(data as *const Slot));
            }
        }
    }

    fn finish(&self, code: c_int) -> Result<String, TclError> {
        // SAFETY: `self.raw` is live on this thread.
        let result = unsafe { interp_string_result(self.raw) };
        if code == ffi::TCL_ERROR {
            let info = self.get_var("errorInfo").unwrap_or_else(|| result.clone());
            // SAFETY: `self.raw` is live on this thread.
            unsafe {
                ffi::Tcl_ResetResult(self.raw);
            }
            return Err(TclError {
                message: result,
                info,
            });
        }
        Ok(result)
    }

    /// Evaluate a script at global level.
    pub(crate) fn eval_global(&self, script: &str) -> Result<String, TclError> {
        // SAFETY: `self.raw` is live on this thread.
        let code = match unsafe { eval_ex(self.raw, script, ffi::TCL_EVAL_GLOBAL) } {
            Ok(code) => code,
            Err(message) => {
                return Err(TclError {
                    info: message.clone(),
                    message,
                });
            }
        };
        self.finish(code)
    }

    /// Evaluate a Tcl script file via `Tcl_EvalFile`.
    pub(crate) fn eval_file(&self, path: &Path) -> Result<String, TclError> {
        let p = cstr(&path.to_string_lossy());
        // SAFETY: `self.raw` is live on this thread and `p` is NUL-terminated.
        let code = unsafe { ffi::Tcl_EvalFile(self.raw, p.as_ptr()) };
        self.finish(code)
    }

    /// Read a global Tcl variable, returning `None` if unset.
    pub(crate) fn get_var(&self, name: &str) -> Option<String> {
        let n = cstr(name);
        // SAFETY: `self.raw` is live on this thread and `n` is NUL-terminated.
        let p =
            unsafe { ffi::Tcl_GetVar2(self.raw, n.as_ptr(), ptr::null(), ffi::TCL_GLOBAL_ONLY) };
        // SAFETY: when non-null, Tcl returns a valid NUL-terminated string owned
        // by the variable table until the next interpreter mutation.
        (!p.is_null()).then(|| unsafe { c_str_ptr_to_string(p) })
    }

    /// Set a global Tcl variable to `value`.
    pub(crate) fn set_var(&self, name: &str, value: &str) {
        let (n, v) = (cstr(name), cstr(value));
        // SAFETY: `self.raw` is live on this thread and `n`, `v` are NUL-terminated.
        unsafe {
            ffi::Tcl_SetVar2(
                self.raw,
                n.as_ptr(),
                ptr::null(),
                v.as_ptr(),
                ffi::TCL_GLOBAL_ONLY,
            );
        }
    }

    /// Return true when `script` is syntactically complete.
    pub(crate) fn is_complete(script: &str) -> bool {
        let s = cstr(script);
        // SAFETY: `s` is a valid NUL-terminated C string.
        unsafe { ffi::Tcl_CommandComplete(s.as_ptr()) != 0 }
    }
}

impl Drop for RawInterp {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was created by `Tcl_CreateInterp` and is deleted
        // exactly once when `RawInterp` drops on its owning thread.
        unsafe {
            ffi::Tcl_DeleteInterp(self.raw);
        }
    }
}

/// Evaluate an internal query script (such as `info frame -1` or `info script`)
/// in the currently executing interpreter while preserving its prior result and
/// return options via `Tcl_SaveInterpState`/`Tcl_RestoreInterpState`.
pub(crate) fn eval_in_current_preserving_result(script: &str) -> Option<String> {
    let raw = CURRENT.with(Cell::get);
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` was set by `CurrentInterpGuard` for the live interpreter
    // currently executing a Rust command on this thread.
    let _saved = unsafe { SavedInterpStateGuard::save(raw) };
    // SAFETY: `raw` is live on this thread.
    let code = unsafe { eval_ex(raw, script, 0) }.ok()?;
    // SAFETY: `raw` is live on this thread.
    let text = unsafe { interp_string_result(raw) };
    (code == ffi::TCL_OK).then_some(text)
}

#[cfg(test)]
pub(crate) fn eval_in_current(script: &str) -> Option<Result<String, String>> {
    let raw = CURRENT.with(Cell::get);
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is the live interpreter running the active command callback.
    let code = match unsafe { eval_ex(raw, script, 0) } {
        Ok(code) => code,
        Err(e) => return Some(Err(e)),
    };
    // SAFETY: `raw` is live on this thread.
    let text = unsafe { interp_string_result(raw) };
    if code == ffi::TCL_OK {
        Some(Ok(text))
    } else {
        Some(Err(text))
    }
}

#[cfg(test)]
pub(crate) fn has_current_interp() -> bool {
    !CURRENT.with(Cell::get).is_null()
}

#[cfg(test)]
pub(crate) fn set_current_result_for_test(text: &str) -> bool {
    let raw = CURRENT.with(Cell::get);
    if raw.is_null() {
        return false;
    }
    match new_string_obj(text) {
        Ok(obj) => {
            // SAFETY: `raw` is live and `obj` transfers to `raw`.
            unsafe {
                ffi::Tcl_SetObjResult(raw, obj);
            }
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
pub(crate) fn get_current_result_for_test() -> Option<String> {
    let raw = CURRENT.with(Cell::get);
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is live on this thread.
    Some(unsafe { interp_string_result(raw) })
}

#[cfg(test)]
#[path = "ffi_safe_tests.rs"]
mod tests;
