//! Safe Rust wrapper around Bitwuzla's C++ shim and shared Btor2 helpers.
//!
//! # FFI Safety & Lifetime Invariants
//! - Every `extern "C"` entry point in `cpp/shim.cpp` catches all C++ exceptions
//!   and returns `-1` / `nullptr`, recording the diagnostic in `Ctx::error`.
//! - `Bz` owns the heap-allocated C++ `Ctx` pointer and destroys it in `Drop`.
//!   The `cancel: &AtomicBool` pointer registered inside `Stop` MUST outlive `Bz`
//!   (enforced by keeping `Bz` scoped inside `with_cancel` or carrying `'a`).
//! - `informal_bw_get_value_bits` returns a pointer into `Ctx::last_value` that is
//!   copied immediately into an owned Rust `String` before any subsequent call.

#[cfg(informal_bitwuzla)]
use anyhow::{anyhow, bail};
#[cfg(informal_bitwuzla)]
use informal_engine::RunContext;
#[cfg(informal_bitwuzla)]
use informal_ir::{Line, Model, Op, Sort};
#[cfg(informal_bitwuzla)]
use std::collections::HashMap;
#[cfg(informal_bitwuzla)]
use std::ffi::{c_char, CStr, CString};
#[cfg(informal_bitwuzla)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(informal_bitwuzla)]
use std::sync::Arc;
#[cfg(informal_bitwuzla)]
use std::time::{Duration, Instant};

#[cfg(informal_bitwuzla)]
mod raw {
    use std::ffi::{c_char, c_int, c_void};
    use std::sync::atomic::AtomicBool;
    extern "C" {
        pub fn informal_bw_new(timeout_ms: i64, cancel: *const AtomicBool) -> *mut c_void;
        pub fn informal_bw_new_opts(
            timeout_ms: i64,
            cancel: *const AtomicBool,
            produce_models: c_int,
            produce_unsat_assumptions: c_int,
        ) -> *mut c_void;
        pub fn informal_bw_free(p: *mut c_void);
        pub fn informal_bw_error(p: *mut c_void) -> *const c_char;
        pub fn informal_bw_bv_sort(p: *mut c_void, w: u64) -> c_int;
        pub fn informal_bw_array_sort(p: *mut c_void, i: c_int, e: c_int) -> c_int;
        pub fn informal_bw_const(p: *mut c_void, sort: c_int, name: *const c_char) -> c_int;
        pub fn informal_bw_value(p: *mut c_void, sort: c_int, bits: *const c_char) -> c_int;
        pub fn informal_bw_const_array(p: *mut c_void, sort: c_int, value: c_int) -> c_int;
        pub fn informal_bw_op(
            p: *mut c_void,
            op: *const c_char,
            n: c_int,
            args: *const c_int,
            i0: u64,
            i1: u64,
        ) -> c_int;
        pub fn informal_bw_assert(p: *mut c_void, t: c_int) -> c_int;
        pub fn informal_bw_check(p: *mut c_void, n: c_int, assume: *const c_int) -> c_int;
        #[cfg(test)]
        pub fn informal_bw_push(p: *mut c_void, levels: u32) -> c_int;
        #[cfg(test)]
        pub fn informal_bw_pop(p: *mut c_void, levels: u32) -> c_int;
        pub fn informal_bw_is_unsat_assumption(p: *mut c_void, t: c_int) -> c_int;
        pub fn informal_bw_get_value_bits(p: *mut c_void, t: c_int) -> *const c_char;
    }
}

/// Opaque Bitwuzla term handle index owned by a [`Bz`] context.
#[cfg(informal_bitwuzla)]
pub(crate) type T = i32;

/// Owned Bitwuzla solver instance backed by `cpp/shim.cpp`.
#[cfg(informal_bitwuzla)]
pub(crate) struct Bz {
    p: *mut std::ffi::c_void,
}

