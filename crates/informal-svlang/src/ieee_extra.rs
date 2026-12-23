//! Additional IEEE 1800-2023 semantic checks and opt-in formal lowering helpers
//! in `informal-svlang`:
//! - Duplicate `default clocking` rejection per scope (IEEE 1800-2023 §14.12).
//! - Procedural checker enabling-condition propagation from enclosing `if`/`else`
//!   and `case` control flow (IEEE 1800-2023 §17.3.2).
//! - Opt-in cycle-0 verification of immediate checks inside `initial` blocks
//!   (`set_lowering verify_initial_checks on`).

use crate::types::Diagnostic;
use svlang::netlist::Netlist;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaseKind {
    Normal,
    Wild,
    Inside,
    Unsupported,
}

type CaseBranches = (
    svlang::NodeId,
    Vec<(Vec<svlang::NodeId>, svlang::NodeId)>,
    Option<svlang::NodeId>,
    CaseKind,
);

/// Parse a `SyntaxKind::CaseStmt` into `(selector, arms, default_stmt, kind)`.
fn parse_case_branches(t: &svlang::Tree, stmt: svlang::NodeId) -> Option<CaseBranches> {
    use svlang::syntax::Child;
    use svlang::SyntaxKind;

    let mut is_inside = false;
    let mut is_wild = false;
    let mut is_unsup = false;
    let mut sel_node: Option<svlang::NodeId> = None;
    let mut branches: Vec<(Vec<svlang::NodeId>, svlang::NodeId)> = Vec::new();
    let mut default_stmt: Option<svlang::NodeId> = None;
    let mut cur_pats: Vec<svlang::NodeId> = Vec::new();
    let mut in_default = false;
    let mut after_colon = false;

    for ch in &t.node(stmt).children {
        match *ch {
            Child::Token(ti) => {
                let tok = &t.tokens[ti as usize];
                if tok.kind.is_trivia() {
                    continue;
                }
                match &*tok.text {
                    "randcase" | "matches" => is_unsup = true,
                    "inside" => is_inside = true,
                    "casez" | "casex" => is_wild = true,
                    "default" => {
                        in_default = true;
                        after_colon = true;
                    }
                    ":" => after_colon = true,
                    _ => {}
                }
            }
            Child::Node(n) => {
                if matches!(t.kind(n), SyntaxKind::Attribute | SyntaxKind::StmtLabel) {
                    continue;
                }
                if sel_node.is_none() {
                    sel_node = Some(n);
                    continue;
                }
                if after_colon {
                    if in_default {
                        default_stmt = Some(n);
                    } else {
                        branches.push((std::mem::take(&mut cur_pats), n));
                    }
                    in_default = false;
                    after_colon = false;
                } else {
                    cur_pats.push(n);
                }
            }
        }
    }

    let kind = if is_unsup {
        CaseKind::Unsupported
    } else if is_inside {
        CaseKind::Inside
    } else if is_wild {
        CaseKind::Wild
    } else {
        CaseKind::Normal
    };
    Some((sel_node?, branches, default_stmt, kind))
}

/// Build the SystemVerilog boolean predicate matching a single `case` arm.
fn build_case_arm_pred(sel_txt: &str, pats: &[String], kind: CaseKind) -> Option<String> {
    if pats.is_empty() {
        return None;
    }
    match kind {
        CaseKind::Inside => Some(format!("(({sel_txt}) inside {{ {} }})", pats.join(", "))),
        CaseKind::Normal | CaseKind::Wild => {
            let op = if kind == CaseKind::Wild { "==?" } else { "==" };
            let terms: Vec<String> = pats
                .iter()
                .map(|p| format!("(({sel_txt}) {op} ({p}))"))
                .collect();
            if terms.len() == 1 {
                Some(terms.into_iter().next().expect("len == 1"))
            } else {
                Some(format!("({})", terms.join(" || ")))
            }
        }
        CaseKind::Unsupported => None,
    }
}

