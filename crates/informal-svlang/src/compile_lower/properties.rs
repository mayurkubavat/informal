//! RTL and command-line SVA property compilation, source text extraction,
//! immediate check listing, and synthesized precondition vacuity covers.
//!
//! Concurrent properties that fail `svlang`'s single-clock lowering solely due
//! to inner multi-clock operators are handed off to [`crate::sva_multiclk`].

use crate::types::RtlProperty;
use svlang::netlist::{Netlist, PropertyOptions, PropertyOutcome};
use svlang::semantic::PropKind;

/// How properties are compiled: the cycles in reset whose attempts are left
/// out, for every clock and for one clock and edge.
pub(crate) fn property_options(
    skip_cycles: u32,
    clock_skips: &[(String, bool, u32)],
    preconditions: bool,
    witnesses: bool,
) -> PropertyOptions {
    let mut opts = PropertyOptions::default();
    opts.precondition_covers = preconditions;
    opts.witness_covers = witnesses;
    opts.skip_cycles = skip_cycles;
    opts.skip_by_clock = clock_skips
        .iter()
        .map(|(input, posedge, ticks)| svlang::netlist::ClockSkip {
            input: input.clone(),
            posedge: *posedge,
            ticks: *ticks,
        })
        .collect();
    opts
}

fn antecedent_cover_expr(expr: &svlang::PropExpr) -> Option<svlang::PropExpr> {
    match expr {
        svlang::PropExpr::OverlappedImplication { lhs, .. }
        | svlang::PropExpr::NonOverlappedImplication { lhs, .. } => {
            Some(svlang::PropExpr::Seq(lhs.clone()))
        }
        svlang::PropExpr::AcceptOn {
            sync,
            reject,
            cond,
            prop,
        } => {
            if let Some(inner_cov) = antecedent_cover_expr(prop) {
                Some(svlang::PropExpr::AcceptOn {
                    sync: *sync,
                    reject: true,
                    cond: *cond,
                    prop: Box::new(inner_cov),
                })
            } else if !*reject {
                // IEEE 1800-2023 §16.14.8: an `accept_on`/`sync_accept_on` property is vacuous
                // when its abort condition always holds before any attempt can be checked.
                Some(svlang::PropExpr::Not(Box::new(svlang::PropExpr::Seq(
                    svlang::SeqExpr::Bool(*cond),
                ))))
            } else {
                None
            }
        }
        svlang::PropExpr::Implies(lhs, _) => match lhs.as_ref() {
            svlang::PropExpr::Seq(s) | svlang::PropExpr::Weak(s) | svlang::PropExpr::Strong(s) => {
                Some(svlang::PropExpr::Seq(s.clone()))
            }
            _ => None,
        },
        svlang::PropExpr::IfElse {
            cond,
            else_prop: None,
            ..
        } => Some(svlang::PropExpr::Seq(svlang::SeqExpr::Bool(*cond))),
        svlang::PropExpr::Clocked { clock, prop } => Some(svlang::PropExpr::Clocked {
            clock: clock.clone(),
            prop: Box::new(antecedent_cover_expr(prop)?),
        }),
        _ => None,
    }
}

/// Synthesize a `cover property` over the antecedent sequence of an implication
/// assertion (`lhs |-> rhs` or `lhs |=> rhs`), preserving its clock and
/// `disable iff`. Used when `svlang`'s built-in `related_cover` omits
/// `<name>:precondition` (e.g. liveness `s_eventually` / `until` consequents).
fn precondition_cover_of(p: &svlang::BoundProperty) -> Option<svlang::BoundProperty> {
    if p.kind != PropKind::Assert {
        return None;
    }
    let expr = antecedent_cover_expr(&p.expr)?;
    let mut cov = p.clone();
    cov.kind = PropKind::Cover;
    cov.expr = expr;
    Some(cov)
}

