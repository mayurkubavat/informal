//! Formatting helpers for `why_cex` bit-vector values and human-readable reports.

use super::WhyCexReport;

pub(super) fn format_bv(bits: &[Option<bool>]) -> String {
    if bits.is_empty() {
        return "1'b0".into();
    }
    if bits.len() == 1 {
        return match bits[0] {
            Some(true) => "1'b1".into(),
            Some(false) => "1'b0".into(),
            None => "1'bx".into(),
        };
    }
    if bits.len() <= 64 && bits.iter().all(Option::is_some) {
        let mut v = 0u64;
        for (i, b) in bits.iter().enumerate() {
            if *b == Some(true) {
                v |= 1u64 << i;
            }
        }
        let nibbles = bits.len().div_ceil(4);
        return format!("{}'h{:0width$x}", bits.len(), v, width = nibbles);
    }
    let mut s = format!("{}'b", bits.len());
    for b in bits.iter().rev() {
        s.push(match b {
            Some(true) => '1',
            Some(false) => '0',
            None => 'x',
        });
    }
    s
}

/// Formats a [`WhyCexReport`] as a concise multi-line timeline for CLI or log output.
pub fn format_text(r: &WhyCexReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "why_cex '{}' ({}, failure at frame {}/{}, active slice {}/{} static COI signals):",
        r.property,
        r.status,
        r.failure_frame,
        r.total_frames.saturating_sub(1),
        r.active_slice_signals,
        r.static_cone_signals,
    );
    if let Some(mc) = &r.macro_call {
        let _ = writeln!(
            out,
            "  macro call site: `{} at {}:{}:{}",
            mc.macro_name, mc.file, mc.line, mc.column
        );
    }
    for ev in &r.events {
        let macro_note = ev.macro_call.as_ref().map_or_else(String::new, |mc| {
            format!(" [macro `{} at {}:{}]", mc.macro_name, mc.file, mc.line)
        });
        match &ev.prev_value {
            Some(prev) => {
                let _ = writeln!(
                    out,
                    "  @{:<3} {:<8} {:<28} {} -> {} ({}){}",
                    ev.frame, ev.kind, ev.signal, prev, ev.value, ev.reason, macro_note
                );
            }
            None => {
                let _ = writeln!(
                    out,
                    "  @{:<3} {:<8} {:<28} = {} ({}){}",
                    ev.frame, ev.kind, ev.signal, ev.value, ev.reason, macro_note
                );
            }
        }
    }
    out
}
