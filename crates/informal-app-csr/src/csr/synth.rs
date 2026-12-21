//! RTL signal resolution, formal SVA property synthesis, and reporting for `check_csr`.

use super::parsers::{parse_csv_csr, parse_hjson_csr, parse_sv_ral_csr};
use super::{CsrBusConfig, CsrFieldSpec, CsrRegSpec};
use crate::conn::ensure_conn_task;
use crate::session::{Kind, Session, SourceLoc};
use std::fmt::Write as _;
use std::path::Path;

fn find_signal<'a>(signals: &'a [(String, u64)], candidates: &[String]) -> Option<(&'a str, u64)> {
    for cand in candidates {
        if let Some((p, w)) = signals.iter().find(|(p, _)| p == cand) {
            return Some((p.as_str(), *w));
        }
    }
    // Case-insensitive match fallback (OpenTitan uppercase HJSON names vs lowercase RTL).
    for cand in candidates {
        if let Some((p, w)) = signals.iter().find(|(p, _)| p.eq_ignore_ascii_case(cand)) {
            return Some((p.as_str(), *w));
        }
    }
    None
}

fn resolve_rtl_field(
    signals: &[(String, u64)],
    prefix: &str,
    reg: &CsrRegSpec,
    fld: &CsrFieldSpec,
) -> Option<String> {
    if let Some(ref explicit) = fld.rtl_path {
        return Some(explicit.clone());
    }
    let rn = reg.name.to_ascii_lowercase();
    let fnm = fld.name.to_ascii_lowercase();
    let direct_cands = if rn == fnm {
        vec![
            format!("{prefix}{rn}_q"),
            format!("{prefix}{rn}"),
            format!("{prefix}reg_{rn}_q"),
            format!("{prefix}reg_{rn}"),
        ]
    } else {
        vec![
            format!("{prefix}{rn}_{fnm}_q"),
            format!("{prefix}{rn}_{fnm}"),
            format!("{prefix}{fnm}_q"),
            format!("{prefix}{fnm}"),
        ]
    };
    if let Some((sig, sig_w)) = find_signal(signals, &direct_cands) {
        if sig_w == u64::from(fld.width) {
            return Some(sig.to_string());
        }
        if sig_w >= u64::from(fld.lsb + fld.width) {
            return Some(if fld.width == 1 {
                format!("{sig}[{}]", fld.lsb)
            } else {
                format!("{sig}[{}:{}]", fld.lsb + fld.width - 1, fld.lsb)
            });
        }
    }
    // Packed whole-register signal fallback (`ctrl_q[hi:lo]`).
    let reg_cands = vec![
        format!("{prefix}{rn}_q"),
        format!("{prefix}{rn}"),
        format!("{prefix}reg_{rn}_q"),
        format!("{prefix}reg_{rn}"),
    ];
    if let Some((sig, sig_w)) = find_signal(signals, &reg_cands) {
        if sig_w == u64::from(fld.width) && fld.lsb == 0 {
            return Some(sig.to_string());
        }
        if sig_w >= u64::from(fld.lsb + fld.width) {
            return Some(if fld.width == 1 {
                format!("{sig}[{}]", fld.lsb)
            } else {
                format!("{sig}[{}:{}]", fld.lsb + fld.width - 1, fld.lsb)
            });
        }
    }
    None
}

fn resolve_regwen(
    signals: &[(String, u64)],
    prefix: &str,
    all_regs: &[CsrRegSpec],
    regwen_name: &str,
) -> Option<String> {
    if let Some(rw_reg) = all_regs
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(regwen_name))
    {
        if let Some(f0) = rw_reg.fields.first() {
            if let Some(resolved) = resolve_rtl_field(signals, prefix, rw_reg, f0) {
                return Some(resolved);
            }
        }
    }
    let low = regwen_name.to_ascii_lowercase();
    let cands = vec![
        regwen_name.to_string(),
        format!("{prefix}{low}_q"),
        format!("{prefix}{low}"),
    ];
    find_signal(signals, &cands).map(|(s, _)| s.to_string())
}