/// Synthesize missing `<name>:precondition` covers for compiled RTL assertions
/// whose implication antecedents were not already emitted by `svlang`.
pub(super) fn synthesize_missing_rtl_preconditions(
    comp: &svlang::Compilation,
    design: &svlang::ElaboratedDesign,
    nl: &mut Netlist,
    properties: &[RtlProperty],
    skip_cycles: u32,
    clock_skips: &[(String, bool, u32)],
) {
    let existing: std::collections::HashSet<String> =
        nl.checks.iter().filter_map(|c| c.label.clone()).collect();
    let rtl_missing: Vec<(String, svlang::BoundProperty)> = nl
        .properties
        .iter()
        .zip(&nl.property_names)
        .zip(properties)
        .filter_map(|((p, name), listed)| {
            if listed.unsupported.is_some() || listed.error.is_some() {
                return None;
            }
            let pre = format!("{name}:precondition");
            if existing.contains(&pre) {
                return None;
            }
            Some((pre, precondition_cover_of(p)?))
        })
        .collect();
    if !rtl_missing.is_empty() {
        let rtl_arena = nl.sva_arena.clone();
        let ext: Vec<svlang::netlist::ExternalProperty<'_>> = rtl_missing
            .iter()
            .map(|(pre, prop)| svlang::netlist::ExternalProperty {
                arena: &rtl_arena,
                property: prop,
                name: pre.clone(),
            })
            .collect();
        let cov_opts = property_options(skip_cycles, clock_skips, false, false);
        let _ = nl.compile_external_properties_with_trees(comp.trees(), design, &ext, &cov_opts);
    }
}