#[cfg(informal_bitwuzla)]
impl Drop for Bz {
    fn drop(&mut self) {
        // SAFETY: `self.p` was allocated by `informal_bw_new*` and is non-null.
        unsafe { raw::informal_bw_free(self.p) }
    }
}

#[cfg(informal_bitwuzla)]
impl Bz {
    /// Allocate a Bitwuzla solver instance for BMC / k-induction.
    pub(crate) fn new(timeout_ms: i64, cancel: &AtomicBool) -> anyhow::Result<Self> {
        let p = unsafe { raw::informal_bw_new(timeout_ms, cancel) };
        if p.is_null() {
            bail!("bitwuzla: failed to initialize solver context");
        }
        Ok(Bz { p })
    }

    /// Allocate a Bitwuzla solver instance with model generation and UNSAT-assumption cores.
    pub(crate) fn new_ic3(timeout_ms: i64, cancel: &AtomicBool) -> anyhow::Result<Self> {
        let p = unsafe { raw::informal_bw_new_opts(timeout_ms, cancel, 1, 1) };
        if p.is_null() {
            bail!("bitwuzla: failed to initialize ic3 solver context");
        }
        Ok(Bz { p })
    }

    fn last_error(&self) -> String {
        unsafe { CStr::from_ptr(raw::informal_bw_error(self.p)) }
            .to_string_lossy()
            .into_owned()
    }

    fn check(&self, r: i32) -> anyhow::Result<i32> {
        if r < 0 {
            bail!("bitwuzla: {}", self.last_error());
        }
        Ok(r)
    }

    pub(crate) fn bv_sort(&self, w: u32) -> anyhow::Result<i32> {
        self.check(unsafe { raw::informal_bw_bv_sort(self.p, w as u64) })
    }

    pub(crate) fn array_sort(&self, i: i32, e: i32) -> anyhow::Result<i32> {
        self.check(unsafe { raw::informal_bw_array_sort(self.p, i, e) })
    }

    pub(crate) fn konst(&self, sort: i32, name: &str) -> anyhow::Result<T> {
        let n = CString::new(name.replace('\0', ""))
            .map_err(|e| anyhow!("invalid symbol name: {e}"))?;
        self.check(unsafe { raw::informal_bw_const(self.p, sort, n.as_ptr()) })
    }

    pub(crate) fn value(&self, sort: i32, bits: &str) -> anyhow::Result<T> {
        let b = CString::new(bits).map_err(|e| anyhow!("invalid bit string: {e}"))?;
        self.check(unsafe { raw::informal_bw_value(self.p, sort, b.as_ptr()) })
    }

    pub(crate) fn const_array(&self, sort: i32, v: T) -> anyhow::Result<T> {
        self.check(unsafe { raw::informal_bw_const_array(self.p, sort, v) })
    }

    pub(crate) fn op(&self, op: &str, args: &[T], i0: u64, i1: u64) -> anyhow::Result<T> {
        let o = CString::new(op).map_err(|e| anyhow!("invalid operator name: {e}"))?;
        let len = i32::try_from(args.len()).map_err(|_| anyhow!("too many operator args"))?;
        self.check(unsafe {
            raw::informal_bw_op(
                self.p,
                o.as_ptr() as *const c_char,
                len,
                args.as_ptr(),
                i0,
                i1,
            )
        })
    }

    pub(crate) fn assert(&self, t: T) -> anyhow::Result<()> {
        self.check(unsafe { raw::informal_bw_assert(self.p, t) })
            .map(|_| ())
    }

    pub(crate) fn solve(&self, assume: &[T]) -> anyhow::Result<i32> {
        let len = i32::try_from(assume.len()).map_err(|_| anyhow!("too many assumptions"))?;
        self.check(unsafe { raw::informal_bw_check(self.p, len, assume.as_ptr()) })
    }

