//! Formal setup lint checks (`check_fv_setup`) and human-readable setup reports.

use super::{format_abstractions, ResetSummary, SetupFinding, SetupReport};
use crate::session::{Session, Status};
use std::fmt::Write as _;

/// Audits formal setup completeness (`check_fv_setup`, `report_fv_setup`, `get_reset_info`).
pub fn check_fv_setup(s: &Session) -> SetupReport {
    let configured_clocks: Vec<String> = s.clocks.iter().map(|c| c.signal.clone()).collect();
    let stats = s.elab.as_ref().and_then(|d| d.stats.as_ref());
    let rtl_clocks = stats.map(|st| st.clocks.clone()).unwrap_or_default();
    let rtl_resets = stats.map(|st| st.resets.clone()).unwrap_or_default();
    let total_flops = stats.map_or(0, |st| st.flops);
    let reset_regs: usize = rtl_resets.iter().map(|r| r.registers).sum();
    let resetless_flops = total_flops.saturating_sub(reset_regs);
    let undriven_signals = stats.map_or(0, |st| st.undriven);

    let unsupported_properties: Vec<String> = s
        .elab
        .as_ref()
        .map(|d| {
            d.properties
                .iter()
                .filter_map(|p| {
                    p.unsupported
                        .as_ref()
                        .or(p.error.as_ref())
                        .map(|why| format!("{}: {why}", p.name))
                })
                .collect()
        })
        .unwrap_or_default();

    let mut findings = Vec::new();
    if !s.elaborated {
        findings.push(SetupFinding {
            severity: "warning",
            code: "SETUP-NO-ELAB",
            message: "design has not been elaborated yet (`elaborate` / `read_file`)".into(),
        });
    }
    if total_flops > 0 && configured_clocks.is_empty() {
        findings.push(SetupFinding {
            severity: "warning",
            code: "SETUP-NO-CLOCK",
            message: format!(
                "design has {total_flops} flop(s) (RTL clocks: {}) but no `clock` command was configured",
                rtl_clocks
                    .iter()
                    .map(|c| c.signal.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        });
    }
    if total_flops > 0 && s.reset.is_none() {
        findings.push(SetupFinding {
            severity: "warning",
            code: "SETUP-NO-RESET",
            message:
                "sequential design has no `reset` configured (`reset -none` or `reset <expr>`)"
                    .into(),
        });
    }
    if undriven_signals > 0 {
        findings.push(SetupFinding {
            severity: "info",
            code: "SETUP-UNDRIVEN",
            message: format!(
                "{undriven_signals} internal signal range(s) have no driver and act as free inputs"
            ),
        });
    }
    if resetless_flops > 0 {
        findings.push(SetupFinding {
            severity: "info",
            code: "SETUP-RESETLESS-FLOPS",
            message: format!(
                "{resetless_flops} of {total_flops} flop(s) have no asynchronous reset (may have sync reset or start uninitialized; run `check_xprop` to audit)"
            ),
        });
    }
    if !s.assumed_from_assert.is_empty() {
        findings.push(SetupFinding {
            severity: "info",
            code: "SETUP-ASSUME-FROM-ASSERT",
            message: format!(
                "{} helper assumption(s) promoted via `assume -from_assert`: {} (discharge original assertions independently for sound assume-guarantee)",
                s.assumed_from_assert.len(),
                s.assumed_from_assert.join(", ")
            ),
        });
    }
    if !s.counter_abstractions.is_empty() {
        findings.push(SetupFinding {
            severity: "info",
            code: "SETUP-COUNTER-ABSTRACT",
            message: format!(
                "{} over-approximate counter abstraction(s) active (`proven` is sound; `cex` may use an abstract counter jump)",
                s.counter_abstractions.len()
            ),
        });
    }
    for u in &unsupported_properties {
        findings.push(SetupFinding {
            severity: "warning",
            code: "SETUP-UNSUPPORTED-PROP",
            message: u.clone(),
        });
    }
    for p in &s.props {
        if let Status::Error { message } = &p.status {
            findings.push(SetupFinding {
                severity: "error",
                code: "SETUP-PROP-ERROR",
                message: format!("{}: {message}", p.name),
            });
        }
    }

    let mut black_boxes = s.design.bbox.clone();
    black_boxes.extend(s.design.bbox_instances.iter().cloned());
    let cut_points = s.stopats_of(&s.current_task).to_vec();

    SetupReport {
        elaborated: s.elaborated,
        top: s.design.top.clone(),
        configured_clocks,
        rtl_clocks,
        reset: ResetSummary {
            configured_reset: s.reset.clone(),
            rtl_resets,
            resetless_flops,
        },
        undriven_signals,
        black_boxes,
        cut_points,
        counter_abstractions: s.counter_abstractions.clone(),
        helper_assumptions: s.assumed_from_assert.clone(),
        unsupported_properties,
        findings,
    }
}

/// Formats a [`SetupReport`] into a human-readable setup audit summary.
pub fn format_setup_report(r: &SetupReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "FV setup report (elaborated={}, top={}):",
        r.elaborated,
        r.top.as_deref().unwrap_or("-")
    );
    let _ = writeln!(
        out,
        "  clocks (configured): {}",
        if r.configured_clocks.is_empty() {
            "none".into()
        } else {
            r.configured_clocks.join(", ")
        }
    );
    let _ = writeln!(
        out,
        "  reset  (configured): {} (resetless flops: {})",
        r.reset.configured_reset.as_deref().unwrap_or("none"),
        r.reset.resetless_flops
    );
    let _ = writeln!(out, "  undriven signals   : {}", r.undriven_signals);
    let _ = writeln!(
        out,
        "  black boxes        : {}",
        if r.black_boxes.is_empty() {
            "none".into()
        } else {
            r.black_boxes.join(", ")
        }
    );
    let _ = writeln!(
        out,
        "  cut points         : {}",
        if r.cut_points.is_empty() {
            "none".into()
        } else {
            r.cut_points.join(", ")
        }
    );
    let _ = writeln!(
        out,
        "  abstractions       : {}",
        if r.counter_abstractions.is_empty() {
            "none".into()
        } else {
            format_abstractions(&r.counter_abstractions)
        }
    );
    let _ = writeln!(
        out,
        "  helper assumes     : {}",
        if r.helper_assumptions.is_empty() {
            "none".into()
        } else {
            r.helper_assumptions.join(", ")
        }
    );
    if r.findings.is_empty() {
        let _ = writeln!(out, "  status             : clean (0 findings)");
    } else {
        let _ = writeln!(out, "  findings ({}):", r.findings.len());
        for f in &r.findings {
            let _ = writeln!(out, "    [{}] {}: {}", f.severity, f.code, f.message);
        }
    }
    out
}