/// Bind the properties given by command in the top module's scope and
/// compile them into checks named as asked. Each comes back under its name,
/// with why not when it does not bind or uses an operator svlang does not
/// compile yet.
pub(super) fn command_properties(
    comp: &svlang::Compilation,
    design: &svlang::ElaboratedDesign,
    nl: &mut Netlist,
    clocks: &[(String, u32, u32)],
    properties: &[(String, String)],
    opts: &PropertyOptions,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<RtlProperty>, String> {
    if properties.is_empty() {
        return Ok(Vec::new());
    }
    let cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst));
    let top = nl.top.clone();
    let mut arenas = Vec::new();
    let mut bound = Vec::new();
    for (_, text) in properties {
        if cancelled() {
            return Err("cancelled".into());
        }
        let mut arena = svlang::ExprArena::new();
        bound.push(
            comp.bind_property_in_scope(design, &top, text, &mut arena)
                .map_err(|ds| {
                    ds.iter()
                        .map(|d| d.message.clone())
                        .collect::<Vec<_>>()
                        .join("; ")
                }),
        );
        arenas.push(arena);
    }
    if cancelled() {
        return Err("cancelled".into());
    }
    let external: Vec<svlang::netlist::ExternalProperty<'_>> = properties
        .iter()
        .zip(arenas.iter().zip(&bound))
        .filter_map(|((name, _), (arena, property))| {
            Some(svlang::netlist::ExternalProperty {
                arena,
                property: property.as_ref().ok()?,
                name: name.clone(),
            })
        })
        .collect();
    let mut compiled_vec =
        nl.compile_external_properties_with_trees(comp.trees(), design, &external, opts);
    // Fallback multi-clock lowering for command properties rejected solely for inner clocks.
    {
        let mut comp_idx = 0usize;
        for (pi, ((name, _), (arena, b))) in
            properties.iter().zip(arenas.iter().zip(&bound)).enumerate()
        {
            let Ok(prop) = b else { continue };
            let slot = &mut compiled_vec[comp_idx];
            comp_idx += 1;
            let needs_mc = matches!(slot, Err(why) if why.contains("its own clock"));
            if !needs_mc {
                continue;
            }
            if let Ok(pairs) =
                nl.lower_external_property_with_trees(comp.trees(), design, arena, prop, false)
            {
                let max_id = pairs.iter().map(|(e, _)| e.0 as usize).max().unwrap_or(0);
                let mut leaves = vec![None; max_id + 1];
                for (e, v) in pairs {
                    leaves[e.0 as usize] = Some(v);
                }
                let job = crate::sva_multiclk::MulticlockJob {
                    prop,
                    name,
                    proc_en: None,
                    leaves: &leaves,
                    clocks,
                    opts,
                    uid: 10_000 + pi,
                };
                if let Ok(check_idx) = crate::sva_multiclk::compile_external_multiclock(nl, &job) {
                    *slot = Ok(svlang::netlist::Compiled::Check(check_idx));
                }
            }
        }
    }
    if opts.precondition_covers {
        let existing: std::collections::HashSet<String> =
            nl.checks.iter().filter_map(|c| c.label.clone()).collect();
        let mut cmd_missing: Vec<(&svlang::ExprArena, svlang::BoundProperty, String)> = Vec::new();
        let mut comp_iter = compiled_vec.iter();
        for ((name, _), (arena, b)) in properties.iter().zip(arenas.iter().zip(&bound)) {
            let Ok(p) = b else { continue };
            let Some(Ok(_)) = comp_iter.next() else {
                continue;
            };
            let pre = format!("{name}:precondition");
            if existing.contains(&pre) {
                continue;
            }
            if let Some(cov) = precondition_cover_of(p) {
                cmd_missing.push((arena, cov, pre));
            }
        }
        if !cmd_missing.is_empty() {
            let ext: Vec<svlang::netlist::ExternalProperty<'_>> = cmd_missing
                .iter()
                .map(|(arena, prop, pre)| svlang::netlist::ExternalProperty {
                    arena,
                    property: prop,
                    name: pre.clone(),
                })
                .collect();
            let mut cov_opts = PropertyOptions::default();
            cov_opts.skip_cycles = opts.skip_cycles;
            cov_opts.skip_by_clock = opts.skip_by_clock.clone();
            let _ =
                nl.compile_external_properties_with_trees(comp.trees(), design, &ext, &cov_opts);
        }
    }
    let mut compiled = compiled_vec.into_iter();
    let out = properties
        .iter()
        .zip(&bound)
        .map(|((name, _), b)| {
            let (kind, made, error) = match b {
                Err(e) => ("assert", None, Some(e.clone())),
                Ok(p) => (
                    match p.kind {
                        PropKind::Assert => "assert",
                        PropKind::Assume | PropKind::Restrict => "assume",
                        PropKind::Cover => "cover",
                    },
                    compiled.next(),
                    None,
                ),
            };
            use svlang::netlist::Compiled;
            let liveness = matches!(
                made,
                Some(Ok(Compiled::Liveness(_) | Compiled::CheckAndLiveness(..)))
            );
            let unsupported = made.and_then(Result::err);
            RtlProperty {
                name: name.clone(),
                kind: kind.into(),
                unsupported,
                error,
                liveness,
                text: None,
                file: None,
                line: None,
                span: None,
                macro_call: None,
            }
        })
        .collect::<Vec<_>>();
    Ok(out)
}

/// The property specification that starts at `line` and `column` (both from
/// 1, the column in bytes) of `source`: what stands between the parentheses
/// after `property` (or `sequence`, for `cover sequence`), with runs of
/// white space made one space. `None` when the text there does not look
/// like a concurrent assertion.
fn property_text(source: &str, line: u32, column: u32) -> Option<String> {
    let start: usize = source
        .split_inclusive('\n')
        .take(line.checked_sub(1)? as usize)
        .map(str::len)
        .sum::<usize>()
        + column.checked_sub(1)? as usize;
    let rest = source.get(start..)?;
    // The statement ends at its semicolon; the keyword comes before that.
    let end = rest.find(';').unwrap_or(rest.len());
    let keyword = ["property", "sequence"]
        .iter()
        .filter_map(|k| rest[..end].find(k).map(|i| i + k.len()))
        .min()?;
    let open = keyword + rest[keyword..].find('(')?;
    if !rest[keyword..open].trim().is_empty() {
        return None;
    }
    let mut depth = 0usize;
    for (i, c) in rest[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    let inner = &rest[open + 1..open + i];
                    let one_line = inner.split_whitespace().collect::<Vec<_>>().join(" ");
                    return (!one_line.is_empty()).then_some(one_line);
                }
            }
            _ => {}
        }
    }
    None
}