    #[cfg(test)]
    pub(crate) fn push(&self, levels: u32) -> anyhow::Result<()> {
        self.check(unsafe { raw::informal_bw_push(self.p, levels) })
            .map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn pop(&self, levels: u32) -> anyhow::Result<()> {
        self.check(unsafe { raw::informal_bw_pop(self.p, levels) })
            .map(|_| ())
    }

    pub(crate) fn is_unsat_assumption(&self, t: T) -> anyhow::Result<bool> {
        Ok(self.check(unsafe { raw::informal_bw_is_unsat_assumption(self.p, t) })? != 0)
    }

    pub(crate) fn get_value_bits(&self, t: T) -> anyhow::Result<String> {
        let ptr = unsafe { raw::informal_bw_get_value_bits(self.p, t) };
        if ptr.is_null() {
            bail!("bitwuzla: {}", self.last_error());
        }
        Ok(unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned())
    }
}

/// Run `f(left_ms, &cancel_flag)` with a watcher thread forwarding `ctx.cancel`
/// and memory-budget shedding into `cancel_flag`.
#[cfg(informal_bitwuzla)]
pub(crate) fn with_cancel<R>(
    ctx: &RunContext,
    f: impl FnOnce(i64, &AtomicBool) -> anyhow::Result<R>,
) -> anyhow::Result<R> {
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (cancel, done, token) = (cancel.clone(), done.clone(), ctx.cancel.clone());
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if token.is_cancelled() || informal_engine::memory::exceeded() {
                    cancel.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    };
    let left = ctx
        .deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as i64;
    let res = f(left.max(1), &cancel);
    done.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    res
}

/// Bits (MSB first) of a Btor2 constant line; validates binary, hex, and decimal digits.
#[cfg(informal_bitwuzla)]
pub(crate) fn const_bits(l: &Line, w: u32) -> anyhow::Result<String> {
    if w == 0 {
        bail!("line {}: zero-width constant", l.id);
    }
    let w = w as usize;
    let lsb_first: Vec<bool> = match l.op {
        Op::Zero => vec![false; w],
        Op::One => (0..w).map(|i| i == 0).collect(),
        Op::Ones => vec![true; w],
        Op::Const => {
            let raw = l
                .nums
                .first()
                .ok_or_else(|| anyhow!("line {}: missing binary constant", l.id))?;
            if raw.is_empty() || !raw.bytes().all(|b| b == b'0' || b == b'1') {
                bail!("line {}: bad binary constant `{raw}`", l.id);
            }
            let s = raw.as_bytes();
            (0..w)
                .map(|i| s.len() > i && s[s.len() - 1 - i] == b'1')
                .collect()
        }
        Op::Consth => {
            let raw = l
                .nums
                .first()
                .ok_or_else(|| anyhow!("line {}: missing hex constant", l.id))?;
            if raw.is_empty() {
                bail!("line {}: empty hex constant", l.id);
            }
            let mut b = Vec::new();
            for ch in raw.chars().rev() {
                let d = ch
                    .to_digit(16)
                    .ok_or_else(|| anyhow!("line {}: bad hex constant `{raw}`", l.id))?;
                b.extend((0..4).map(|i| (d >> i) & 1 == 1));
            }
            b.resize(w, false);
            b
        }
        Op::Constd => {
            let raw = l
                .nums
                .first()
                .ok_or_else(|| anyhow!("line {}: missing decimal constant", l.id))?;
            let (neg, digits) = match raw.strip_prefix('-') {
                Some(d) => (true, d),
                None => (false, raw.as_str()),
            };
            if digits.is_empty() {
                bail!("line {}: bad decimal constant `{raw}`", l.id);
            }
            let mut m = vec![false; w];
            for ch in digits.chars() {
                let mut carry = ch
                    .to_digit(10)
                    .ok_or_else(|| anyhow!("line {}: bad decimal constant `{raw}`", l.id))?
                    as u64;
                for b in m.iter_mut() {
                    let v = *b as u64 * 10 + carry;
                    *b = v & 1 == 1;
                    carry = v >> 1;
                }
            }
            if neg {
                let mut carry = true;
                for b in m.iter_mut() {
                    let v = !*b;
                    *b = v ^ carry;
                    carry = v && carry;
                }
            }
            m
        }
        _ => bail!("line {}: not a constant op `{}`", l.id, l.op.name()),
    };
    Ok(lsb_first
        .iter()
        .rev()
        .map(|&b| if b { '1' } else { '0' })
        .collect())
}

/// Build Bitwuzla sort handles for every Btor2 `Sort` declared in `m`.
#[cfg(informal_bitwuzla)]
pub(crate) fn build_sorts(m: &Model, bz: &Bz) -> anyhow::Result<HashMap<u32, i32>> {
    let mut sorts: HashMap<u32, i32> = HashMap::new();
    for e in m.entries() {
        if let informal_ir::Entry::Sort { id, sort, .. } = e {
            let s = match *sort {
                Sort::BitVec(w) => bz.bv_sort(w)?,
                Sort::Array { index, element } => {
                    let idx_s = *sorts
                        .get(&index)
                        .ok_or_else(|| anyhow!("array sort {id}: unknown index sort {index}"))?;
                    let elem_s = *sorts.get(&element).ok_or_else(|| {
                        anyhow!("array sort {id}: unknown element sort {element}")
                    })?;
                    bz.array_sort(idx_s, elem_s)?
                }
            };
            sorts.insert(*id, s);
        }
    }
    Ok(sorts)
}

/// Collect validated `state_id -> rhs_arg` maps for `Op::Init` or `Op::Next`.
#[cfg(informal_bitwuzla)]
pub(crate) fn collect_state_map(m: &Model, op: Op) -> anyhow::Result<HashMap<u32, i64>> {
    let mut out = HashMap::new();
    for l in m.with_op(op) {
        if l.args.len() < 2 {
            bail!("line {}: {} requires 2 arguments", l.id, op.name());
        }
        let target = l.args[0];
        if target <= 0 {
            bail!(
                "line {}: {} target {target} must be a positive state id",
                l.id,
                op.name()
            );
        }
        out.insert(target as u32, l.args[1]);
    }
    Ok(out)
}

/// Parameters for [`unroll_step`], replacing a long positional argument list.
#[cfg(informal_bitwuzla)]
pub(crate) struct UnrollCtx<'a> {
    pub(crate) model: &'a Model,
    pub(crate) bz: &'a Bz,
    pub(crate) sorts: &'a HashMap<u32, i32>,
    pub(crate) init: &'a HashMap<u32, i64>,
    pub(crate) next: &'a HashMap<u32, i64>,
}

