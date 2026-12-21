//! Additional IEEE 1800-2023 semantic checks and opt-in formal lowering helpers
//! in `informal-svlang`:
//! - Duplicate `default clocking` rejection per scope (IEEE 1800-2023 §14.12).
//! - Procedural checker enabling-condition propagation from enclosing `if`/`else`
//!   control flow (IEEE 1800-2023 §17.3.2).
//! - Opt-in cycle-0 verification of immediate checks inside `initial` blocks
//!   (`set_lowering verify_initial_checks on`).

use crate::types::{Diagnostic, Request};
use svlang::netlist::Netlist;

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

/// Compiles immediate `assert` / `assume` / `cover` statements inside `initial`
/// blocks as formal cycle-0 checks (`set_lowering verify_initial_checks on`).
/// Each check is gated by a 1-bit time-0 indicator flop (`init=1'b1, next=1'b0`)
/// so it fires exclusively on the first cycle before sequential state updates.
pub(crate) fn initial_time0_checks(
    comp: &svlang::Compilation,
    design: &svlang::ElaboratedDesign,
    nl: &mut Netlist,
    req: &Request,
) -> Result<(), String> {
    use svlang::netlist::{
        Check, CheckKind, ClockSpec, Edge, State, StateId, ValueId, ValueKind, ValueNode,
    };
    use svlang::syntax::Child;
    use svlang::{ElabItemKind, NodeId, SyntaxKind};

    fn collect_asserts(t: &svlang::Tree, root: NodeId, out: &mut Vec<NodeId>) {
        if t.kind(root) == SyntaxKind::AssertStmt {
            out.push(root);
            return;
        }
        for ch in t.children(root) {
            collect_asserts(t, ch, out);
        }
    }

    let mut extracted: Vec<(String, String, CheckKind, String, svlang::Loc)> = Vec::new();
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
            let mut stmts = Vec::new();
            collect_asserts(t, item.node, &mut stmts);
            for stmt in stmts {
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
                extracted.push((inst.path.clone(), full_name, kind, cond_text, loc));
            }
        }
    }

    if extracted.is_empty() {
        return Ok(());
    }

    let primary_clock = nl
        .states
        .iter()
        .find_map(|s| s.clock)
        .or_else(|| {
            let clk_name = req.clocks.first().map(|(c, _, _)| c.as_str());
            nl.inputs
                .iter()
                .enumerate()
                .find(|(_, inp)| {
                    clk_name.is_some_and(|c| inp.name == c || inp.name.ends_with(&format!(".{c}")))
                })
                .or_else(|| nl.inputs.iter().enumerate().next())
                .map(|(i, _)| {
                    let sig = nl
                        .values
                        .iter()
                        .position(|v| matches!(v.kind, ValueKind::Input(idx) if idx == i))
                        .map(|idx| ValueId(idx as u32))
                        .unwrap_or_else(|| {
                            let id = ValueId(nl.values.len() as u32);
                            nl.values.push(ValueNode {
                                id,
                                kind: ValueKind::Input(i),
                                width: nl.inputs[i].width,
                                signed: nl.inputs[i].signed,
                                four_state: nl.inputs[i].four_state,
                                name: Some(nl.inputs[i].name.clone()),
                                loc: svlang::Loc::default(),
                            });
                            id
                        });
                    ClockSpec {
                        signal: sig,
                        edge: Edge::Posedge,
                    }
                })
        })
        .ok_or_else(|| {
            "verify_initial_checks: design has no clock or primary input to step time-0 indicator"
                .to_string()
        })?;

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
        clock: Some(primary_clock),
        async_reset: None,
        latch_enable: None,
        init: Some(svlang::CVal::new(1, false, 1)),
        next: zero_id,
        out: t0_out,
        loc: svlang::Loc::default(),
    });

    for (scope, full_name, kind, cond_text, loc) in extracted {
        let mut arena = svlang::ExprArena::new();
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
            .lower_external_property_with_trees(comp.trees(), design, &arena, &prop, false)
            .map_err(|ds| {
                format!(
                    "initial check `{full_name}`: {}",
                    ds.into_iter()
                        .map(|d| d.message)
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            })?;
        let Some((_, cond_val)) = pairs.into_iter().find(|(id, _)| *id == e) else {
            return Err(format!(
                "initial check `{full_name}`: expression `{cond_text}` was not lowered"
            ));
        };
        let cur_t0_out = nl.states[st_id.0 as usize].out;
        let cur_clk = nl.states[st_id.0 as usize].clock;
        nl.checks.push(Check {
            kind,
            label: Some(full_name),
            immediate: true,
            enable: cur_t0_out,
            expr: cond_val,
            clock: cur_clk,
            loc,
        });
    }
    Ok(())
}