/// The checked expression of an immediate assertion, cover or severity task
/// starting at `line` and `column` (both from 1, the column in bytes) of
/// `source`, collapsed onto one line.
fn immediate_text(source: &str, line: u32, column: u32) -> Option<String> {
    let start: usize = source
        .split_inclusive('\n')
        .take(line.checked_sub(1)? as usize)
        .map(str::len)
        .sum::<usize>()
        + column.checked_sub(1)? as usize;
    let rest = source.get(start..)?;
    let end = rest.find(';').unwrap_or(rest.len());
    let stmt = &rest[..end];
    if let Some(kw) = ["assert", "assume", "cover"]
        .iter()
        .filter_map(|k| stmt.find(k).map(|i| i + k.len()))
        .min()
    {
        let open = kw + stmt[kw..].find('(')?;
        let between = stmt[kw..open].trim();
        if !between.is_empty() && between != "#0" && between != "final" {
            return None;
        }
        let mut depth = 0usize;
        for (i, c) in stmt[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        let inner = &stmt[open + 1..open + i];
                        let one_line = inner.split_whitespace().collect::<Vec<_>>().join(" ");
                        return (!one_line.is_empty()).then_some(one_line);
                    }
                }
                _ => {}
            }
        }
        return None;
    }
    if stmt.trim_start().starts_with("$error") || stmt.trim_start().starts_with("$fatal") {
        let one_line = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
        return (!one_line.is_empty()).then_some(one_line);
    }
    None
}

fn cached_source<'a>(
    sources: &'a mut std::collections::HashMap<u32, Option<String>>,
    files: &[String],
    file_idx: u32,
) -> Option<&'a str> {
    sources
        .entry(file_idx)
        .or_insert_with(|| {
            let path = files.get(file_idx as usize)?;
            std::fs::read_to_string(path).ok()
        })
        .as_deref()
}

/// Compile all concurrent RTL properties in `nl`, falling back to multi-clock
/// lowering when required, and annotate each entry with source spans and macro
/// attribution.
pub(crate) fn rtl_properties(
    trees: &[svlang::Tree],
    nl: &mut Netlist,
    clocks: &[(String, u32, u32)],
    opts: &PropertyOptions,
) -> Vec<RtlProperty> {
    let mut outcomes = nl.compile_properties(opts);
    crate::sva_multiclk::compile_multiclock_properties(nl, clocks, opts, &mut outcomes);
    // The source files the properties stand in, read once each.
    let mut sources: std::collections::HashMap<u32, Option<String>> = Default::default();
    nl.properties
        .iter()
        .zip(&nl.property_names)
        .zip(outcomes)
        .map(|((p, name), outcome)| {
            let file = nl
                .files
                .get(p.loc.file as usize)
                .filter(|f| !f.is_empty())
                .cloned();
            let line = (p.loc.line > 0).then_some(p.loc.line);
            let macro_call = crate::macro_attr::resolve_loc_macro_call(
                trees,
                &nl.files,
                p.loc,
                name.rsplit('.').next(),
            );
            let src = cached_source(&mut sources, &nl.files, p.loc.file);
            let text = if p.loc.expansion.is_some() {
                macro_call.as_ref().and_then(|mc| mc.call_text.clone())
            } else {
                src.and_then(|s| property_text(s, p.loc.line, p.loc.column))
            };
            let span = file.as_deref().zip(src).and_then(|(f, s)| {
                crate::macro_attr::statement_span_in_source(f, s, p.loc.line, p.loc.column)
            });
            RtlProperty {
                text,
                liveness: matches!(outcome, PropertyOutcome::Liveness { .. }),
                name: name.clone(),
                kind: match p.kind {
                    PropKind::Assert => "assert",
                    PropKind::Assume | PropKind::Restrict => "assume",
                    PropKind::Cover => "cover",
                }
                .into(),
                unsupported: match outcome {
                    PropertyOutcome::Compiled { .. } | PropertyOutcome::Liveness { .. } => None,
                    PropertyOutcome::Unsupported(why) => Some(why),
                },
                error: None,
                file,
                line,
                span,
                macro_call,
            }
        })
        .collect()
}

