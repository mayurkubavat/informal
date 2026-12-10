//! Cross-app target resolution (`sec::`, `xprop::`, `spv::`, plus regular FPV
//! properties) and dossier helpers shared by `why_cex` and `cex_diagnose`.

use super::{err, find, no_trace_err, prop_view, ApiError};
use crate::diagnose;
use informal_fpv::sec::{SecCheck, SecStatus};
use informal_fpv::spv::{SpvRule, SpvStatus};
use informal_fpv::xprop::{XpropItem, XpropStatus};
use informal_fpv::{Property, Session};
use informal_svlang::{CompiledDesign, Request, Scope};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(super) enum TargetKind {
    Prop(Box<Property>),
    Sec(SecCheck),
    Xprop(XpropItem),
    Spv(SpvRule),
}

pub(super) struct ResolvedTarget {
    pub(super) kind: TargetKind,
    pub(super) view: Value,
    pub(super) slice_target: String,
    pub(super) trace_path: String,
}

pub(super) struct SecSide {
    pub(super) scopes: Vec<Scope>,
    pub(super) req: Request,
    pub(super) compiled: Option<Arc<CompiledDesign>>,
}

fn finish_app(
    kind: TargetKind,
    q: String,
    expr: String,
    status: &str,
    trace: Option<(Option<u32>, &str)>,
    meta: (Option<&str>, u128, &str, &'static str),
) -> Result<ResolvedTarget, ApiError> {
    let (engine, ms, task, tool) = meta;
    let Some((depth, path)) = trace else {
        return Err(err(
            "no_trace",
            format!("{q} has no trace: its status is {status}"),
        )
        .with_tool(tool)
        .with_hint("Only falsified app checks (`cex`) produce a counterexample trace."));
    };
    let mut view = json!({
        "name": q, "kind": "assert", "expr": expr, "enabled": true,
        "origin": "user", "status": "cex", "time_ms": ms as u64,
        "has_trace": true, "task": task,
    });
    if let Some(m) = view.as_object_mut() {
        if let Some(e) = engine.filter(|e| !e.is_empty()) {
            m.insert("engine".into(), json!(e));
        }
        if let Some(d) = depth {
            m.insert("depth".into(), json!(d));
        }
    }
    Ok(ResolvedTarget {
        kind,
        view,
        slice_target: q,
        trace_path: path.into(),
    })
}

fn match_sec(s: &Session, key: &str) -> Option<Result<ResolvedTarget, ApiError>> {
    let c = s
        .sec
        .checks
        .iter()
        .find(|c| c.name == key || c.imp_sig == key)?;
    let trace = match (&c.status, c.trace.as_deref()) {
        (SecStatus::Cex { depth }, Some(p)) => Some((*depth, p)),
        _ => None,
    };
    let lat = if c.latency > 0 {
        format!(" (latency {})", c.latency)
    } else {
        String::new()
    };
    let expr = format!("spec.{} == imp.{}{lat}", c.spec_sig, c.imp_sig);
    let q = format!("sec::{}", c.name);
    Some(finish_app(
        TargetKind::Sec(c.clone()),
        q,
        expr,
        c.status.word(),
        trace,
        (c.engine.as_deref(), c.ms, "sec", "check_sec"),
    ))
}

fn match_xprop(s: &Session, key: &str) -> Option<Result<ResolvedTarget, ApiError>> {
    let top = s.design.top.as_deref();
    let it = s.xprop.items.iter().find(|it| {
        it.name == key
            || top.is_some_and(|t| it.name == format!("{t}.{key}"))
            || format!("xprop_{}", it.name) == key
    })?;
    let trace = match (it.status, it.trace.as_deref()) {
        (XpropStatus::Cex { depth }, Some(p)) => Some((depth, p)),
        _ => None,
    };
    let expr = format!("xprop({}) [{}]", it.name, it.category);
    let q = format!("xprop::{}", it.name);
    Some(finish_app(
        TargetKind::Xprop(it.clone()),
        q,
        expr,
        it.status.word(),
        trace,
        (it.engine.as_deref(), it.ms, "xprop", "check_xprop"),
    ))
}

fn match_spv(s: &Session, key: &str) -> Option<Result<ResolvedTarget, ApiError>> {
    let r = s
        .spv
        .iter()
        .find(|r| r.name == key || format!("spv_{}", r.name) == key)?;
    let trace = match (&r.status, r.trace.as_deref()) {
        (SpvStatus::Cex { depth }, Some(p)) => Some((*depth, p)),
        _ => None,
    };
    let mut expr = format!("no_flow([{}] -> [{}])", r.from.join(", "), r.to.join(", "));
    if let Some(c) = r.cond.as_deref().filter(|c| !c.is_empty()) {
        expr.push_str(&format!(" when ({c})"));
    }
    let task = if r.task.is_empty() { "spv" } else { &r.task };
    let q = format!("spv::{}", r.name);
    Some(finish_app(
        TargetKind::Spv(r.clone()),
        q,
        expr,
        r.status.word(),
        trace,
        (r.engine.as_deref(), r.ms, task, "check_spv"),
    ))
}

fn match_prop(s: &Session, name: &str) -> Result<Result<ResolvedTarget, ApiError>, ApiError> {
    find(s, name).map(|i| {
        let p = &s.props[i];
        let path = p.trace.as_ref().ok_or_else(|| no_trace_err(p))?;
        Ok(ResolvedTarget {
            kind: TargetKind::Prop(Box::new(p.clone())),
            view: prop_view(p, false),
            slice_target: p.name.clone(),
            trace_path: path.clone(),
        })
    })
}

/// Resolves an FPV property or `sec::` / `xprop::` / `spv::` app check with a trace.
pub(super) fn resolve_target(s: &Session, name: &str) -> Result<ResolvedTarget, ApiError> {
    let miss = |key: &str, label: &str, tool: &'static str, pool: Vec<&str>| {
        err("not_found", format!("no {label} named {key}"))
            .with_tool(tool)
            .with_candidates(diagnose::closest_matches(key, pool, 3))
    };
    if let Some(k) = name.strip_prefix("sec::") {
        let pool = s.sec.checks.iter().map(|c| c.name.as_str()).collect();
        match_sec(s, k)
            .or_else(|| match_prop(s, name).ok())
            .ok_or_else(|| miss(k, "SEC check", "check_sec", pool))?
    } else if let Some(k) = name.strip_prefix("xprop::") {
        let pool = s.xprop.items.iter().map(|i| i.name.as_str()).collect();
        match_xprop(s, k)
            .or_else(|| match_prop(s, name).ok())
            .ok_or_else(|| miss(k, "X-prop item", "check_xprop", pool))?
    } else if let Some(k) = name.strip_prefix("spv::") {
        let pool = s.spv.iter().map(|r| r.name.as_str()).collect();
        match_spv(s, k)
            .or_else(|| match_prop(s, name).ok())
            .ok_or_else(|| miss(k, "SPV rule", "check_spv", pool))?
    } else if let Ok(res) = match_prop(s, name) {
        res
    } else if let Some(res) = match_sec(s, name)
        .or_else(|| match_xprop(s, name))
        .or_else(|| match_spv(s, name))
    {
        res
    } else {
        Err(find(s, name).unwrap_err())
    }
}

