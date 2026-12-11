//! DesignGraph Multi-Domain Overlay Ingestion & Provenance (`OVL-01`).
//!
//! Unifies RTL, CSR/SystemRDL/IP-XACT, UPF power-intent, and multi-mode SDC
//! timing/clock overlays under one canonical JSON schema (`design_graph/1`),
//! tracking per-artifact SHA-256 provenance and synthesizing verified cross-domain
//! links (RTL signal <-> UPF domain, RTL port <-> SDC clock/mode, RTL reg <-> CSR field).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::sdc::{load_sdc_file, SdcModeConstraints};
use crate::session::Session;

pub const DESIGN_GRAPH_SCHEMA: &str = "design_graph/1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceSource {
    pub domain: String,
    pub path: String,
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayProvenance {
    pub sources: Vec<ProvenanceSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingested_from: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtlOverlaySummary {
    pub top: String,
    pub instances: Vec<String>,
    pub signal_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsrOverlayRecord {
    pub spec_path: String,
    pub format: String,
    pub registers: Vec<CsrOverlayReg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsrOverlayReg {
    pub name: String,
    pub offset: u64,
    pub reg_width: u32,
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpfOverlaySummary {
    pub files: Vec<String>,
    pub domains: Vec<String>,
    pub switches: Vec<String>,
    pub sim_corruption_controls: usize,
    pub inrush_limits: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlayDomains {
    #[serde(default)]
    pub rtl: RtlOverlaySummary,
    #[serde(default)]
    pub csr: Vec<CsrOverlayRecord>,
    #[serde(default)]
    pub upf: UpfOverlaySummary,
    #[serde(default)]
    pub sdc: BTreeMap<String, SdcModeConstraints>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayCrossLink {
    pub src_domain: String,
    pub src_id: String,
    pub dst_domain: String,
    pub dst_id: String,
    pub relation: String,
    pub provenance_source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignGraphOverlay {
    pub schema: String,
    pub design_top: String,
    #[serde(default)]
    pub provenance: OverlayProvenance,
    #[serde(default)]
    pub domains: OverlayDomains,
    #[serde(default)]
    pub cross_links: Vec<OverlayCrossLink>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OverlayState {
    pub csr_records: Vec<CsrOverlayRecord>,
    pub loaded_overlays: Vec<DesignGraphOverlay>,
}

/// Computes lowercase hex SHA-256 digest of a file on disk if readable.
pub fn file_sha256_hex(path: &Path) -> Option<String> {
    informal_svlang::cache::sha256_file_hex(path)
}

/// Input artifact references inside a DesignGraph JSON overlay file.
#[derive(Debug, Clone, Default, Deserialize)]
struct OverlayInputFile {
    #[serde(default)]
    schema: Option<String>,
    #[serde(default)]
    design_top: Option<String>,
    #[serde(default)]
    provenance: OverlayProvenance,
    #[serde(default)]
    domains: OverlayDomains,
    #[serde(default)]
    cross_links: Vec<OverlayCrossLink>,
}

/// Ingests a DesignGraph multi-domain overlay JSON file into `s`, loading any
/// referenced SDC/UPF provenance sources, merging inline CSR/cross-link entries,
/// and synthesizing live RTL <-> UPF/SDC/CSR cross-links with full SHA-256 provenance.
pub fn load_design_graph_overlay(
    s: &mut Session,
    path: &Path,
) -> Result<DesignGraphOverlay, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("load_overlay: {}: {e}", path.display()))?;
    let parsed: OverlayInputFile = serde_json::from_str(&raw)
        .map_err(|e| format!("load_overlay: invalid DesignGraph JSON: {e}"))?;
    if let Some(ref sc) = parsed.schema {
        if !sc.starts_with("design_graph/") && !sc.starts_with("informal.design_graph/") {
            return Err(format!(
                "load_overlay: unsupported schema `{sc}` (expected `{DESIGN_GRAPH_SCHEMA}`)"
            ));
        }
    }

    let overlay_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let canon_overlay = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string();

    // Load any referenced SDC / UPF files declared in provenance sources.
    let mut resolved_sources = Vec::new();
    for src in &parsed.provenance.sources {
        let p = Path::new(&src.path);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            overlay_dir.join(p)
        };
        let sha = src.sha256.clone().or_else(|| file_sha256_hex(&full));
        match src.domain.to_ascii_lowercase().as_str() {
            "sdc" if full.is_file() => {
                let _ = load_sdc_file(s, &full, src.mode.as_deref(), false)?;
            }
            "upf" if full.is_file() => {
                crate::lp::load_upf(s, &full, None, None, false)?;
            }
            _ => {}
        }
        resolved_sources.push(ProvenanceSource {
            domain: src.domain.clone(),
            path: full.display().to_string(),
            format: src.format.clone(),
            sha256: sha,
            mode: src.mode.clone(),
        });
    }

    // Merge inline SDC modes from the JSON overlay.
    for (mode, mc) in parsed.domains.sdc {
        s.sdc.modes.entry(mode).or_insert(mc);
    }
    // Merge inline CSR records.
    for rec in parsed.domains.csr {
        if !s
            .overlay
            .csr_records
            .iter()
            .any(|r| r.spec_path == rec.spec_path)
        {
            s.overlay.csr_records.push(rec);
        }
    }

    let mut snap = export_design_graph_overlay(s);
    if snap.design_top.is_empty() {
        snap.design_top = parsed.design_top.unwrap_or_default();
    }
    snap.provenance.ingested_from = Some(canon_overlay.clone());
    // Ensure the overlay JSON file itself and all declared sources are present in provenance.
    snap.provenance.sources.push(ProvenanceSource {
        domain: "overlay".to_string(),
        path: canon_overlay,
        format: "design_graph_json".to_string(),
        sha256: file_sha256_hex(path),
        mode: None,
    });
    for rs in resolved_sources {
        if !snap
            .provenance
            .sources
            .iter()
            .any(|e| e.domain == rs.domain && e.path == rs.path && e.mode == rs.mode)
        {
            snap.provenance.sources.push(rs);
        }
    }
    for link in parsed.cross_links {
        if !snap.cross_links.contains(&link) {
            snap.cross_links.push(link);
        }
    }
    s.overlay.loaded_overlays.push(snap.clone());
    Ok(snap)
}

/// Synthesizes a unified DesignGraph multi-domain overlay JSON snapshot with
/// SHA-256 provenance and verified cross-domain links from the live [`Session`].
pub fn export_design_graph_overlay(s: &Session) -> DesignGraphOverlay {
    let top = s.design.top.clone().unwrap_or_default();
    let top_prefix = format!("{top}.");
    let mut sources: Vec<ProvenanceSource> = Vec::new();
    let mut cross_links: Vec<OverlayCrossLink> = Vec::new();

    // 1. RTL provenance & inventory.
    for f in &s.design.files {
        let canon = std::fs::canonicalize(f).unwrap_or_else(|_| f.clone());
        sources.push(ProvenanceSource {
            domain: "rtl".to_string(),
            path: canon.display().to_string(),
            format: "systemverilog".to_string(),
            sha256: file_sha256_hex(&canon),
            mode: None,
        });
    }
    let rtl_signals: Vec<String> = s
        .elab
        .as_ref()
        .map(|d| {
            d.signals
                .iter()
                .filter_map(|sig| sig.path.strip_prefix(&top_prefix).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let rtl_instances: Vec<String> = s
        .elab
        .as_ref()
        .map(|d| d.instances.iter().map(|i| i.path.clone()).collect())
        .unwrap_or_default();
    let rtl = RtlOverlaySummary {
        top: top.clone(),
        instances: rtl_instances.clone(),
        signal_count: rtl_signals.len(),
    };

    // 2. CSR provenance & RTL <-> CSR cross-links.
    for rec in &s.overlay.csr_records {
        let p = Path::new(&rec.spec_path);
        sources.push(ProvenanceSource {
            domain: "csr".to_string(),
            path: rec.spec_path.clone(),
            format: rec.format.clone(),
            sha256: file_sha256_hex(p),
            mode: None,
        });
        for reg in &rec.registers {
            let rlow = reg.name.to_ascii_lowercase();
            for fld in &reg.fields {
                let flow = fld.to_ascii_lowercase();
                let cand = format!("{rlow}_{flow}_q");
                if rtl_signals.iter().any(|sig| sig == &cand || sig == &rlow) {
                    cross_links.push(OverlayCrossLink {
                        src_domain: "rtl".to_string(),
                        src_id: format!("{top}.{cand}"),
                        dst_domain: "csr".to_string(),
                        dst_id: format!("{}.{fld}", reg.name),
                        relation: "implements_csr_field".to_string(),
                        provenance_source: rec.spec_path.clone(),
                    });
                }
            }
        }
    }

    // 3. UPF provenance & RTL <-> UPF cross-links.
    let mut upf_summary = UpfOverlaySummary::default();
    for spec in &s.lp.upf_files {
        let canon = std::fs::canonicalize(&spec.path).unwrap_or_else(|_| spec.path.clone());
        let pstr = canon.display().to_string();
        upf_summary.files.push(pstr.clone());
        sources.push(ProvenanceSource {
            domain: "upf".to_string(),
            path: pstr,
            format: if spec.is_cpf { "cpf" } else { "upf" }.to_string(),
            sha256: file_sha256_hex(&canon),
            mode: None,
        });
    }
    if let Some(ref resolved) = s.lp.resolved {
        upf_summary.domains = resolved
            .intent
            .domains
            .iter()
            .map(|d| d.name.clone())
            .collect();
        upf_summary.switches = resolved
            .intent
            .power_switches
            .iter()
            .map(|sw| sw.name.clone())
            .collect();
        upf_summary.sim_corruption_controls = resolved.intent.sim_corruption_controls.len();
        upf_summary.inrush_limits = resolved.intent.inrush_limits.len();
        let upf_src = upf_summary.files.first().cloned().unwrap_or_default();
        for (inst, pd_id) in &resolved.instance_domain {
            if let Some(pd_name) = resolved.domain_name(*pd_id) {
                cross_links.push(OverlayCrossLink {
                    src_domain: "rtl".to_string(),
                    src_id: inst.clone(),
                    dst_domain: "upf".to_string(),
                    dst_id: pd_name.to_string(),
                    relation: "belongs_to_power_domain".to_string(),
                    provenance_source: upf_src.clone(),
                });
            }
        }
    }

    // 4. SDC multi-mode provenance & RTL <-> SDC cross-links.
    for (mode, mc) in &s.sdc.modes {
        for f in &mc.files {
            let p = Path::new(f);
            sources.push(ProvenanceSource {
                domain: "sdc".to_string(),
                path: f.clone(),
                format: "sdc".to_string(),
                sha256: file_sha256_hex(p),
                mode: Some(mode.clone()),
            });
        }
        for clk in &mc.clocks {
            let prov = clk.source_file.clone().unwrap_or_default();
            for tgt in &clk.targets {
                if rtl_signals.is_empty() || rtl_signals.iter().any(|sig| sig == tgt) {
                    cross_links.push(OverlayCrossLink {
                        src_domain: "rtl".to_string(),
                        src_id: format!("{top}.{tgt}"),
                        dst_domain: "sdc".to_string(),
                        dst_id: format!("{mode}:{}", clk.name),
                        relation: "clocked_by".to_string(),
                        provenance_source: prov.clone(),
                    });
                }
            }
        }
    }

    // Carry forward any previously ingested cross-links & provenance sources.
    for prev in &s.overlay.loaded_overlays {
        for ps in &prev.provenance.sources {
            if !sources
                .iter()
                .any(|e| e.domain == ps.domain && e.path == ps.path && e.mode == ps.mode)
            {
                sources.push(ps.clone());
            }
        }
        for cl in &prev.cross_links {
            if !cross_links.contains(cl) {
                cross_links.push(cl.clone());
            }
        }
    }

    DesignGraphOverlay {
        schema: DESIGN_GRAPH_SCHEMA.to_string(),
        design_top: top,
        provenance: OverlayProvenance {
            sources,
            ingested_from: s
                .overlay
                .loaded_overlays
                .last()
                .and_then(|o| o.provenance.ingested_from.clone()),
        },
        domains: OverlayDomains {
            rtl,
            csr: s.overlay.csr_records.clone(),
            upf: upf_summary,
            sdc: s.sdc.modes.clone(),
        },
        cross_links,
    }
}
