//! FST hierarchy block parser (scopes, variable declarations, and trace comments).

use super::header::{read_cstr, read_uleb128};
use super::FstSignalMeta;
use crate::fst_write::{
    FST_AT_MISC, FST_HT_ATTRBEGIN, FST_MT_COMMENT, FST_ST_VCD_SCOPE, FST_ST_VCD_UPSCOPE,
};
use anyhow::{bail, Result};

pub(super) struct ParsedHierarchy {
    pub(super) signals: Vec<FstSignalMeta>,
    pub(super) frames_comment: Option<usize>,
    pub(super) steps: bool,
    pub(super) notes: Vec<String>,
}

pub(super) fn parse_hierarchy(raw: &[u8]) -> Result<ParsedHierarchy> {
    let mut off = 0usize;
    let mut scope: Vec<String> = Vec::new();
    let mut signals: Vec<FstSignalMeta> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut frames_comment: Option<usize> = None;
    let mut steps = false;
    let mut next_handle = 0usize;

    while off < raw.len() {
        let tag = raw[off];
        off += 1;
        match tag {
            FST_ST_VCD_SCOPE => {
                if off >= raw.len() {
                    bail!("truncated FST scope");
                }
                let _stype = raw[off];
                off += 1;
                let name = read_cstr(raw, &mut off)?.to_string();
                let _comp = read_cstr(raw, &mut off)?;
                scope.push(name);
            }
            FST_ST_VCD_UPSCOPE => {
                scope.pop();
            }
            FST_HT_ATTRBEGIN => {
                if off + 2 > raw.len() {
                    bail!("truncated FST attr");
                }
                let atype = raw[off];
                let asub = raw[off + 1];
                off += 2;
                let text = read_cstr(raw, &mut off)?;
                let _arg = read_uleb128(raw, &mut off)?;
                if atype == FST_AT_MISC && asub == FST_MT_COMMENT {
                    if let Some(rest) = text.strip_prefix("informal trace of ") {
                        let count = rest.rsplit(": ").next().unwrap_or("");
                        frames_comment = count.split(' ').next().and_then(|n| n.parse().ok());
                        steps = count.ends_with("model steps");
                    } else if !text.is_empty() {
                        notes.push(text.to_string());
                    }
                }
            }
            0xfd => {
                // FST_HT_ATTREND: no payload.
            }
            _ => {
                // Variable declaration (FST_VT_*): dir(1), name\0, len(uleb128), alias(uleb128)
                if off >= raw.len() {
                    bail!("truncated FST var");
                }
                let _dir = raw[off];
                off += 1;
                let raw_name = read_cstr(raw, &mut off)?;
                let width = read_uleb128(raw, &mut off)? as usize;
                let alias = read_uleb128(raw, &mut off)? as usize;
                let handle = if alias == 0 {
                    let h = next_handle;
                    next_handle += 1;
                    h
                } else {
                    alias - 1
                };
                // Strip optional " [N:0]" range suffix added for VCD compatibility.
                let leaf = raw_name.split_once(' ').map_or(raw_name, |(n, _)| n);
                let full_name = if scope.is_empty() {
                    leaf.to_string()
                } else {
                    format!("{}.{leaf}", scope.join("."))
                };
                signals.push(FstSignalMeta {
                    name: full_name,
                    width: width.max(1),
                    handle,
                    clock: signals.is_empty(),
                });
            }
        }
    }
    Ok(ParsedHierarchy {
        signals,
        frames_comment,
        steps,
        notes,
    })
}
