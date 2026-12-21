//! Tcl commands for SDC 2.1 multi-mode timing constraints (`read_sdc` / `load_sdc`,
//! `set_sdc_mode`, `report_sdc`) and DesignGraph multi-domain overlay ingestion &
//! provenance (`load_overlay`, `report_overlay`).

use crate::session::Session;
use informal_session::overlay::{export_design_graph_overlay, load_design_graph_overlay};
use informal_session::sdc::{apply_sdc_mode_to_session, load_sdc_file};
use informal_tcl::Value;
use std::path::Path;

pub(super) fn read_sdc(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let mut mode: Option<String> = None;
    let mut apply = false;
    let mut file: Option<String> = None;
    let mut after_sep = false;
    let mut i = 1;
    while i < a.len() {
        if !after_sep {
            match a[i].as_str() {
                "--" => {
                    after_sep = true;
                    i += 1;
                    continue;
                }
                "-mode" => {
                    i += 1;
                    mode = Some(
                        a.get(i)
                            .ok_or("read_sdc: -mode requires a mode name (e.g. func, scan, mbist)")?
                            .clone(),
                    );
                    i += 1;
                    continue;
                }
                "-apply" => {
                    apply = true;
                    i += 1;
                    continue;
                }
                other if other.starts_with('-') => {
                    return Err(format!("read_sdc: unknown option `{other}`"));
                }
                _ => {}
            }
        }
        let other = &a[i];
        if file.is_some() {
            return Err(format!("read_sdc: unexpected extra argument `{other}`"));
        }
        file = Some(other.clone());
        i += 1;
    }
    let path = file.ok_or("read_sdc: missing SDC file path")?;
    let parsed = load_sdc_file(s, Path::new(&path), mode.as_deref(), apply)?;
    Ok(Value::Str(format!(
        "loaded SDC mode `{}`: {} clock(s), {} generated clock(s), {} clock group(s), {} io delay(s), {} exception(s), {} case analysis(es)",
        parsed.mode,
        parsed.clocks.len(),
        parsed.generated_clocks.len(),
        parsed.clock_groups.len(),
        parsed.io_delays.len(),
        parsed.exceptions.len(),
        parsed.case_analyses.len(),
    )))
}

pub(super) fn set_sdc_mode(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let mut apply = true;
    let mut mode: Option<String> = None;
    let mut after_sep = false;
    let mut i = 1;
    while i < a.len() {
        if !after_sep {
            match a[i].as_str() {
                "--" => {
                    after_sep = true;
                    i += 1;
                    continue;
                }
                "-no_apply" => {
                    apply = false;
                    i += 1;
                    continue;
                }
                "-apply" => {
                    apply = true;
                    i += 1;
                    continue;
                }
                other if other.starts_with('-') => {
                    return Err(format!("set_sdc_mode: unknown option `{other}`"));
                }
                _ => {}
            }
        }
        let other = &a[i];
        if mode.is_some() {
            return Err(format!("set_sdc_mode: unexpected extra argument `{other}`"));
        }
        mode = Some(other.clone());
        i += 1;
    }
    let Some(m) = mode else {
        return Ok(Value::Str(s.sdc.active_mode.clone()));
    };
    if apply {
        apply_sdc_mode_to_session(s, &m)?;
    } else {
        let norm = m.trim().to_ascii_lowercase();
        if !s.sdc.modes.contains_key(&norm) {
            return Err(format!("set_sdc_mode: unknown SDC mode `{norm}`"));
        }
        s.sdc.active_mode = norm;
    }
    Ok(Value::Str(s.sdc.active_mode.clone()))
}

pub(super) fn report_sdc(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let mut mode: Option<String> = None;
    let mut as_json = false;
    let mut i = 1;
    while i < a.len() {
        match a[i].as_str() {
            "-mode" => {
                i += 1;
                mode = Some(
                    a.get(i)
                        .ok_or("report_sdc: -mode requires a mode name")?
                        .clone(),
                );
            }
            "-json" => as_json = true,
            other => return Err(format!("report_sdc: unknown option `{other}`")),
        }
        i += 1;
    }
    if as_json {
        let val = if let Some(ref m) = mode {
            let norm = m.trim().to_ascii_lowercase();
            let mc = s
                .sdc
                .modes
                .get(&norm)
                .ok_or_else(|| format!("report_sdc: unknown mode `{norm}`"))?;
            serde_json::to_string_pretty(mc).map_err(|e| e.to_string())?
        } else {
            serde_json::to_string_pretty(&s.sdc).map_err(|e| e.to_string())?
        };
        return Ok(Value::Str(val));
    }
    let target = mode
        .map(|m| m.trim().to_ascii_lowercase())
        .unwrap_or_else(|| s.sdc.active_mode.clone());
    let Some(mc) = s.sdc.modes.get(&target) else {
        return Ok(Value::Str(format!(
            "no SDC constraints loaded for mode `{target}`"
        )));
    };
    Ok(Value::Str(format!(
        "SDC mode `{}` (active={}): clocks={}, gen_clocks={}, clock_groups={}, io_delays={}, exceptions={}, case_analyses={}",
        mc.mode,
        s.sdc.active_mode,
        mc.clocks.len(),
        mc.generated_clocks.len(),
        mc.clock_groups.len(),
        mc.io_delays.len(),
        mc.exceptions.len(),
        mc.case_analyses.len(),
    )))
}

pub(super) fn load_overlay(s: &mut Session, a: &[String]) -> Result<Value, String> {
    if a.len() != 2 {
        return Err("load_overlay: usage: load_overlay <design_graph.json>".to_string());
    }
    let snap = load_design_graph_overlay(s, Path::new(&a[1]))?;
    serde_json::to_string_pretty(&snap)
        .map(Value::Str)
        .map_err(|e| e.to_string())
}

pub(super) fn report_overlay(s: &mut Session, a: &[String]) -> Result<Value, String> {
    let mut as_json = false;
    for arg in a.iter().skip(1) {
        match arg.as_str() {
            "-json" => as_json = true,
            other => return Err(format!("report_overlay: unknown option `{other}`")),
        }
    }
    let snap = export_design_graph_overlay(s);
    if as_json {
        return serde_json::to_string_pretty(&snap)
            .map(Value::Str)
            .map_err(|e| e.to_string());
    }
    Ok(Value::Str(format!(
        "DesignGraph `{}` (top={}): {} source(s), {} cross-link(s), {} CSR spec(s), {} UPF domain(s), {} SDC mode(s)",
        snap.schema,
        snap.design_top,
        snap.provenance.sources.len(),
        snap.cross_links.len(),
        snap.domains.csr.len(),
        snap.domains.upf.domains.len(),
        snap.domains.sdc.len(),
    )))
}
