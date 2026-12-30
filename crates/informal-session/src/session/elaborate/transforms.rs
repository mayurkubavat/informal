//! Typed BTOR2/IR post-lowering and per-property model transforms for [`Session`].
//!
//! Uses [`informal_ir::parse`] / [`informal_ir::print`] as the primary path and
//! explicitly logs or fails closed when IR parsing is unavailable so node IDs
//! and references are never silently corrupted.

use super::super::target_name;
use super::super::types::*;
use informal_ir::{Entry, Op, Sort};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

/// Returns `(kind, target_symbol)` for a Btor2 `bad` or `justice` line.
pub(in super::super) fn target_of(line: &str) -> Option<(&str, &str)> {
    let w: Vec<&str> = line.split_whitespace().collect();
    match w.get(1).copied() {
        Some("bad") => Some(("bad", w.get(3).copied().unwrap_or(""))),
        Some("justice") => {
            let n: usize = w.get(2)?.parse().ok()?;
            Some((
                "justice",
                w.get(3usize.checked_add(n)?).copied().unwrap_or(""),
            ))
        }
        _ => None,
    }
}

/// True when `btor` contains a `bad` or `justice` target named `name`.
pub(in super::super) fn has_target(btor: &str, name: &str) -> bool {
    btor.lines()
        .any(|l| target_of(l).is_some_and(|(_, n)| n == name))
}

fn write_entry(out: &mut String, entry: &Entry) {
    match entry {
        Entry::Sort { id, sort, symbol } => {
            match sort {
                Sort::BitVec(w) => write!(out, "{id} sort bitvec {w}").unwrap(),
                Sort::Array { index, element } => {
                    write!(out, "{id} sort array {index} {element}").unwrap()
                }
            }
            if let Some(s) = symbol {
                write!(out, " {s}").unwrap();
            }
        }
        Entry::Line(l) => {
            write!(out, "{} {}", l.id, l.op.name()).unwrap();
            if let Some(s) = l.sort {
                write!(out, " {s}").unwrap();
            }
            if l.op == Op::Justice {
                write!(out, " {}", l.args.len()).unwrap();
            }
            for a in &l.args {
                write!(out, " {a}").unwrap();
            }
            for n in &l.nums {
                write!(out, " {n}").unwrap();
            }
            if let Some(s) = &l.symbol {
                write!(out, " {s}").unwrap();
            }
        }
    }
    out.push('\n');
}