/// Builds SEC `(imp, spec, reset)` navigation contexts when diagnosing a `sec::` check.
pub(super) fn sec_overlay(
    s: &Session,
    kind: &TargetKind,
) -> Option<(SecSide, SecSide, Option<String>)> {
    if !matches!(kind, TargetKind::Sec(_)) {
        return None;
    }
    let u = s.sec.setup.as_ref()?;
    let side = |spec: bool| {
        let mut req = Request::default();
        let cd = if spec {
            req.files = u.spec_files.clone();
            req.defines = u.spec_defines.clone();
            req.incdirs = u.spec_incdirs.clone();
            req.top = u.spec_top.clone();
            req.params = u.spec_params.clone();
            &s.sec.spec_compiled
        } else {
            req.files = u.imp_files.clone();
            req.defines = u.imp_defines.clone();
            req.incdirs = u.imp_incdirs.clone();
            req.top = u.imp_top.clone();
            req.params = u.imp_params.clone();
            &s.sec.imp_compiled
        };
        let scopes = cd
            .as_ref()
            .map(|c| informal_svlang::design_from_compiled(c, &req).hierarchy)
            .unwrap_or_default();
        SecSide {
            scopes,
            req,
            compiled: cd.clone(),
        }
    };
    Some((side(false), side(true), u.reset.clone()))
}

