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

/// Canonical JSON schema version for multi-domain DesignGraph overlays.
pub const DESIGN_GRAPH_SCHEMA: &str = "design_graph/1";

/// One source artifact contributing to a [`DesignGraphOverlay`], with optional SHA-256 hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceSource {
    /// Artifact domain (`"rtl"`, `"upf"`, `"sdc"`, `"csr"`, etc.).
    pub domain: String,
    /// Canonical or relative path to the source file.
    pub path: String,
    /// File format identifier (`"systemverilog"`, `"upf"`, `"sdc"`, `"rdl"`, `"ipxact"`, etc.).
    pub format: String,
    /// Lowercase hexadecimal SHA-256 digest of the source file, if readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Optional operating mode label (used by multi-mode SDC overlays).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// Collection of source artifact provenance records for a [`DesignGraphOverlay`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayProvenance {
    /// All input files referenced or discovered across domains.
    pub sources: Vec<ProvenanceSource>,
    /// Path of the overlay manifest file from which this graph was ingested, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ingested_from: Option<String>,
}

/// Summary of the elaborated RTL hierarchy embedded in a [`DesignGraphOverlay`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RtlOverlaySummary {
    /// Elaborated top module name.
    pub top: String,
    /// Hierarchical instance paths discovered in the design.
    pub instances: Vec<String>,
    /// Total signal count across all elaborated scopes.
    pub signal_count: usize,
}

/// One CSR register specification record embedded in a [`DesignGraphOverlay`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsrOverlayRecord {
    /// Path to the SystemRDL or IP-XACT specification file.
    pub spec_path: String,
    /// Specification format identifier.
    pub format: String,
    /// Registers defined in the specification.
    pub registers: Vec<CsrOverlayReg>,
}

/// One CSR register entry inside a [`CsrOverlayRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsrOverlayReg {
    /// Register name.
    pub name: String,
    /// Byte address offset within the register map.
    pub offset: u64,
    /// Register width in bits.
    pub reg_width: u32,
    /// Names of fields contained in this register.
    pub fields: Vec<String>,
}

/// Summary of UPF power-intent artifacts embedded in a [`DesignGraphOverlay`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpfOverlaySummary {
    /// Loaded UPF/CPF file paths.
    pub files: Vec<String>,
    /// Declared power domain names.
    pub domains: Vec<String>,
    /// Declared power switch names.
    pub switches: Vec<String>,
    /// Count of UPF 3.1 `sim_corruption_control` directives.
    pub sim_corruption_controls: usize,
    /// Count of UPF 3.1 inrush current/concurrency limit directives.
    pub inrush_limits: usize,
}

/// Per-domain payloads bundled inside a [`DesignGraphOverlay`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OverlayDomains {
    /// Elaborated RTL hierarchy summary.
    #[serde(default)]
    pub rtl: RtlOverlaySummary,
    /// Loaded CSR register map records.
    #[serde(default)]
    pub csr: Vec<CsrOverlayRecord>,
    /// Loaded UPF power-intent summary.
    #[serde(default)]
    pub upf: UpfOverlaySummary,
    /// Per-mode SDC timing and clock constraints keyed by mode name.
    #[serde(default)]
    pub sdc: BTreeMap<String, SdcModeConstraints>,
}

/// Verified cross-domain relationship connecting two entities across RTL, UPF, SDC, or CSR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayCrossLink {
    /// Source domain name (e.g. `"rtl"`, `"upf"`).
    pub src_domain: String,
    /// Source entity identifier within `src_domain`.
    pub src_id: String,
    /// Destination domain name (e.g. `"sdc"`, `"csr"`).
    pub dst_domain: String,
    /// Destination entity identifier within `dst_domain`.
    pub dst_id: String,
    /// Semantic relationship label (e.g. `"in_power_domain"`, `"clocked_by"`).
    pub relation: String,
    /// Source file or provenance label justifying this link.
    pub provenance_source: String,
}

/// Top-level `design_graph/1` multi-domain overlay document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesignGraphOverlay {
    /// Schema version string ([`DESIGN_GRAPH_SCHEMA`]).
    pub schema: String,
    /// Top module name for the unified design graph.
    pub design_top: String,
    /// Source artifact provenance metadata.
    #[serde(default)]
    pub provenance: OverlayProvenance,
    /// Per-domain summaries and constraints.
    #[serde(default)]
    pub domains: OverlayDomains,
    /// Cross-domain entity links.
    #[serde(default)]
    pub cross_links: Vec<OverlayCrossLink>,
}

/// Persistent overlay state stored on [`Session`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OverlayState {
    /// CSR register records ingested directly or via overlay manifests.
    pub csr_records: Vec<CsrOverlayRecord>,
    /// All `design_graph/1` overlays loaded into the session.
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