/// Adds the immediate assertions, assumptions and covers of `nl` to `listed`
/// under their unique full hierarchical names
/// (`<inst>.[<scope>.]<label_or__kind_n>`). Related vacuity/witness covers
/// (`<name>:precondition`, `<name>:witness`) are skipped.
pub(crate) fn immediate_checks(
    trees: &[svlang::Tree],
    nl: &Netlist,
    listed: &mut Vec<RtlProperty>,
) {
    use svlang::netlist::CheckKind;
    let mut sources: std::collections::HashMap<u32, Option<String>> = Default::default();
    for c in &nl.checks {
        if !c.immediate {
            continue;
        }
        let Some(name) = c.label.as_deref().filter(|l| !l.contains(':')) else {
            continue;
        };
        let file = nl
            .files
            .get(c.loc.file as usize)
            .filter(|f| !f.is_empty())
            .cloned();
        let line = (c.loc.line > 0).then_some(c.loc.line);
        let macro_call = crate::macro_attr::resolve_loc_macro_call(
            trees,
            &nl.files,
            c.loc,
            name.rsplit('.').next(),
        );
        let src = cached_source(&mut sources, &nl.files, c.loc.file);
        let text = if c.loc.expansion.is_some() {
            macro_call.as_ref().and_then(|mc| mc.call_text.clone())
        } else {
            src.and_then(|s| immediate_text(s, c.loc.line, c.loc.column))
        };
        let span = file.as_deref().zip(src).and_then(|(f, s)| {
            crate::macro_attr::statement_span_in_source(f, s, c.loc.line, c.loc.column)
        });
        listed.push(RtlProperty {
            name: name.to_string(),
            kind: match c.kind {
                CheckKind::Assert => "assert",
                CheckKind::Assume => "assume",
                CheckKind::Cover => "cover",
            }
            .into(),
            unsupported: None,
            error: None,
            liveness: false,
            text,
            file,
            line,
            span,
            macro_call,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{immediate_text, property_text};

    #[test]
    fn the_text_of_an_immediate_check_is_extracted() {
        let src = "module m;\n  a_x: assert (a &&\n    b);\n  assert #0 (c == d);\n  assert final (e);\n  cover (f || g);\n  $error(\"bad\");\nendmodule\n";
        assert_eq!(immediate_text(src, 2, 3).as_deref(), Some("a && b"));
        assert_eq!(immediate_text(src, 4, 3).as_deref(), Some("c == d"));
        assert_eq!(immediate_text(src, 5, 3).as_deref(), Some("e"));
        assert_eq!(immediate_text(src, 6, 3).as_deref(), Some("f || g"));
        assert_eq!(
            immediate_text(src, 7, 3).as_deref(),
            Some("$error(\"bad\")")
        );
    }

    #[test]
    fn the_text_of_a_property_is_what_its_parentheses_hold() {
        let src = "module m;\n  a_x: assert property (@(posedge clk) disable iff (rst)\n      req |-> ##[1:3] (gnt && !err));\n  cover sequence (a ##1 b);\n  assign y = f(x);\nendmodule\n";
        assert_eq!(
            property_text(src, 2, 3).as_deref(),
            Some("@(posedge clk) disable iff (rst) req |-> ##[1:3] (gnt && !err)")
        );
        // From the keyword itself, as well as from the label.
        assert_eq!(
            property_text(src, 2, 8).as_deref().map(|t| t.len()),
            Some(62)
        );
        assert_eq!(property_text(src, 4, 3).as_deref(), Some("a ##1 b"));
        // Not an assertion, or no such place.
        assert_eq!(property_text(src, 5, 3), None);
        assert_eq!(property_text(src, 40, 1), None);
        assert_eq!(property_text(src, 0, 0), None);
    }
}