/// Strips miter prefixes (`m0.`, `m1.`, `spec.`, `imp.`, `shared.`, `keypoint.`)
/// and copy suffixes (`__m0`, `__m1`), returning `(rtl_signal, is_spec_side)`.
pub(super) fn strip_app_signal<'a>(sig: &'a str, kind: &TargetKind) -> (&'a str, bool) {
    let strip = |s: &'a str, pfx: &[&str]| pfx.iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s);
    match kind {
        TargetKind::Prop(_) => (sig, false),
        TargetKind::Sec(_) => sig.strip_prefix("spec.").map_or_else(
            || (strip(sig, &["imp.", "shared.", "keypoint."]), false),
            |r| (r, true),
        ),
        TargetKind::Xprop(_) | TargetKind::Spv(_) => {
            let s = strip(sig, &["m0.", "m1.", "shared."]);
            (
                s.strip_suffix("__m0")
                    .or_else(|| s.strip_suffix("__m1"))
                    .unwrap_or(s),
                false,
            )
        }
    }
}

pub(super) fn classify_role(
    sig: &str,
    kind: &TargetKind,
    scopes: &[Scope],
    spec_scopes: &[Scope],
) -> &'static str {
    if sig.starts_with("keypoint.") {
        return "internal_state";
    }
    let (base, is_spec) = strip_app_signal(sig, kind);
    let (a, b) = if is_spec {
        (spec_scopes, scopes)
    } else {
        (scopes, spec_scopes)
    };
    match diagnose::classify_signal_role(base, a) {
        "unknown" if !b.is_empty() => diagnose::classify_signal_role(base, b),
        role => role,
    }
}

pub(super) fn triage_hint(
    kind: &TargetKind,
    rep: &informal_fpv::why_cex::WhyCexReport,
    signal_roles: &BTreeMap<String, String>,
    lint_rules: &[String],
) -> String {
    let (active, frame) = (&rep.active_signals, rep.failure_frame);
    match kind {
        TargetKind::Prop(prop) => diagnose::cex_triage_hint(prop, active, signal_roles, lint_rules),
        TargetKind::Sec(c) => {
            let mode = if c.kind.starts_with("lec_") { "LEC combinational mismatch" } else { "SEC sequential equivalence mismatch" };
            let lat = if c.latency > 0 { format!(" (latency {})", c.latency) } else { String::new() };
            format!("{mode} on `{}` (`spec.{}` vs `imp.{}`{lat}) at frame {frame}. Active causal signals: [{}]. Verify whether the driving stimulus is legal (or needs a `check_sec` assumption, `-x_mode`, or `-latency` alignment) versus a functional RTL divergence in `imp`.", c.name, c.spec_sig, c.imp_sig, active.join(", "))
        }
        TargetKind::Xprop(it) => format!("X-propagation leak into `{}` ({}) at frame {frame}: miter copies `m0` and `m1` diverge along [{}]. Inspect the RTL driver snippets for registers missing reset initialization, explicit `'x` literals, or incomplete mux/case defaults; fix the RTL reset/default path or waive intentional don't-care sinks via `check_xprop(action=\"waive\")`.", it.name, it.category, active.join(", ")),
        TargetKind::Spv(r) => {
            let cond = r.cond.as_deref().filter(|c| !c.is_empty()).map(|c| format!(" under condition `{c}`")).unwrap_or_default();
            format!("SPV information-flow leak for rule `{}` (`[{}]` -> `[{}]`{cond}) at frame {frame}: miter copies `m0` and `m1` diverge along [{}]. Inspect the RTL driver snippets for missing gating/clearing, shared storage covert channels, or missing isolation guard (`-cond`).", r.name, r.from.join(", "), r.to.join(", "), active.join(", "))
        }
    }
}