fn append_trace_section(out: &mut String, trace_sec: &str) {
    if !trace_sec.is_empty() {
        out.push_str(trace_sec);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
}

fn drop_assumptions_text(btor: &str, drop_syms: &[String]) -> String {
    btor.lines()
        .filter(|l| {
            let mut w = l.split_whitespace();
            let (_id, op, _arg, sym) = (w.next(), w.next(), w.next(), w.next());
            !matches!(op, Some("constraint" | "fair"))
                || sym.is_none_or(|s| !drop_syms.iter().any(|d| d == s))
        })
        .flat_map(|l| [l, "\n"])
        .collect()
}

/// Drop named `constraint` and `fair` lines whose symbol is in `drop_syms`,
/// parsing the core model through [`informal_ir::parse`] first and preserving
/// any trailing trace-output section.
pub(crate) fn drop_assumptions(btor: &str, drop_syms: &[String]) -> String {
    drop_assumptions_logged(btor, drop_syms, None)
}

fn drop_assumptions_logged(btor: &str, drop_syms: &[String], log: Option<&dyn Fn(&str)>) -> String {
    if drop_syms.is_empty() {
        return btor.to_string();
    }
    let (core, trace_sec) = informal_svlang::split_trace(btor);
    match informal_ir::parse(core) {
        Ok(model) => {
            let mut out = String::with_capacity(btor.len());
            for entry in model.entries() {
                let drop_it = matches!(
                    entry,
                    Entry::Line(l)
                        if matches!(l.op, Op::Constraint | Op::Fair)
                            && l.symbol
                                .as_deref()
                                .is_some_and(|sym| drop_syms.iter().any(|d| d == sym))
                );
                if !drop_it {
                    write_entry(&mut out, entry);
                }
            }
            append_trace_section(&mut out, trace_sec);
            out
        }
        Err(err) => {
            if let Some(log) = log {
                log(&format!(
                    "btor2 IR parse failed while dropping assumptions ({err}); falling back to line filter"
                ));
            }
            drop_assumptions_text(btor, drop_syms)
        }
    }
}

fn only_target_text(btor: &str, keep: &str) -> String {
    let liveness = btor
        .lines()
        .any(|l| target_of(l) == Some(("justice", keep)));
    btor.lines()
        .filter(|l| match target_of(l) {
            Some((_, name)) => name == keep,
            None => liveness || l.split_whitespace().nth(1) != Some("fair"),
        })
        .flat_map(|l| [l, "\n"])
        .collect()
}

/// The model with `keep` as its only target (dropping `fair` lines when `keep`
/// is a safety `bad` target), preferring typed [`informal_ir::parse`].
pub(crate) fn only_target(btor: &str, keep: &str) -> String {
    let (core, trace_sec) = informal_svlang::split_trace(btor);
    if let Ok(model) = informal_ir::parse(core) {
        let liveness = model
            .with_op(Op::Justice)
            .any(|l| l.symbol.as_deref() == Some(keep));
        let mut out = String::with_capacity(btor.len());
        for entry in model.entries() {
            let keep_entry = match entry {
                Entry::Sort { .. } => true,
                Entry::Line(l) => match l.op {
                    Op::Bad | Op::Justice => l.symbol.as_deref() == Some(keep),
                    Op::Fair => liveness,
                    _ => true,
                },
            };
            if keep_entry {
                write_entry(&mut out, entry);
            }
        }
        append_trace_section(&mut out, trace_sec);
        return out;
    }
    only_target_text(btor, keep)
}

/// Isolates property `keep` from `btor`, pruning its backward COI via typed
/// [`informal_ir::isolate_target_and_prune`] and dropping `self_helpers`. Logs
/// explicitly before falling back to textual filtering if IR parsing fails.
pub(super) fn isolate_property_model(
    btor: &str,
    keep: &str,
    self_helpers: &[String],
    log: impl Fn(&str),
) -> Result<String, String> {
    let (model, _) = informal_svlang::split_trace(btor);
    match informal_ir::parse(model) {
        Ok(parsed) => {
            let pruned = informal_ir::isolate_target_and_prune(&parsed, keep, self_helpers)
                .ok_or_else(|| format!("no check named {keep} in the model"))?;
            Ok(informal_ir::print(&pruned))
        }
        Err(err) => {
            log(&format!(
                "btor2 IR parse failed while isolating `{keep}` ({err}); falling back to textual target isolation"
            ));
            if !has_target(model, keep) {
                return Err(format!("no check named {keep} in the model"));
            }
            let mut iso = only_target_text(model, keep);
            if !self_helpers.is_empty() {
                iso = drop_assumptions_text(&iso, self_helpers);
            }
            Ok(iso)
        }
    }
}

/// Injects `constraint <-bad_arg> <assume_sym>` lines for RTL assertions promoted via
/// `assume -from_assert`, emitting one constraint per matching `bad` line (`INF-H7`),
/// failing closed on uncompiled `justice` liveness targets (`MC-8`) or malformed Btor2,
/// and bumping trailing `; informal-trace-outputs` IDs to stay monotonic.
pub(in super::super) fn inject_rtl_assert_assumptions(
    btor: &str,
    helpers: &[(String, String)],
) -> Result<String, String> {
    if helpers.is_empty() {
        return Ok(btor.to_string());
    }
    let (core, trace_sec) = informal_svlang::split_trace(btor);
    let parsed = informal_ir::parse(core)
        .map_err(|e| format!("inject_rtl_assert_assumptions: invalid Btor2 model ({e})"))?;
    let mut bad_args: HashMap<&str, Vec<i64>> = HashMap::new();
    for l in parsed.with_op(Op::Bad) {
        if let (Some(&arg), Some(sym)) = (l.args.first(), l.symbol.as_deref()) {
            bad_args.entry(sym).or_default().push(arg);
        }
    }
    let justice_syms: HashSet<&str> = parsed
        .with_op(Op::Justice)
        .filter_map(|l| l.symbol.as_deref())
        .filter(|s| !s.is_empty())
        .collect();
    let max_core_id = parsed.last_id().unwrap_or(0);
    let mut extra = String::new();
    let mut added: u32 = 0;
    for (orig_sym, assume_sym) in helpers {
        if justice_syms.contains(orig_sym.as_str()) {
            return Err(format!(
                "assume -from_assert on liveness property '{orig_sym}' is not supported by raw bad-negation; declare an assume property instead"
            ));
        }
        if let Some(args) = bad_args.get(orig_sym.as_str()) {
            for &bad_arg in args {
                added += 1;
                let _ = writeln!(
                    extra,
                    "{} constraint {} {assume_sym}",
                    max_core_id + added,
                    -bad_arg
                );
            }
        }
    }
    if added == 0 {
        return Ok(btor.to_string());
    }
    let core_emitted = informal_ir::print(&parsed);
    let mut out = String::with_capacity(core_emitted.len() + extra.len() + trace_sec.len() + 64);
    out.push_str(&core_emitted);
    out.push_str(&extra);
    for l in trace_sec.lines() {
        let w: Vec<&str> = l.split_whitespace().collect();
        if w.get(1) == Some(&"output") {
            if let Some(Ok(oid)) = w.first().map(|s| s.parse::<u32>()) {
                let _ = writeln!(out, "{} {}", oid + added, w[1..].join(" "));
                continue;
            }
        }
        out.push_str(l);
        out.push('\n');
    }
    Ok(out)
}

impl Session {
    /// Applies task-level assumption filtering, `assume -from_assert` RTL helper
    /// injection, and sound counter/memory abstractions to a lowered BTOR2 model.
    pub(super) fn apply_post_lower_transforms(
        &self,
        task: &str,
        mut btor2: String,
    ) -> Result<String, String> {
        let disabled = self.disabled_rtl_assumptions(task);
        if !disabled.is_empty() {
            let of = match task {
                EMBEDDED => String::new(),
                t => format!(" in task {t}"),
            };
            self.log(&format!(
                "{} RTL assumption(s) disabled{of} and left out of this model: {}",
                disabled.len(),
                disabled.join(", ")
            ));
            let logger = |msg: &str| self.log(msg);
            btor2 = drop_assumptions_logged(&btor2, &disabled, Some(&logger));
        }
        let rtl_helpers: Vec<(String, String)> = self
            .props
            .iter()
            .filter(|p| {
                p.enabled
                    && p.kind == Kind::Assume
                    && p.task == task
                    && p.rtl_from_assert
                    && !self.is_top_rtl_liveness_helper(p)
            })
            .filter_map(|p| {
                p.from_assert
                    .as_ref()
                    .map(|orig| (orig.clone(), target_name(&p.name)))
            })
            .collect();
        if !rtl_helpers.is_empty() {
            btor2 = inject_rtl_assert_assumptions(&btor2, &rtl_helpers)?;
        }
        if !self.counter_abstractions.is_empty() {
            self.log(&format!(
                "counter abstractions active in this model: {}. A proof holds for the design; a counterexample may use an abstract counter jump",
                crate::complexity::format_abstractions(&self.counter_abstractions)
            ));
            btor2 = crate::complexity::apply_counter_abstractions(
                &btor2,
                &self.counter_abstractions,
                self.design.top.as_deref(),
            )?;
        }
        if !self.memory_abstractions.is_empty() {
            self.log(&format!(
                "memory abstractions active in this model: {}. A proof holds for the design; a counterexample may use an untracked-address read value",
                crate::complexity::format_memory_abstractions(&self.memory_abstractions)
            ));
            btor2 = crate::complexity::apply_memory_abstractions(
                &btor2,
                &self.memory_abstractions,
                self.design.top.as_deref(),
            )?;
        }
        Ok(btor2)
    }

    /// RTL assumption symbols disabled (`assume -disable`) or removed (`assume -remove`) in `task`.
    fn disabled_rtl_assumptions(&self, task: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for p in &self.props {
            if p.task == task
                && p.kind == Kind::Assume
                && !p.enabled
                && (p.rtl || p.copy_of.is_some())
            {
                let sym = target_name(p.copy_of.as_deref().unwrap_or(&p.name));
                if !out.contains(&sym) {
                    out.push(sym);
                }
            }
        }
        if task != EMBEDDED && self.props.iter().any(|p| p.rtl) {
            for orig in self
                .props
                .iter()
                .filter(|p| p.rtl && p.kind == Kind::Assume)
            {
                let present = self.props.iter().any(|p| {
                    p.task == task
                        && p.kind == Kind::Assume
                        && p.copy_of.as_deref() == Some(orig.name.as_str())
                });
                if !present {
                    let sym = target_name(&orig.name);
                    if !out.contains(&sym) {
                        out.push(sym);
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn inject_rtl_assert_assumptions_edge_cases_and_fail_closed() {
        let btor = "1 sort bitvec 1\n2 input 1 top.x\n3 input 1 top.y\n\
            4 bad 2 top.a_multi\n5 bad 3 top.a_multi\n6 justice 1 2 top.a_live\n\
            ; informal-trace-outputs\n7 output 2 top.out_x\n";
        assert_eq!(inject_rtl_assert_assumptions(btor, &[]).unwrap(), btor);
        assert_eq!(
            inject_rtl_assert_assumptions(btor, &[("top.missing".into(), "m".into())]).unwrap(),
            btor
        );
        let injected =
            inject_rtl_assert_assumptions(btor, &[("top.a_multi".into(), "m_multi".into())])
                .unwrap();
        let (core, trace) = informal_svlang::split_trace(&injected);
        let parsed = informal_ir::parse(core).expect("injected core must parse as valid Btor2");
        assert_eq!(parsed.with_op(Op::Constraint).count(), 2);
        assert!(trace.contains("9 output 2 top.out_x\n"), "{trace}");
        let err = inject_rtl_assert_assumptions(
            "1 sort bitvec 1\n99 bad 777 top.a_multi\n",
            &[("top.a_multi".into(), "m_multi".into())],
        )
        .unwrap_err();
        assert!(err.contains("invalid Btor2 model"), "{err}");
    }

    #[test]
    fn typed_drop_only_target_and_logged_isolation_fallback() {
        let btor = "1 sort bitvec 1\n2 input 1 top.a\n3 input 1 top.b\n\
            4 constraint 2 top.asm_keep\n5 constraint 3 top.asm_drop\n\
            6 fair 2 top.fair_a\n7 bad 2 top.p1\n8 justice 1 3 top.p_live\n\
            ; informal-trace-outputs\n9 output 2 top.out_a\n";

        let dropped = drop_assumptions(btor, &["top.asm_drop".into()]);
        assert!(dropped.contains("top.asm_keep") && !dropped.contains("top.asm_drop"));
        assert!(dropped.contains("; informal-trace-outputs\n9 output 2 top.out_a\n"));

        let safety = only_target(btor, "top.p1");
        assert!(safety.contains("top.p1") && !safety.contains("top.p_live"));
        assert!(!safety.contains("top.fair_a") && safety.contains("9 output 2 top.out_a\n"));

        let live = only_target(btor, "top.p_live");
        assert!(
            live.contains("top.p_live") && live.contains("top.fair_a") && !live.contains("top.p1")
        );

        let logs = RefCell::new(Vec::<String>::new());
        let iso = isolate_property_model(btor, "top.p1", &["top.asm_drop".into()], |m| {
            logs.borrow_mut().push(m.to_string())
        })
        .unwrap();
        assert!(
            logs.borrow().is_empty() && iso.contains("top.p1") && !iso.contains("top.asm_drop")
        );

        let bad = "1 sort bitvec 1\n5 bad 999 top.p1\n6 constraint 999 top.drop_me\n";
        let fb = isolate_property_model(bad, "top.p1", &["top.drop_me".into()], |m| {
            logs.borrow_mut().push(m.to_string())
        })
        .unwrap();
        assert_eq!(logs.borrow().len(), 1);
        assert!(logs.borrow()[0].contains("falling back"));
        assert!(fb.contains("top.p1") && !fb.contains("top.drop_me"));
    }
}
