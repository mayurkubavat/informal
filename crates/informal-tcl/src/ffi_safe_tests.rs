use super::*;

#[test]
fn checked_c_int_accepts_bounds_and_rejects_overflow() {
    assert_eq!(checked_c_int(0, "len"), Ok(0));
    assert_eq!(checked_c_int(c_int::MAX as usize, "len"), Ok(c_int::MAX));
    let overflow = (c_int::MAX as usize) + 1;
    let err = checked_c_int(overflow, "script length").unwrap_err();
    assert!(err.contains("script length"), "{err}");
    assert!(err.contains("exceeds Tcl C API limit"), "{err}");
    assert!(checked_c_int(usize::MAX, "list length").is_err());
}

#[test]
fn raw_bytes_to_string_handles_null_negative_empty_utf8_and_nul() {
    // SAFETY: null pointer and negative/zero lengths are explicitly guarded
    // before dereferencing.
    unsafe {
        assert_eq!(raw_bytes_to_string(ptr::null(), 10), "");
        assert_eq!(raw_bytes_to_string(ptr::null(), 0), "");
        assert_eq!(raw_bytes_to_string(ptr::null(), -1), "");

        let utf8 = "héllo 🌍";
        assert_eq!(
            raw_bytes_to_string(utf8.as_ptr().cast::<c_char>(), utf8.len() as c_int),
            utf8
        );
        assert_eq!(raw_bytes_to_string(utf8.as_ptr().cast::<c_char>(), 0), "");
        assert_eq!(raw_bytes_to_string(utf8.as_ptr().cast::<c_char>(), -5), "");

        let with_nul = b"ab\0cd";
        assert_eq!(
            raw_bytes_to_string(with_nul.as_ptr().cast::<c_char>(), with_nul.len() as c_int),
            "ab\0cd"
        );

        let invalid = [0xff_u8, b'x'];
        assert_eq!(
            raw_bytes_to_string(invalid.as_ptr().cast::<c_char>(), invalid.len() as c_int),
            "\u{FFFD}x"
        );
    }
}

#[test]
fn c_str_ptr_to_string_handles_null_and_valid() {
    // SAFETY: null pointer is explicitly handled; `s` is NUL-terminated.
    unsafe {
        assert_eq!(c_str_ptr_to_string(ptr::null()), "");
        let s = CString::new("tcl result").unwrap();
        assert_eq!(c_str_ptr_to_string(s.as_ptr()), "tcl result");
    }
}

#[test]
fn obj_string_handles_null_empty_utf8_and_embedded_nul() {
    let _interp = RawInterp::new();
    // SAFETY: null is safely handled; created objects are read via
    // `Tcl_GetStringFromObj` and handed to `Tcl_SetObjResult` for cleanup.
    unsafe {
        assert_eq!(obj_string(ptr::null_mut()), "");

        let empty = new_string_obj("").unwrap();
        assert_eq!(obj_string(empty), "");
        ffi::Tcl_SetObjResult(_interp.raw, empty);

        let utf8 = "λ → ∀x";
        let utf8_obj = new_string_obj(utf8).unwrap();
        assert_eq!(obj_string(utf8_obj), utf8);
        ffi::Tcl_SetObjResult(_interp.raw, utf8_obj);

        // Tcl 8.6 encodes embedded NUL in Modified UTF-8 (0xC0 0x80) inside
        // string objects; ensure `obj_string` stays safe and does not truncate
        // or cause UB.
        let nul_obj = new_string_obj("a\0b").unwrap();
        let decoded = obj_string(nul_obj);
        assert!(
            decoded.starts_with('a') && decoded.ends_with('b'),
            "{decoded:?}"
        );
        ffi::Tcl_SetObjResult(_interp.raw, nul_obj);
    }
}

#[test]
fn trampoline_rejects_null_and_non_positive_objc_safely() {
    let interp = RawInterp::new();
    let slot = Rc::into_raw(Rc::new(Slot {
        busy: Cell::new(false),
        cmd: UnsafeCell::new(Box::new(|_| Ok(Value::Str("ok".into())))),
    })) as *mut c_void;

    // SAFETY: directly exercising `trampoline` defensive boundary checks
    // with a live `interp` and live `slot`.
    unsafe {
        assert_eq!(
            trampoline(slot, ptr::null_mut(), 0, ptr::null()),
            ffi::TCL_ERROR
        );
        assert_eq!(
            trampoline(ptr::null_mut(), interp.raw, 1, ptr::null()),
            ffi::TCL_ERROR
        );
        assert_eq!(
            interp_string_result(interp.raw),
            "internal error: null command data"
        );

        assert_eq!(trampoline(slot, interp.raw, 0, ptr::null()), ffi::TCL_ERROR);
        assert_eq!(
            interp_string_result(interp.raw),
            "internal error: missing command name"
        );

        assert_eq!(
            trampoline(slot, interp.raw, -3, ptr::null()),
            ffi::TCL_ERROR
        );
        assert_eq!(
            interp_string_result(interp.raw),
            "internal error: missing command name"
        );

        // Release our test slot via `drop_command` (also verify null is safe).
        drop_command(ptr::null_mut());
        drop_command(slot);
    }
}

#[test]
fn busy_and_current_guards_restore_state_on_panic() {
    let busy = Cell::new(false);
    assert!(!has_current_interp());

    let panicked = catch_unwind(AssertUnwindSafe(|| {
        let _busy = BusyGuard::try_acquire(&busy).expect("initial acquire succeeds");
        assert!(busy.get());
        assert!(BusyGuard::try_acquire(&busy).is_none());

        let interp = RawInterp::new();
        let _current = CurrentInterpGuard::enter(interp.raw);
        assert!(has_current_interp());
        panic!("simulated failure");
    }));

    assert!(panicked.is_err());
    assert!(!busy.get(), "BusyGuard must clear flag during unwind");
    assert!(
        !has_current_interp(),
        "CurrentInterpGuard must restore CURRENT during unwind"
    );
}

#[test]
fn drop_command_releases_closure_and_catches_panicking_drop() {
    let dropped = Rc::new(Cell::new(false));
    struct DropFlag(Rc<Cell<bool>>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    {
        let interp = RawInterp::new();
        let flag = DropFlag(Rc::clone(&dropped));
        interp.register(
            "tracked_cmd",
            Box::new(move |_| {
                let _keep = &flag;
                Ok(Value::Str("ok".into()))
            }),
        );
        assert!(!dropped.get());
    }
    assert!(
        dropped.get(),
        "command closure must be dropped when interpreter drops"
    );

    struct PanicOnDrop;
    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("simulated panic during command drop");
        }
    }
    let interp = RawInterp::new();
    let guard = PanicOnDrop;
    interp.register(
        "panic_drop_cmd",
        Box::new(move |_| {
            let _keep = &guard;
            Ok(Value::Str("ok".into()))
        }),
    );
    // Deleting the command via Tcl must not unwind across `extern "C"`.
    assert!(interp.eval_global("rename panic_drop_cmd {}").is_ok());
}