/// IEEE 1800-2023 §14.12: at most one `default clocking` declaration is allowed
/// in a given module, interface, program, checker, or generate block scope.
pub(crate) fn check_duplicate_default_clocking(
    trees: &[svlang::Tree],
    files: &[String],
) -> Vec<Diagnostic> {
    use svlang::syntax::Child;
    use svlang::{NodeId, SyntaxKind};

    fn is_default_clocking(t: &svlang::Tree, node: NodeId) -> bool {
        if t.kind(node) != SyntaxKind::ClockingDecl {
            return false;
        }
        t.node(node).children.iter().any(|c| match *c {
            Child::Token(i) => &*t.tokens[i as usize].text == "default",
            _ => false,
        })
    }

    fn collect_direct_defaults(t: &svlang::Tree, scope: NodeId, out: &mut Vec<NodeId>) {
        for ch in t.children(scope) {
            match t.kind(ch) {
                SyntaxKind::ClockingDecl if is_default_clocking(t, ch) => out.push(ch),
                SyntaxKind::GenerateRegion => collect_direct_defaults(t, ch, out),
                _ => {}
            }
        }
    }

    let mut out = Vec::new();
    let mut locator = svlang::Locator::new(files.to_vec());
    for (ti, t) in trees.iter().enumerate() {
        for n in t.preorder() {
            if !matches!(
                t.kind(n),
                SyntaxKind::ModuleDecl
                    | SyntaxKind::InterfaceDecl
                    | SyntaxKind::ProgramDecl
                    | SyntaxKind::CheckerDecl
                    | SyntaxKind::GenerateBlock
            ) {
                continue;
            }
            let mut defaults = Vec::new();
            collect_direct_defaults(t, n, &mut defaults);
            if defaults.len() > 1 {
                for &dup in &defaults[1..] {
                    let sv_span = locator.node_span(ti, t, dup);
                    let span = crate::macro_attr::convert_sv_span(locator.files(), sv_span);
                    let file = span.as_ref().map(|s| s.file.clone());
                    let line = span.as_ref().map(|s| s.start_line);
                    let column = span.as_ref().map(|s| s.start_column);
                    out.push(Diagnostic {
                        severity: "error".into(),
                        message: "duplicate default clocking declaration in the same scope (IEEE 1800-2023 §14.12)".into(),
                        file,
                        line,
                        column,
                        span,
                        macro_call: None,
                    });
                }
            }
        }
    }
    out
}

fn contains_kind(t: &svlang::Tree, node: svlang::NodeId, target: svlang::SyntaxKind) -> bool {
    if t.kind(node) == target {
        return true;
    }
    t.children(node).any(|ch| contains_kind(t, ch, target))
}