/// Loads a CSR spec file (`.hjson`, `.json`, `.csv`, `.rdl`, `.xml`, or `.sv` UVM RAL) into
/// `task`, synthesizing formal reset, read-back, access-policy, `regwen` lock, and non-aliasing
/// SVA properties.
pub fn load_csr_into_session(
    s: &mut Session,
    path: &Path,
    task: &str,
    bus: &CsrBusConfig,
) -> Result<Vec<String>, String> {
    if !s.elaborated && !s.dry_run {
        s.elaborate(None).map_err(|e| format!("check_csr: {e:#}"))?;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let specs = match ext.as_str() {
        "sv" | "svh" => parse_sv_ral_csr(path)?,
        "csv" => {
            let txt = std::fs::read_to_string(path)
                .map_err(|e| format!("check_csr: {}: {e}", path.display()))?;
            parse_csv_csr(&txt)?
        }
        "rdl" => {
            let txt = std::fs::read_to_string(path)
                .map_err(|e| format!("check_csr: {}: {e}", path.display()))?;
            crate::rdl::parse_rdl_csr(&txt)?
        }
        "xml" => {
            let txt = std::fs::read_to_string(path)
                .map_err(|e| format!("check_csr: {}: {e}", path.display()))?;
            crate::ipxact::parse_ipxact_csr(&txt)?
        }
        _ => {
            let txt = std::fs::read_to_string(path)
                .map_err(|e| format!("check_csr: {}: {e}", path.display()))?;
            parse_hjson_csr(&txt)?
        }
    };
    if specs.is_empty() {
        return Err(format!(
            "check_csr: no registers found in {}",
            path.display()
        ));
    }

    // Record CSR specification metadata for DesignGraph overlay provenance (OVL-01).
    let canon_spec = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string();
    let fmt = match ext.as_str() {
        "rdl" => "systemrdl",
        "xml" => "ipxact",
        "csv" => "csv",
        "sv" | "svh" => "uvm_ral",
        _ => "hjson",
    };
    s.overlay.csr_records.retain(|r| r.spec_path != canon_spec);
    s.overlay
        .csr_records
        .push(informal_session::overlay::CsrOverlayRecord {
            spec_path: canon_spec,
            format: fmt.to_string(),
            registers: specs
                .iter()
                .map(|r| informal_session::overlay::CsrOverlayReg {
                    name: r.name.clone(),
                    offset: r.offset,
                    reg_width: r.reg_width,
                    fields: r.fields.iter().map(|f| f.name.clone()).collect(),
                })
                .collect(),
        });

    let top = s.design.top.clone().unwrap_or_default();
    let top_prefix = format!("{top}.");
    let rel_signals: Vec<(String, u64)> = s
        .elab
        .as_ref()
        .map(|d| {
            d.signals
                .iter()
                .filter(|sig| !sig.constant)
                .filter_map(|sig| {
                    sig.path
                        .strip_prefix(&top_prefix)
                        .map(|rel| (rel.to_string(), sig.width))
                })
                .collect()
        })
        .unwrap_or_default();

    let pick_bus = |explicit: &Option<String>, defaults: &[&str]| -> Option<(String, u64)> {
        if let Some(ex) = explicit {
            let w = rel_signals
                .iter()
                .find(|(n, _)| n == ex)
                .map_or(32, |(_, w)| *w);
            return Some((ex.clone(), w));
        }
        let cands: Vec<String> = defaults.iter().map(|s| (*s).to_string()).collect();
        find_signal(&rel_signals, &cands).map(|(p, w)| (p.to_string(), w))
    };

    let (addr_sig, addr_w) = pick_bus(
        &bus.addr,
        &["addr", "reg_addr", "csr_addr", "paddr", "a_address"],
    )
    .ok_or("check_csr: could not auto-detect CSR address bus; pass `-addr <sig>`")?;
    let wdata_sig = pick_bus(
        &bus.wdata,
        &["wdata", "reg_wdata", "csr_wdata", "pwdata", "a_data"],
    )
    .map(|(n, _)| n);
    let rdata_sig = pick_bus(
        &bus.rdata,
        &["rdata", "reg_rdata", "csr_rdata", "prdata", "d_data"],
    )
    .map(|(n, _)| n);
    let we_expr = bus
        .we
        .clone()
        .or_else(|| pick_bus(&None, &["we", "reg_we", "csr_we", "wr_en"]).map(|(n, _)| n));
    let re_expr = bus
        .re
        .clone()
        .or_else(|| pick_bus(&None, &["re", "reg_re", "csr_re", "rd_en"]).map(|(n, _)| n));

    let task = ensure_conn_task(s, task)?;
    let reset_cond = s.reset.clone();
    let spec_file = path.to_string_lossy().into_owned();
    let mut added = Vec::new();

    for reg in &specs {
        let addr_lit = format!("{addr_w}'d{}", reg.offset);
        let regwen_resolved = reg
            .regwen
            .as_deref()
            .and_then(|rw| resolve_regwen(&rel_signals, &bus.prefix, &specs, rw));

        for fld in &reg.fields {
            let Some(rtl_fld) = resolve_rtl_field(&rel_signals, &bus.prefix, reg, fld) else {
                return Err(format!(
                    "check_csr: could not map register `{}` field `{}` to an RTL signal in `{top}` (use `-prefix` or `rtl_path`)",
                    reg.name, fld.name
                ));
            };
            let base = if reg.name.eq_ignore_ascii_case(&fld.name) {
                format!("csr_{}", reg.name.to_ascii_lowercase())
            } else {
                format!(
                    "csr_{}_{}",
                    reg.name.to_ascii_lowercase(),
                    fld.name.to_ascii_lowercase()
                )
            };
            let fw = fld.width;
            let hi = fld.lsb + fw - 1;
            let lo = fld.lsb;
            let mask = if fw >= 64 { u64::MAX } else { (1u64 << fw) - 1 };
            let rst_val = fld.reset & mask;

            let mut add_one = |suffix: &str, expr: String| -> Result<(), String> {
                let pname = format!("{base}_{suffix}");
                let qname = s.add_property_in(&task, Kind::Assert, Some(pname), &expr)?;
                if let Some(p) = s.props.iter_mut().find(|p| p.name == qname) {
                    p.source = Some(SourceLoc::new(&spec_file, 1));
                }
                added.push(qname);
                Ok(())
            };

            // 1. Post-reset value check on first cycle leaving reset.
            if fld.has_reset {
                if let Some(ref rst_cond) = reset_cond {
                    add_one(
                        "reset",
                        format!("$fell({rst_cond}) |-> (({rtl_fld}) == {fw}'d{rst_val})"),
                    )?;
                }
            }

            // 2. Read-back check (`WO` reads 0; non-volatile readable fields return `rtl_fld`).
            if !fld.volatile {
                if let (Some(ref rd), Some(ref re)) = (&rdata_sig, &re_expr) {
                    let rslice = if fw == 1 {
                        format!("{rd}[{lo}]")
                    } else {
                        format!("{rd}[{hi}:{lo}]")
                    };
                    let rd_hit = match &we_expr {
                        Some(we) => format!("(({re}) && (({addr_sig}) == {addr_lit}) && !({we}))"),
                        None => format!("(({re}) && (({addr_sig}) == {addr_lit}))"),
                    };
                    let expected_now = if fld.access == "WO" {
                        format!("{fw}'d0")
                    } else {
                        rtl_fld.clone()
                    };
                    let expected_past = if fld.access == "WO" {
                        format!("{fw}'d0")
                    } else {
                        format!("$past({rtl_fld})")
                    };
                    if bus.read_latency == 0 {
                        add_one(
                            "read",
                            format!("{rd_hit} |-> (({rslice}) == ({expected_now}))"),
                        )?;
                    } else {
                        add_one(
                            "read",
                            format!("{rd_hit} |=> (({rslice}) == ({expected_past}))"),
                        )?;
                    }
                }
            }

            // 3. Software write / read-clear access policy + 4. `regwen` lock + 5. Non-aliasing.
            if !fld.volatile {
                if let (Some(ref wd), Some(ref we)) = (&wdata_sig, &we_expr) {
                    let wslice = if fw == 1 {
                        format!("{wd}[{lo}]")
                    } else {
                        format!("{wd}[{hi}:{lo}]")
                    };
                    let wr_hit = format!("(({we}) && (({addr_sig}) == {addr_lit}))");
                    let wr_unlocked = match &regwen_resolved {
                        Some(rw) => format!("({wr_hit} && ({rw}))"),
                        None => wr_hit.clone(),
                    };

                    match fld.access.as_str() {
                        "RW" | "WO" => {
                            add_one(
                                "access",
                                format!("{wr_unlocked} |=> (({rtl_fld}) == $past({wslice}))"),
                            )?;
                        }
                        "RO" => {
                            add_one(
                                "access",
                                format!("{wr_hit} |=> (({rtl_fld}) == $past({rtl_fld}))"),
                            )?;
                        }
                        "W1C" | "RW1C" => {
                            add_one(
                                "access",
                                format!(
                                    "{wr_unlocked} |=> (({rtl_fld}) == ($past({rtl_fld}) & ~$past({wslice})))"
                                ),
                            )?;
                        }
                        "W1S" | "RW1S" => {
                            add_one(
                                "access",
                                format!(
                                    "{wr_unlocked} |=> (({rtl_fld}) == ($past({rtl_fld}) | $past({wslice})))"
                                ),
                            )?;
                        }
                        "W0C" | "RW0C" => {
                            add_one(
                                "access",
                                format!(
                                    "{wr_unlocked} |=> (({rtl_fld}) == ($past({rtl_fld}) & $past({wslice})))"
                                ),
                            )?;
                        }
                        _ => {}
                    }

                    if matches!(
                        fld.access.as_str(),
                        "RW" | "WO" | "W1C" | "RW1C" | "W1S" | "RW1S" | "W0C" | "RW0C"
                    ) {
                        if let Some(ref rw) = regwen_resolved {
                            add_one(
                                "lock",
                                format!(
                                    "({wr_hit} && !({rw})) |=> (({rtl_fld}) == $past({rtl_fld}))"
                                ),
                            )?;
                        }
                    }

                    if fld.access != "RC" {
                        add_one(
                            "no_alias",
                            format!(
                                "(({we}) && (({addr_sig}) != {addr_lit})) |=> (({rtl_fld}) == $past({rtl_fld}))"
                            ),
                        )?;
                    }
                }
                if fld.access == "RC" {
                    if let Some(ref re) = re_expr {
                        let rd_hit = match &we_expr {
                            Some(we) => {
                                format!("(({re}) && (({addr_sig}) == {addr_lit}) && !({we}))")
                            }
                            None => format!("(({re}) && (({addr_sig}) == {addr_lit}))"),
                        };
                        add_one("access", format!("{rd_hit} |=> (({rtl_fld}) == {fw}'d0)"))?;
                    }
                }
            }
        }
    }

    Ok(added)
}

/// Formats a human-readable CSR formal verification summary for `task` in `s`.
pub fn format_csr_report(s: &Session, task: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "CSR formal verification report (task `{task}`):");
    out.push_str(&s.report_of(Some(task)));
    out
}
