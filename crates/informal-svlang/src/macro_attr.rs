//! Macro call-site attribution and `SourceSpan` resolution over `svlang::Tree`
//! preprocessor provenance (`macro_uses`, `Origin`, `call_end_origin`, `args`).

use crate::types::{MacroArgInfo, MacroCallSite, SourceSpan};
use std::path::{Path, PathBuf};

fn canon_path(p: &str) -> PathBuf {
    let path = Path::new(p);
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

fn paths_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let pa = Path::new(a);
    let pb = Path::new(b);
    pa == pb || canon_path(a) == canon_path(b)
}

fn origin_line_col(
    tree: &svlang::Tree,
    origin: svlang::preprocessor::Origin,
) -> (String, u32, u32) {
    let file_idx = origin.file as usize;
    let file = tree
        .files
        .get(file_idx)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let src = tree.sources.get(file_idx).map(|s| &**s).unwrap_or("");
    let off = (origin.offset as usize).min(src.len()) as u32;
    let starts = tree.line_starts(file_idx);
    let line = starts.partition_point(|&s| s <= off) as u32;
    let col = line
        .checked_sub(1)
        .and_then(|idx| starts.get(idx as usize))
        .map_or(1, |&start| off.saturating_sub(start) + 1);
    (file, line.max(1), col.max(1))
}

fn macro_use_to_call_site(
    tree: &svlang::Tree,
    u: &svlang::preprocessor::MacroUse,
) -> MacroCallSite {
    let (file, start_line, start_column) = origin_line_col(tree, u.origin);
    let (end_line, end_column, end_offset) = match u.call_end_origin {
        Some(end_orig) if end_orig.file == u.origin.file => {
            let (_, el, ec) = origin_line_col(tree, end_orig);
            (el, ec, end_orig.offset.max(u.origin.offset))
        }
        _ => (start_line, start_column, u.origin.offset),
    };
    let call_text = tree.sources.get(u.origin.file as usize).and_then(|src| {
        let s = (u.origin.offset as usize).min(src.len());
        let e = (end_offset as usize).min(src.len());
        (e > s).then(|| src[s..e].split_whitespace().collect::<Vec<_>>().join(" "))
    });
    let args = u
        .args
        .iter()
        .map(|arg| {
            let (_, line, column) = origin_line_col(tree, arg.origin);
            MacroArgInfo {
                text: arg.text.to_string(),
                line,
                column,
            }
        })
        .collect();
    MacroCallSite {
        macro_name: u.name.to_string(),
        file: file.clone(),
        line: start_line,
        column: start_column,
        span: SourceSpan {
            file,
            start_line,
            start_column,
            end_line,
            end_column,
            start_offset: u.origin.offset,
            end_offset,
        },
        call_text,
        args,
    }
}

fn matches_hint(u: &svlang::preprocessor::MacroUse, hint: &str) -> bool {
    !hint.is_empty()
        && (u.name.as_ref() == hint
            || u.args.iter().any(|a| {
                a.text
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .any(|w| w == hint)
            }))
}

/// Resolve the top-level macro invocation at `(file, line)` across `trees`.
/// When multiple macro uses share the same line, `hint` (e.g. assertion label
/// or signal leaf name) prefers the invocation naming that symbol.
pub fn resolve_macro_call_at(
    trees: &[svlang::Tree],
    file: &str,
    line: u32,
    hint: Option<&str>,
) -> Option<MacroCallSite> {
    if file.is_empty() || line == 0 {
        return None;
    }
    let mut best: Option<(u8, MacroCallSite)> = None;
    for tree in trees {
        for u in &tree.macro_uses {
            let Some(f) = tree.files.get(u.origin.file as usize) else {
                continue;
            };
            let f_str = f.to_string_lossy();
            if !paths_match(&f_str, file) {
                continue;
            }
            let (_, start_line, _) = origin_line_col(tree, u.origin);
            let end_line = match u.call_end_origin {
                Some(end_orig) if end_orig.file == u.origin.file => {
                    origin_line_col(tree, end_orig).1
                }
                _ => start_line,
            };
            if line < start_line || line > end_line {
                continue;
            }
            let exact_line = start_line == line;
            let hinted = hint.is_some_and(|h| matches_hint(u, h));
            let score = match (exact_line, hinted) {
                (true, true) => 3,
                (true, false) => 2,
                (false, true) => 1,
                (false, false) => 0,
            };
            if best.as_ref().is_none_or(|(s, _)| score > *s) {
                best = Some((score, macro_use_to_call_site(tree, u)));
                if score == 3 {
                    return best.map(|(_, mc)| mc);
                }
            }
        }
    }
    best.map(|(_, mc)| mc)
}