/// Encode frame `k` of `u.model` into `u.bz` using previous-frame terms `prev`.
/// Returns `(frame_node_map, combined_bad_term)`.
#[cfg(informal_bitwuzla)]
pub(crate) fn unroll_step(
    u: &UnrollCtx<'_>,
    prev: &HashMap<u32, T>,
    k: usize,
    assert_init: bool,
) -> anyhow::Result<(HashMap<u32, T>, T)> {
    let (m, bz, sorts) = (u.model, u.bz, u.sorts);
    let mut f: HashMap<u32, T> = HashMap::new();
    let get = |f: &HashMap<u32, T>, a: i64| -> anyhow::Result<T> {
        let t = *f
            .get(&(a.unsigned_abs() as u32))
            .ok_or_else(|| anyhow!("node {} used before definition", a.abs()))?;
        if a < 0 {
            bz.op("not", &[t], 0, 0)
        } else {
            Ok(t)
        }
    };
    let req_sort = |l: &Line| -> anyhow::Result<i32> {
        let sid = l
            .sort
            .ok_or_else(|| anyhow!("line {} ({}) missing sort", l.id, l.op.name()))?;
        sorts
            .get(&sid)
            .copied()
            .ok_or_else(|| anyhow!("line {}: unknown sort {sid}", l.id))
    };
    let req_arg = |l: &Line, idx: usize| -> anyhow::Result<i64> {
        l.args
            .get(idx)
            .copied()
            .ok_or_else(|| anyhow!("line {} ({}) missing arg {idx}", l.id, l.op.name()))
    };
    let req_num = |l: &Line, idx: usize| -> anyhow::Result<u64> {
        let s = l.nums.get(idx).ok_or_else(|| {
            anyhow!(
                "line {} ({}) missing numeric param {idx}",
                l.id,
                l.op.name()
            )
        })?;
        s.parse()
            .map_err(|e| anyhow!("line {}: bad numeric param `{s}`: {e}", l.id))
    };

    for l in m.lines() {
        let t = match l.op {
            Op::State => {
                if k == 0 {
                    bz.konst(req_sort(l)?, l.symbol.as_deref().unwrap_or(""))?
                } else {
                    match u.next.get(&l.id) {
                        Some(&n) => {
                            let nid = n.unsigned_abs() as u32;
                            let p = *prev.get(&nid).ok_or_else(|| {
                                anyhow!("next-state expression n{nid} for state {} missing", l.id)
                            })?;
                            if n < 0 {
                                bz.op("not", &[p], 0, 0)?
                            } else {
                                p
                            }
                        }
                        None => bz.konst(req_sort(l)?, "")?,
                    }
                }
            }
            Op::Input => bz.konst(req_sort(l)?, l.symbol.as_deref().unwrap_or(""))?,
            Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth => {
                let s = req_sort(l)?;
                let w = l
                    .sort
                    .and_then(|sid| m.width(sid))
                    .ok_or_else(|| anyhow!("line {}: constant must have bitvec sort", l.id))?;
                bz.value(s, &const_bits(l, w)?)?
            }
            Op::Sext | Op::Uext => {
                bz.op(l.op.name(), &[get(&f, req_arg(l, 0)?)?], req_num(l, 0)?, 0)?
            }
            Op::Slice => bz.op(
                "slice",
                &[get(&f, req_arg(l, 0)?)?],
                req_num(l, 0)?,
                req_num(l, 1)?,
            )?,
            Op::Init
            | Op::Next
            | Op::Bad
            | Op::Constraint
            | Op::Output
            | Op::Fair
            | Op::Justice => continue,
            op => {
                let args = l
                    .args
                    .iter()
                    .map(|&a| get(&f, a))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                bz.op(op.name(), &args, 0, 0)?
            }
        };
        f.insert(l.id, t);
    }
    if k == 0 && assert_init {
        for (&s, &v) in u.init {
            let st = *f
                .get(&s)
                .ok_or_else(|| anyhow!("init references undefined state n{s}"))?;
            let mut val = get(&f, v)?;
            let ss = m
                .line(s)
                .and_then(|l| l.sort)
                .ok_or_else(|| anyhow!("init state n{s} missing sort"))?;
            if matches!(m.sort(ss), Some(Sort::Array { .. }))
                && m.line(v.unsigned_abs() as u32)
                    .and_then(|l| l.sort)
                    .is_some_and(|vs| m.width(vs).is_some())
            {
                let arr_s = *sorts
                    .get(&ss)
                    .ok_or_else(|| anyhow!("init state n{s}: unknown sort {ss}"))?;
                val = bz.const_array(arr_s, val)?;
            }
            let eq = bz.op("eq", &[st, val], 0, 0)?;
            bz.assert(eq)?;
        }
    }
    for l in m.with_op(Op::Constraint) {
        bz.assert(get(&f, req_arg(l, 0)?)?)?;
    }
    let bads: Vec<T> = m
        .with_op(Op::Bad)
        .map(|l| get(&f, req_arg(l, 0)?))
        .collect::<anyhow::Result<_>>()?;
    let mut any = *bads
        .first()
        .ok_or_else(|| anyhow!("model has no bad-state property"))?;
    for &b in &bads[1..] {
        any = bz.op("or", &[any, b], 0, 0)?;
    }
    Ok((f, any))
}