/// Walk statements under `node` while tracking enclosing `if`/`else` and `case`
/// branch guards in `conds`, invoking `on_target` on every `target` node.
/// When `fail_prefix` is `Some(prefix)`, unsupported or malformed control flow
/// (such as loops or `randcase`/`matches`) enclosing a `target` fails closed.
fn walk_guarded_stmts<F>(
    t: &svlang::Tree,
    node: svlang::NodeId,
    target: svlang::SyntaxKind,
    fail_prefix: Option<&str>,
    conds: &mut Vec<String>,
    on_target: &mut F,
) -> Result<(), String>
where
    F: FnMut(svlang::NodeId, &[String]),
{
    use svlang::{NodeId, SyntaxKind};

    let fail_if_contains = |reason: &str| -> Result<(), String> {
        if let Some(prefix) = fail_prefix {
            if contains_kind(t, node, target) {
                return Err(format!("{prefix}: {reason}"));
            }
        }
        Ok(())
    };

    if t.kind(node) == target {
        on_target(node, conds);
        return Ok(());
    }
    match t.kind(node) {
        SyntaxKind::LoopStmt | SyntaxKind::DoWhileStmt => {
            fail_if_contains("statement inside loop is not supported")?;
            return Ok(());
        }
        SyntaxKind::IfStmt => {
            let kids: Vec<NodeId> = t
                .children(node)
                .filter(|&c| !matches!(t.kind(c), SyntaxKind::Attribute | SyntaxKind::StmtLabel))
                .collect();
            if kids.len() < 2 {
                fail_if_contains("malformed if statement")?;
                return Ok(());
            }
            let cond_txt = t.bare_text(kids[0]).trim().to_string();
            if cond_txt.is_empty() {
                fail_if_contains("empty if condition")?;
                return Ok(());
            }
            conds.push(format!("({cond_txt})"));
            walk_guarded_stmts(t, kids[1], target, fail_prefix, conds, on_target)?;
            conds.pop();
            if let Some(else_n) = t
                .child(node, SyntaxKind::ElseClause)
                .or_else(|| kids.get(2).copied())
            {
                conds.push(format!("!({cond_txt})"));
                walk_guarded_stmts(t, else_n, target, fail_prefix, conds, on_target)?;
                conds.pop();
            }
            return Ok(());
        }
        SyntaxKind::CaseStmt => {
            let Some((sel_node, branches, default_stmt, ckind)) = parse_case_branches(t, node)
            else {
                fail_if_contains("malformed case statement")?;
                return Ok(());
            };
            if ckind == CaseKind::Unsupported {
                fail_if_contains("randcase/matches case statement is not supported")?;
                return Ok(());
            }
            let sel_txt = t.bare_text(sel_node).trim().to_string();
            if sel_txt.is_empty() {
                fail_if_contains("empty case selector")?;
                return Ok(());
            }
            let mut prior_preds: Vec<String> = Vec::new();
            for (pats, arm_stmt) in branches {
                let pat_txts: Vec<String> = pats
                    .iter()
                    .map(|&p| t.bare_text(p).trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let Some(arm_pred) = build_case_arm_pred(&sel_txt, &pat_txts, ckind) else {
                    fail_if_contains("empty case pattern")?;
                    continue;
                };
                let pushed_prior = if !prior_preds.is_empty() {
                    conds.push(format!("!({})", prior_preds.join(" || ")));
                    true
                } else {
                    false
                };
                conds.push(arm_pred.clone());
                walk_guarded_stmts(t, arm_stmt, target, fail_prefix, conds, on_target)?;
                conds.pop();
                if pushed_prior {
                    conds.pop();
                }
                prior_preds.push(arm_pred);
            }
            if let Some(def_stmt) = default_stmt {
                let pushed_prior = if !prior_preds.is_empty() {
                    conds.push(format!("!({})", prior_preds.join(" || ")));
                    true
                } else {
                    false
                };
                walk_guarded_stmts(t, def_stmt, target, fail_prefix, conds, on_target)?;
                if pushed_prior {
                    conds.pop();
                }
            }
            return Ok(());
        }
        _ => {}
    }
    for ch in t.children(node) {
        walk_guarded_stmts(t, ch, target, fail_prefix, conds, on_target)?;
    }
    Ok(())
}

fn ensure_1bit(
    nl: &mut Netlist,
    val: svlang::netlist::ValueId,
    mutated: &mut bool,
) -> svlang::netlist::ValueId {
    use svlang::netlist::{NetOp, ValueId, ValueKind, ValueNode};
    if nl.value(val).width == 1 {
        return val;
    }
    let id = ValueId(nl.values.len() as u32);
    let four = nl.value(val).four_state;
    nl.values.push(ValueNode {
        id,
        kind: ValueKind::Op {
            op: NetOp::RedOr,
            args: vec![val],
        },
        width: 1,
        signed: false,
        four_state: four,
        name: None,
        loc: svlang::Loc::default(),
    });
    *mutated = true;
    id
}

fn push_log_and(
    nl: &mut Netlist,
    a: svlang::netlist::ValueId,
    b: svlang::netlist::ValueId,
    mutated: &mut bool,
) -> svlang::netlist::ValueId {
    use svlang::netlist::{NetOp, ValueId, ValueKind, ValueNode};
    let id = ValueId(nl.values.len() as u32);
    let four = nl.value(a).four_state || nl.value(b).four_state;
    nl.values.push(ValueNode {
        id,
        kind: ValueKind::Op {
            op: NetOp::LogAnd,
            args: vec![a, b],
        },
        width: 1,
        signed: false,
        four_state: four,
        name: None,
        loc: svlang::Loc::default(),
    });
    *mutated = true;
    id
}

/// Compiles immediate `assert` / `assume` / `cover` statements inside `initial`
/// blocks as formal cycle-0 checks (`set_lowering verify_initial_checks on`).
/// Each check is gated by a 1-bit model-step time-0 indicator (`model_step=true`,
/// `init=1'b1, next=1'b0`) conjoined with any enclosing `if`/`else`/`case` branch
/// guards, so it fires exclusively on model step 0 when its branch is active.
pub(crate) fn initial_time0_checks(
    comp: &svlang::Compilation,
    design: &svlang::ElaboratedDesign,
    nl: &mut Netlist,
    isunknown_is_false: bool,
) -> Result<(), String> {
    use svlang::netlist::{Check, CheckKind, State, StateId, ValueId, ValueKind, ValueNode};
    use svlang::syntax::Child;
    use svlang::{ElabItemKind, SyntaxKind};

    let mut extracted: Vec<(String, String, CheckKind, String, Vec<String>, svlang::Loc)> =
        Vec::new();
    let mut unnamed_counts = [0usize; 3];
    let mut locator = svlang::Locator::new(design.files.clone());

    for inst in &design.instances {
        for item in &inst.items {
            if item.kind != ElabItemKind::ProceduralBlock {
                continue;
            }
            let Some(t) = comp.trees().get(item.tree) else {
                continue;
            };
            let first_kw = t
                .token_bounds(item.node)
                .map(|(lo, _)| &*t.tokens[lo as usize].text);
            if first_kw != Some("initial") {
                continue;
            }
            let mut conds = Vec::new();
            let mut stmts = Vec::new();
            walk_guarded_stmts(
                t,
                item.node,
                SyntaxKind::AssertStmt,
                Some("verify_initial_checks"),
                &mut conds,
                &mut |stmt, guards| stmts.push((stmt, guards.to_vec())),
            )?;
            for (stmt, guard_conds) in stmts {
                let own: Vec<&str> = t
                    .node(stmt)
                    .children
                    .iter()
                    .filter_map(|c| match *c {
                        Child::Token(i) => Some(&*t.tokens[i as usize].text),
                        _ => None,
                    })
                    .collect();
                let kind = if own.contains(&"assume") {
                    CheckKind::Assume
                } else if own.contains(&"cover") {
                    CheckKind::Cover
                } else {
                    CheckKind::Assert
                };
                let label = t
                    .child(stmt, SyntaxKind::StmtLabel)
                    .map(|l| {
                        t.bare_text(l)
                            .trim()
                            .trim_end_matches(':')
                            .trim()
                            .to_string()
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        let (idx, prefix) = match kind {
                            CheckKind::Assert => (0, "_init_assert_"),
                            CheckKind::Assume => (1, "_init_assume_"),
                            CheckKind::Cover => (2, "_init_cover_"),
                        };
                        unnamed_counts[idx] += 1;
                        format!("{prefix}{}", unnamed_counts[idx])
                    });
                let Some(cond_node) = t
                    .children(stmt)
                    .find(|&c| !matches!(t.kind(c), SyntaxKind::Attribute | SyntaxKind::StmtLabel))
                else {
                    continue;
                };
                let cond_text = t.bare_text(cond_node).trim().to_string();
                if cond_text.is_empty() {
                    continue;
                }
                let loc = t
                    .token_bounds(stmt)
                    .map(|(lo, _)| locator.loc(item.tree, t, lo))
                    .unwrap_or_default();
                let full_name = format!("{}.{label}", inst.path);
                extracted.push((
                    inst.path.clone(),
                    full_name,
                    kind,
                    cond_text,
                    guard_conds,
                    loc,
                ));
            }
        }
    }

    if extracted.is_empty() {
        return Ok(());
    }

    let zero_id = ValueId(nl.values.len() as u32);
    nl.values.push(ValueNode {
        id: zero_id,
        kind: ValueKind::Const(svlang::CVal::new(1, false, 0)),
        width: 1,
        signed: false,
        four_state: false,
        name: None,
        loc: svlang::Loc::default(),
    });
    let st_id = StateId(nl.states.len() as u32);
    let t0_out = ValueId(nl.values.len() as u32);
    nl.values.push(ValueNode {
        id: t0_out,
        kind: ValueKind::StateOut(st_id),
        width: 1,
        signed: false,
        four_state: false,
        name: Some(format!("{}._sva_init_t0", nl.top)),
        loc: svlang::Loc::default(),
    });
    nl.states.push(State {
        id: st_id,
        name: format!("{}._sva_init_t0", nl.top),
        width: 1,
        signed: false,
        four_state: false,
        clock: None,
        async_reset: None,
        latch_enable: None,
        model_step: true,
        init: Some(svlang::CVal::new(1, false, 1)),
        next: zero_id,
        out: t0_out,
        loc: svlang::Loc::default(),
    });

    let mut mutated_values = true;
    for (scope, full_name, kind, cond_text, guard_conds, loc) in extracted {
        let mut arena = svlang::ExprArena::new();
        let (enable, cond_val) = if guard_conds.is_empty() {
            let prop = comp
                .bind_property_in_scope(design, &scope, &format!("({cond_text})"), &mut arena)
                .map_err(|ds| {
                    format!(
                        "initial check `{full_name}`: {}",
                        ds.into_iter()
                            .map(|d| d.message)
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                })?;
            let svlang::PropExpr::Seq(svlang::SeqExpr::Bool(e)) = prop.expr else {
                return Err(format!(
                    "initial check `{full_name}`: expression `{cond_text}` is not a boolean"
                ));
            };
            let pairs = nl
                .lower_external_property_with_options(
                    comp.trees(),
                    design,
                    &arena,
                    &prop,
                    false,
                    isunknown_is_false,
                )
                .map_err(|ds| {
                    format!(
                        "initial check `{full_name}`: {}",
                        ds.into_iter()
                            .map(|d| d.message)
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                })?;
            let Some((_, cond_val)) = pairs.iter().find(|(id, _)| *id == e).copied() else {
                return Err(format!(
                    "initial check `{full_name}`: expression `{cond_text}` was not lowered"
                ));
            };
            (nl.states[st_id.0 as usize].out, cond_val)
        } else {
            let guard_expr = guard_conds.join(" && ");
            let packed_expr =
                format!("{{(({guard_expr}) ? 1'b1 : 1'b0), (({cond_text}) ? 1'b1 : 1'b0)}}");
            let prop = comp
                .bind_property_in_scope(design, &scope, &packed_expr, &mut arena)
                .map_err(|ds| {
                    format!(
                        "initial check `{full_name}`: {}",
                        ds.into_iter()
                            .map(|d| d.message)
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                })?;
            let svlang::PropExpr::Seq(svlang::SeqExpr::Bool(e_pair)) = prop.expr else {
                return Err(format!(
                    "initial check `{full_name}`: guard `{guard_expr}` or expression `{cond_text}` is not a boolean"
                ));
            };
            let pairs = nl
                .lower_external_property_with_options(
                    comp.trees(),
                    design,
                    &arena,
                    &prop,
                    false,
                    isunknown_is_false,
                )
                .map_err(|ds| {
                    format!(
                        "initial check `{full_name}`: {}",
                        ds.into_iter()
                            .map(|d| d.message)
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                })?;
            let Some((_, pair_val)) = pairs.iter().find(|(id, _)| *id == e_pair).copied() else {
                return Err(format!(
                    "initial check `{full_name}`: guarded expression `{cond_text}` was not lowered"
                ));
            };
            let pair_four = nl.value(pair_val).four_state;
            let guard_1b = ValueId(nl.values.len() as u32);
            nl.values.push(ValueNode {
                id: guard_1b,
                kind: ValueKind::Op {
                    op: svlang::netlist::NetOp::Slice { hi: 1, lo: 1 },
                    args: vec![pair_val],
                },
                width: 1,
                signed: false,
                four_state: pair_four,
                name: None,
                loc: svlang::Loc::default(),
            });
            let cond_val = ValueId(nl.values.len() as u32);
            nl.values.push(ValueNode {
                id: cond_val,
                kind: ValueKind::Op {
                    op: svlang::netlist::NetOp::Slice { hi: 0, lo: 0 },
                    args: vec![pair_val],
                },
                width: 1,
                signed: false,
                four_state: pair_four,
                name: None,
                loc: svlang::Loc::default(),
            });
            let cur_t0_out = nl.states[st_id.0 as usize].out;
            let en_id = push_log_and(nl, cur_t0_out, guard_1b, &mut mutated_values);
            (en_id, cond_val)
        };
        nl.checks.push(Check {
            kind,
            label: Some(full_name),
            immediate: true,
            enable,
            expr: cond_val,
            clock: None,
            loc,
        });
    }
    if mutated_values {
        nl.toposort();
    }
    Ok(())
}

/// Propagates enclosing procedural `if`/`else` and `case` enabling conditions onto
/// concurrent properties and immediate checks inside procedurally instantiated
/// `checker`s (IEEE 1800-2023 §17.3.2).
pub(crate) fn procedural_checker_enables(
    comp: &svlang::Compilation,
    design: &svlang::ElaboratedDesign,
    nl: &mut Netlist,
    isunknown_is_false: bool,
) -> Result<(), String> {
    use svlang::{ElabItemKind, SyntaxKind};

    let checker_paths: std::collections::HashSet<&str> = design
        .instances
        .iter()
        .filter(|i| i.is_checker)
        .map(|i| i.path.as_str())
        .collect();
    if checker_paths.is_empty() {
        return Ok(());
    }

    let mut guards: Vec<(String, String, String)> = Vec::new();
    for inst in &design.instances {
        for item in &inst.items {
            if item.kind != ElabItemKind::ProceduralBlock {
                continue;
            }
            let Some(t) = comp.trees().get(item.tree) else {
                continue;
            };
            let mut conds = Vec::new();
            let mut found = Vec::new();
            let _ = walk_guarded_stmts(
                t,
                item.node,
                SyntaxKind::Instantiation,
                None,
                &mut conds,
                &mut |node, guards| {
                    if guards.is_empty() {
                        return;
                    }
                    let expr = guards.join(" && ");
                    for inst_n in t
                        .children(node)
                        .filter(|&c| t.kind(c) == SyntaxKind::Instance)
                    {
                        if let Some(nm_n) = t.child(inst_n, SyntaxKind::Name) {
                            let raw_owned = t.bare_text(nm_n);
                            let raw = raw_owned.trim();
                            let name = raw.strip_prefix('\\').unwrap_or(raw);
                            if !name.is_empty() {
                                found.push((name.to_string(), expr.clone()));
                            }
                        }
                    }
                },
            );
            for (inst_name, cond_expr) in found {
                let candidate = if item.scope_prefix.is_empty() {
                    format!("{}.{inst_name}", inst.path)
                } else {
                    let scoped = format!("{}.{}.{inst_name}", inst.path, item.scope_prefix);
                    if checker_paths.contains(scoped.as_str()) {
                        scoped
                    } else {
                        format!("{}.{inst_name}", inst.path)
                    }
                };
                if checker_paths.contains(candidate.as_str()) {
                    guards.push((inst.path.clone(), candidate, cond_expr));
                }
            }
        }
    }

    if guards.is_empty() {
        return Ok(());
    }

    let mut mutated_values = false;
    for (parent_scope, checker_path, cond_expr) in guards {
        let mut arena = svlang::ExprArena::new();
        let prop = comp
            .bind_property_in_scope(design, &parent_scope, &format!("({cond_expr})"), &mut arena)
            .map_err(|ds| {
                format!(
                    "procedural checker `{checker_path}` enable `{cond_expr}`: {}",
                    ds.into_iter()
                        .map(|d| d.message)
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            })?;
        let svlang::PropExpr::Seq(svlang::SeqExpr::Bool(e)) = prop.expr else {
            continue;
        };
        let pairs = nl
            .lower_external_property_with_options(
                comp.trees(),
                design,
                &arena,
                &prop,
                false,
                isunknown_is_false,
            )
            .map_err(|ds| {
                format!(
                    "procedural checker `{checker_path}` enable `{cond_expr}`: {}",
                    ds.into_iter()
                        .map(|d| d.message)
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            })?;
        let Some((_, raw_val)) = pairs.into_iter().find(|(id, _)| *id == e) else {
            continue;
        };
        let en_1b = ensure_1bit(nl, raw_val, &mut mutated_values);

        let prefix = format!("{checker_path}.");
        for i in 0..nl.property_names.len() {
            if !nl.property_names[i].starts_with(&prefix) {
                continue;
            }
            if i < nl.property_enables.len() {
                nl.property_enables[i] = match nl.property_enables[i] {
                    None => Some(en_1b),
                    Some(prev) => Some(push_log_and(nl, prev, en_1b, &mut mutated_values)),
                };
            }
        }
        for ci in 0..nl.checks.len() {
            let matches_prefix = nl.checks[ci].immediate
                && nl.checks[ci]
                    .label
                    .as_deref()
                    .is_some_and(|l| l.starts_with(&prefix) && !l.contains(':'));
            if matches_prefix {
                let prev = nl.checks[ci].enable;
                nl.checks[ci].enable = push_log_and(nl, prev, en_1b, &mut mutated_values);
            }
        }
    }
    if mutated_values {
        nl.toposort();
    }
    Ok(())
}