/// Propagates enclosing procedural `if`/`else` enabling conditions onto concurrent
/// properties and immediate checks inside procedurally instantiated `checker`s
/// (IEEE 1800-2023 §17.3.2).
pub(crate) fn procedural_checker_enables(
    comp: &svlang::Compilation,
    design: &svlang::ElaboratedDesign,
    nl: &mut Netlist,
) -> Result<(), String> {
    use svlang::netlist::{NetOp, ValueId, ValueKind, ValueNode};
    use svlang::{ElabItemKind, NodeId, SyntaxKind};

    fn walk_stmt(
        t: &svlang::Tree,
        node: NodeId,
        conds: &mut Vec<String>,
        out: &mut Vec<(String, String)>,
    ) {
        match t.kind(node) {
            SyntaxKind::IfStmt => {
                let kids: Vec<NodeId> = t
                    .children(node)
                    .filter(|&c| {
                        !matches!(t.kind(c), SyntaxKind::Attribute | SyntaxKind::StmtLabel)
                    })
                    .collect();
                if kids.len() >= 2 {
                    let cond_txt = t.bare_text(kids[0]).trim().to_string();
                    if !cond_txt.is_empty() {
                        conds.push(format!("({cond_txt})"));
                        walk_stmt(t, kids[1], conds, out);
                        conds.pop();
                        if let Some(&else_n) = kids.get(2) {
                            conds.push(format!("!({cond_txt})"));
                            walk_stmt(t, else_n, conds, out);
                            conds.pop();
                        }
                        return;
                    }
                }
            }
            SyntaxKind::Instantiation => {
                if !conds.is_empty() {
                    let expr = conds.join(" && ");
                    for inst_n in t
                        .children(node)
                        .filter(|&c| t.kind(c) == SyntaxKind::Instance)
                    {
                        if let Some(nm_n) = t.child(inst_n, SyntaxKind::Name) {
                            let raw_owned = t.bare_text(nm_n);
                            let raw = raw_owned.trim();
                            let name = raw.strip_prefix('\\').unwrap_or(raw);
                            if !name.is_empty() {
                                out.push((name.to_string(), expr.clone()));
                            }
                        }
                    }
                }
                return;
            }
            _ => {}
        }
        for ch in t.children(node) {
            walk_stmt(t, ch, conds, out);
        }
    }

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
            walk_stmt(t, item.node, &mut conds, &mut found);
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
            .lower_external_property_with_trees(comp.trees(), design, &arena, &prop, false)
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
        let en_1b = if nl.value(raw_val).width == 1 {
            raw_val
        } else {
            let id = ValueId(nl.values.len() as u32);
            let four = nl.value(raw_val).four_state;
            nl.values.push(ValueNode {
                id,
                kind: ValueKind::Op {
                    op: NetOp::RedOr,
                    args: vec![raw_val],
                },
                width: 1,
                signed: false,
                four_state: four,
                name: None,
                loc: svlang::Loc::default(),
            });
            mutated_values = true;
            id
        };

        let prefix = format!("{checker_path}.");
        for (i, pname) in nl.property_names.iter().enumerate() {
            if !pname.starts_with(&prefix) {
                continue;
            }
            if i < nl.property_enables.len() {
                nl.property_enables[i] = match nl.property_enables[i] {
                    None => Some(en_1b),
                    Some(prev) => {
                        let id = ValueId(nl.values.len() as u32);
                        let four = nl.value(prev).four_state || nl.value(en_1b).four_state;
                        nl.values.push(ValueNode {
                            id,
                            kind: ValueKind::Op {
                                op: NetOp::LogAnd,
                                args: vec![prev, en_1b],
                            },
                            width: 1,
                            signed: false,
                            four_state: four,
                            name: None,
                            loc: svlang::Loc::default(),
                        });
                        mutated_values = true;
                        Some(id)
                    }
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
                let id = ValueId(nl.values.len() as u32);
                let four = nl.value(prev).four_state || nl.value(en_1b).four_state;
                nl.values.push(ValueNode {
                    id,
                    kind: ValueKind::Op {
                        op: NetOp::LogAnd,
                        args: vec![prev, en_1b],
                    },
                    width: 1,
                    signed: false,
                    four_state: four,
                    name: None,
                    loc: svlang::Loc::default(),
                });
                nl.checks[ci].enable = id;
                mutated_values = true;
            }
        }
    }
    if mutated_values {
        nl.toposort();
    }
    Ok(())
}