/// Resolve macro call-site attribution from a `svlang::Loc` when `loc.expansion`
/// is present.
pub fn resolve_loc_macro_call(
    trees: &[svlang::Tree],
    files: &[String],
    loc: svlang::Loc,
    hint: Option<&str>,
) -> Option<MacroCallSite> {
    let (exp_file_idx, exp_line) = loc.expansion?;
    let exp_file = files.get(exp_file_idx as usize)?;
    resolve_macro_call_at(trees, exp_file, exp_line, hint)
}

/// List all top-level macro invocations in `file` overlapping `[first_line, last_line]`.
pub fn macro_calls_in_file(
    trees: &[svlang::Tree],
    file: &str,
    first_line: u32,
    last_line: u32,
) -> Vec<MacroCallSite> {
    if file.is_empty() || last_line < first_line {
        return Vec::new();
    }
    let mut out = Vec::new();
    for tree in trees {
        for u in &tree.macro_uses {
            let Some(f) = tree.files.get(u.origin.file as usize) else {
                continue;
            };
            let f_str = f.to_string_lossy();
            if !paths_match(&f_str, file) {
                continue;
            }
            let site = macro_use_to_call_site(tree, u);
            if site.span.end_line >= first_line && site.span.start_line <= last_line {
                out.push(site);
            }
        }
    }
    out.sort_by(|a, b| {
        (a.span.start_offset, a.span.end_offset, &a.macro_name).cmp(&(
            b.span.start_offset,
            b.span.end_offset,
            &b.macro_name,
        ))
    });
    out.dedup_by(|a, b| {
        a.span.start_offset == b.span.start_offset
            && a.span.end_offset == b.span.end_offset
            && a.macro_name == b.macro_name
    });
    out
}

/// Compute a `SourceSpan` for a single SV statement starting at `(line, column)`
/// (1-based) and ending at its terminating `;` (or line end if none).
pub fn statement_span_in_source(
    file: &str,
    source: &str,
    line: u32,
    column: u32,
) -> Option<SourceSpan> {
    if file.is_empty() || line == 0 || column == 0 {
        return None;
    }
    let line_start: usize = source
        .split_inclusive('\n')
        .take(line.checked_sub(1)? as usize)
        .map(str::len)
        .sum();
    let start_offset = line_start + column.checked_sub(1)? as usize;
    if start_offset >= source.len() {
        return None;
    }
    let rest = &source[start_offset..];
    let semi_rel = rest.find(';').map_or(rest.len(), |i| i + 1);
    let end_offset = start_offset + semi_rel;
    let slice = &source[..end_offset];
    let end_line = (slice.bytes().filter(|&b| b == b'\n').count() + 1) as u32;
    let last_nl = slice.rfind('\n').map_or(0, |i| i + 1);
    let end_column = (end_offset - last_nl + 1) as u32;
    Some(SourceSpan {
        file: file.to_string(),
        start_line: line,
        start_column: column,
        end_line,
        end_column,
        start_offset: start_offset as u32,
        end_offset: end_offset as u32,
    })
}

/// Convert a `svlang::SourceSpan` into an [`SourceSpan`] using `files` to resolve
/// `Loc::file`.
pub fn convert_sv_span(files: &[String], span: svlang::SourceSpan) -> Option<SourceSpan> {
    if !span.is_known() {
        return None;
    }
    let file = files
        .get(span.start.file as usize)
        .filter(|f| !f.is_empty())?
        .clone();
    Some(SourceSpan {
        file,
        start_line: span.start.line,
        start_column: span.start.column,
        end_line: if span.end.line > 0 {
            span.end.line
        } else {
            span.start.line
        },
        end_column: if span.end.column > 0 {
            span.end.column
        } else {
            span.start.column
        },
        start_offset: span.start_offset,
        end_offset: span.end_offset,
    })
}
