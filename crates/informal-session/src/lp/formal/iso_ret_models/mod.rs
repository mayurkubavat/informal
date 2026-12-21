//! Power-aware Btor2 isolation, retention, and domain-crossing boundary
//! transformation (`PaModel`).
//!
//! Supports three modes:
//! - [`PaMode::TwoCopy`]: emits UPF isolation clamping (`0`/`1`/`latch`),
//!   retention shadow flops, and [`CondDivergence`] plans for exact 2-copy
//!   self-composition corruption proofs (`-prove_corruption`, `-prove_waivers`).
//! - [`PaMode::SingleCopySec`]: emits UPF isolation clamping, retention shadow
//!   flops, AND inline fresh corruption inputs on power-off for power-aware
//!   Sequential Equivalence Checking (`-sec`).
//! - [`PaMode::IsoClampOnly`]: emits deterministic UPF isolation clamping only
//!   for combinational RTL+UPF vs Netlist+UPF LP-LEC (`-lec`).

mod crossings;
mod matching;

pub(crate) use matching::match_ls_for_crossing;

use std::collections::{HashMap, HashSet};

use informal_ir::{Op, Sort};
use informal_svlang::struct_graph::{NetSegId, StructuralGraph};
use informal_upf::{PowerDomainId, ResolvedPowerIntent};

pub(crate) use super::pa_instrument::{domain_of_signal_path, strip_top_prefix};
use super::pa_instrument::{
    domain_sig_by_id, is_helper_state, sanitize_sym, synthesize_domain_signals, BtorEmitter,
    DomainBtorSignals,
};
use crate::lp::static_rtl::assign_cell_domains;
use crate::miter::{parse_full_model, CondDivergence};

/// Power-aware Btor2 instrumentation mode for [`build_pa_model`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaMode {
    /// Emits UPF clamps, shadow flops, and 2-copy [`CondDivergence`] hooks.
    TwoCopy,
    /// Emits UPF clamps, shadow flops, and inline single-copy fresh corruption inputs.
    SingleCopySec,
    /// Emits deterministic UPF isolation clamping only (used by LP-LEC).
    IsoClampOnly,
}

/// Metadata for one sequential register instrumented with a UPF retention shadow flop.
#[derive(Debug, Clone)]
pub struct RetainedRegInfo {
    /// Top-relative register path.
    pub reg_path: String,
    /// Sanitized identifier used in synthetic property names.
    pub short_name: String,
    /// Owning power domain name.
    pub domain_name: String,
    /// Owning power domain identifier.
    pub pd_id: PowerDomainId,
    /// Base BTOR2 `state` ID of the architectural register.
    pub state_id: u32,
    /// Synthesized BTOR2 `state` ID of the retention shadow register.
    pub shadow_id: u32,
    /// Register bit width.
    pub width: u32,
    /// Effective retention save condition BTOR2 ref, if present.
    pub save_cond: Option<i64>,
    /// Effective retention restore condition BTOR2 ref, if present.
    pub restore_cond: Option<i64>,
    /// 1-bit BTOR2 ref indicating the owning domain is powered ON.
    pub domain_on: i64,
    /// 1-bit BTOR2 ref indicating the owning domain is isolated.
    pub domain_iso: i64,
}

/// Metadata for one power-domain crossing instrumented with isolation/LS/corruption hooks.
#[derive(Debug, Clone)]
pub struct CrossingBoundaryInfo {
    /// Top-relative source signal path.
    pub signal: String,
    /// Source net segment ID in the structural graph.
    pub src_net: NetSegId,
    /// Destination net segment ID in the structural graph.
    pub dst_net: NetSegId,
    /// Source power domain ID.
    pub src_domain: PowerDomainId,
    /// Destination power domain ID.
    pub dst_domain: PowerDomainId,
    /// Source power domain name.
    pub src_domain_name: String,
    /// Destination power domain name.
    pub dst_domain_name: String,
    /// Whether an active UPF isolation strategy matched this crossing.
    pub has_iso: bool,
    /// BTOR2 node ref representing the post-boundary (clamped/corrupted) signal seen by `dst_domain`.
    pub boundary_node: i64,
    /// Bit width of the crossing signal.
    pub width: u32,
    /// 1-bit BTOR2 ref indicating when the source domain corrupts outputs.
    pub corrupt_cond: i64,
    /// Optional 2-copy carrier node ID for power-off corruption divergence.
    pub divergence_node: Option<u32>,
    /// Optional 2-copy carrier node ID for level-shifter voltage/supply divergence.
    pub ls_divergence_node: Option<u32>,
}

/// Power-aware BTOR2 model and metadata returned by [`build_pa_model`].
#[derive(Debug, Clone)]
pub struct PaModel {
    /// Instrumented BTOR2 text including `; informal-trace-outputs`.
    pub btor2: String,
    /// Synthesized per-domain power-state signals.
    pub domains: Vec<DomainBtorSignals>,
    /// Instrumented retained registers and their shadow flops.
    pub retained_regs: Vec<RetainedRegInfo>,
    /// Non-retained corruptible states (`state_id -> (reg_path, domain_name)`).
    pub non_retained_states: HashMap<u32, (String, String)>,
    /// Instrumented cross-domain boundary signals.
    pub crossings: Vec<CrossingBoundaryInfo>,
    /// Combinational 2-copy conditional divergence hooks.
    pub cond_divergences: Vec<CondDivergence>,
    /// Sequential 2-copy conditional state-corruption hooks.
    pub cond_state_corruptions: Vec<CondDivergence>,
}

/// Instruments `base_btor` with UPF domain power states, isolation clamping,
/// retention shadow flops, and corruption divergence hooks.
pub fn build_pa_model(
    base_btor: &str,
    graph: &StructuralGraph,
    resolved: &ResolvedPowerIntent,
    top: Option<&str>,
    mode: PaMode,
    reset_steps: u32,
) -> Result<PaModel, String> {
    build_pa_model_with_skip(
        base_btor,
        graph,
        resolved,
        top,
        mode,
        reset_steps,
        &HashSet::new(),
    )
}

/// Same as [`build_pa_model`], skipping UPF isolation clamping on any crossing
/// whose source or destination net matches `skip_iso_nets`.
pub fn build_pa_model_with_skip(
    base_btor: &str,
    graph: &StructuralGraph,
    resolved: &ResolvedPowerIntent,
    top: Option<&str>,
    mode: PaMode,
    reset_steps: u32,
    skip_iso_nets: &HashSet<String>,
) -> Result<PaModel, String> {
    let m = parse_full_model(base_btor)?;
    let cell_domain = assign_cell_domains(graph, resolved);
    let mut em = BtorEmitter::new(&m);

    let include_activity = mode != PaMode::IsoClampOnly;
    let domains =
        synthesize_domain_signals(&mut em, graph, resolved, top, include_activity, reset_steps);

    struct RetNextWrap {
        width: u32,
        restore_cond: Option<i64>,
        sh_id: u32,
        sec_corrupt: Option<(i64, i64)>,
    }
    let mut next_overrides: HashMap<u32, i64> = HashMap::new();
    let mut ret_wraps: HashMap<u32, RetNextWrap> = HashMap::new();
    let mut nonret_sec_wraps: HashMap<u32, (u32, i64, i64)> = HashMap::new();
    let mut output_overrides: HashMap<String, i64> = HashMap::new();
    let mut cond_divergences: Vec<CondDivergence> = Vec::new();
    let mut cond_state_corruptions: Vec<CondDivergence> = Vec::new();
    let mut retained_regs: Vec<RetainedRegInfo> = Vec::new();
    let mut non_retained_states: HashMap<u32, (String, String)> = HashMap::new();

    // Pre-index original state Init / Next lines.
    let mut orig_init: HashMap<u32, i64> = HashMap::new();
    let mut orig_next: HashMap<u32, i64> = HashMap::new();
    for l in m.lines() {
        match l.op {
            Op::Init if l.args.len() >= 2 => {
                orig_init.insert(l.args[0].unsigned_abs() as u32, l.args[1]);
            }
            Op::Next if l.args.len() >= 2 => {
                orig_next.insert(l.args[0].unsigned_abs() as u32, l.args[1]);
            }
            _ => {}
        }
    }

    // Resolve computed/gated-clock backing states (`informal_reg_K` / `informal_data_K`)
    // back to their real RTL register symbols via `; informal-trace-outputs` `output` lines.
    let mut state_effective_sym: HashMap<u32, String> = HashMap::new();
    for l in m.with_op(Op::Output) {
        let (Some(&arg), Some(sym)) = (l.args.first(), l.symbol.as_deref()) else {
            continue;
        };
        if is_helper_state(sym) {
            continue;
        }
        // Only map outputs that correspond to a real sequential flop/latch in `graph`
        // (or a direct `ite` wrapping `informal_reg_*`).
        if let Some(root) = m.line(arg.unsigned_abs() as u32) {
            if root.op == Op::Ite {
                for &a in root.args.iter().skip(1) {
                    let aid = a.unsigned_abs() as u32;
                    if let Some(st) = m.line(aid) {
                        if st.op == Op::State {
                            if let Some(st_sym) = st.symbol.as_deref() {
                                if st_sym.starts_with("informal_reg_")
                                    || st_sym.starts_with("informal_data_")
                                {
                                    state_effective_sym
                                        .entry(aid)
                                        .or_insert_with(|| sym.to_string());
                                }
                            }
                        }
                    }
                }
            } else if root.op == Op::State {
                if let Some(st_sym) = root.symbol.as_deref() {
                    if st_sym.starts_with("informal_reg_") || st_sym.starts_with("informal_data_") {
                        state_effective_sym
                            .entry(root.id)
                            .or_insert_with(|| sym.to_string());
                    }
                }
            }
        }
    }

    // Map each base Op::State to its PowerDomainId.
    let mut state_domain: HashMap<u32, PowerDomainId> = HashMap::new();
    for l in m.with_op(Op::State) {
        let eff_sym = state_effective_sym
            .get(&l.id)
            .map(String::as_str)
            .or(l.symbol.as_deref());
        let Some(sym) = eff_sym else {
            continue;
        };
        if is_helper_state(sym) {
            continue;
        }
        if let Some(pd_id) = domain_of_signal_path(graph, &cell_domain, top, sym) {
            state_domain.insert(l.id, pd_id);
        }
    }

    // 1. Instrument sequential states (retention shadow flops & state corruption).
    if mode != PaMode::IsoClampOnly {
        for l in m.with_op(Op::State) {
            let Some(&pd_id) = state_domain.get(&l.id) else {
                continue;
            };
            let Some(dom) = domain_sig_by_id(&domains, pd_id) else {
                continue;
            };
            if !dom.is_corruptible {
                continue;
            }
            let Some(orig_srt) = l.sort else { continue };
            let Some(Sort::BitVec(w)) = m.sort(orig_srt) else {
                continue;
            };
            let sym = state_effective_sym
                .get(&l.id)
                .map(String::as_str)
                .or(l.symbol.as_deref())
                .unwrap_or("st");
            let rel = strip_top_prefix(sym, top);
            let rel_upf = rel.replace('.', "/");
            let clean = sanitize_sym(rel);

            let corr_disabled = resolved.is_corruption_disabled(pd_id, Some(&rel_upf));
            if let Some(_ret_strat) =
                matching::match_retention_for_state(resolved, pd_id, sym, &rel_upf)
            {
                let sh_id = em.alloc_state(w, &format!("lp.ret.{clean}"));
                let sh_init = orig_init
                    .get(&l.id)
                    .copied()
                    .unwrap_or_else(|| em.const_zero(w));
                em.emit_init(w, sh_id, sh_init);

                let save_cond = dom.ret_save.map(|sv| {
                    let mut s1 = em.and1(sv, dom.on);
                    if let Some(bk) = dom.ret_backup_on {
                        s1 = em.and1(s1, bk);
                    }
                    if let Some(sc) = dom.ret_save_cond {
                        s1 = em.and1(s1, sc);
                    }
                    s1
                });
                let mut sh_next = match save_cond {
                    Some(sc) => em.ite(w, sc, l.id as i64, sh_id as i64),
                    None => sh_id as i64,
                };

                if !corr_disabled {
                    let mut sh_corr_terms = Vec::new();
                    if let Some(bk) = dom.ret_backup_on {
                        let bk_off = em.not1(bk);
                        let bk_off = match dom.post_reset {
                            Some(pr) => em.and1(pr, bk_off),
                            None => bk_off,
                        };
                        sh_corr_terms.push(bk_off);
                    }
                    if let Some(sv) = dom.ret_save {
                        let off = em.not1(dom.on);
                        sh_corr_terms.push(em.and1(sv, off));
                    }
                    if let (Some(sv), Some(sc)) = (dom.ret_save, dom.ret_save_cond) {
                        let not_sc = em.not1(sc);
                        sh_corr_terms.push(em.and1(sv, not_sc));
                    }
                    if let Some(hc) = dom.ret_hold_cond {
                        let off = em.not1(dom.on);
                        let not_hc = em.not1(hc);
                        let bad_hold = em.and1(off, not_hc);
                        let bad_hold = match dom.post_reset {
                            Some(pr) => em.and1(pr, bad_hold),
                            None => bad_hold,
                        };
                        sh_corr_terms.push(bad_hold);
                    }
                    if !sh_corr_terms.is_empty() {
                        let sh_corrupt = em.any1(&sh_corr_terms);
                        match mode {
                            PaMode::TwoCopy => {
                                cond_state_corruptions.push(CondDivergence {
                                    node_id: sh_id,
                                    corrupt_cond: sh_corrupt,
                                    label: format!("ret_bk_{clean}"),
                                });
                            }
                            PaMode::SingleCopySec => {
                                let xi = em.alloc_input(w, &format!("informal_lp_retbk_{clean}"));
                                sh_next = em.ite(w, sh_corrupt, xi as i64, sh_next);
                            }
                            PaMode::IsoClampOnly => {}
                        }
                    }
                }
                em.emit_next(w, sh_id, sh_next);

                let restore_cond = dom.ret_restore.map(|rs| {
                    let r1 = em.and1(rs, dom.on);
                    if let Some(rc) = dom.ret_restore_cond {
                        em.and1(r1, rc)
                    } else {
                        r1
                    }
                });
                let mut prim_corrupt = dom.state_corrupt;
                if let (Some(rs), Some(rc)) = (dom.ret_restore, dom.ret_restore_cond) {
                    let not_rc = em.not1(rc);
                    let bad_rst = em.and1(rs, not_rc);
                    prim_corrupt = em.or1(prim_corrupt, bad_rst);
                }
                let sec_corrupt = if corr_disabled {
                    None
                } else {
                    match mode {
                        PaMode::TwoCopy => {
                            cond_state_corruptions.push(CondDivergence {
                                node_id: l.id,
                                corrupt_cond: prim_corrupt,
                                label: format!("ret_prim_{clean}"),
                            });
                            None
                        }
                        PaMode::SingleCopySec => {
                            let xi = em.alloc_input(w, &format!("informal_lp_retp_{clean}"));
                            Some((prim_corrupt, xi as i64))
                        }
                        PaMode::IsoClampOnly => None,
                    }
                };
                ret_wraps.insert(
                    l.id,
                    RetNextWrap {
                        width: w,
                        restore_cond,
                        sh_id,
                        sec_corrupt,
                    },
                );

                retained_regs.push(RetainedRegInfo {
                    reg_path: rel.to_string(),
                    short_name: sanitize_sym(rel),
                    domain_name: dom.name.clone(),
                    pd_id,
                    state_id: l.id,
                    shadow_id: sh_id,
                    width: w,
                    save_cond,
                    restore_cond,
                    domain_on: dom.on,
                    domain_iso: dom.iso,
                });
            } else {
                non_retained_states.insert(l.id, (rel.to_string(), dom.name.clone()));
                if !corr_disabled {
                    match mode {
                        PaMode::TwoCopy => {
                            cond_state_corruptions.push(CondDivergence {
                                node_id: l.id,
                                corrupt_cond: dom.state_corrupt,
                                label: format!("nonret_{clean}"),
                            });
                        }
                        PaMode::SingleCopySec => {
                            let xi = em.alloc_input(w, &format!("informal_lp_nonret_{clean}"));
                            nonret_sec_wraps.insert(l.id, (w, dom.state_corrupt, xi as i64));
                        }
                        PaMode::IsoClampOnly => {}
                    }
                }
            }
        }
    }

    // 2. Instrument domain crossings (isolation clamps, level-shifter checks, and boundary corruption)
    //    and rewire destination-domain state next-expressions and outputs.
    let crossing_ctx = crossings::CrossingPassCtx {
        m: &m,
        graph,
        resolved,
        cell_domain: &cell_domain,
        domains: &domains,
        state_domain: &state_domain,
        orig_next: &orig_next,
        top,
        mode,
        skip_iso_nets,
    };
    let crossings = crossings::instrument_crossings(
        &crossing_ctx,
        &mut em,
        &mut next_overrides,
        &mut output_overrides,
        &mut cond_divergences,
    );
    // Apply retention restore and single-copy SEC corruption wrappers AFTER domain input rewriting.
    for (st_id, rw) in ret_wraps {
        let base_next = next_overrides
            .get(&st_id)
            .copied()
            .or_else(|| orig_next.get(&st_id).copied())
            .unwrap_or(st_id as i64);
        let mut wrapped = match rw.restore_cond {
            Some(rc) => em.ite(rw.width, rc, rw.sh_id as i64, base_next),
            None => base_next,
        };
        if let Some((cond, xi)) = rw.sec_corrupt {
            wrapped = em.ite(rw.width, cond, xi, wrapped);
        }
        next_overrides.insert(st_id, wrapped);
    }
    for (st_id, (w, cond, xi)) in nonret_sec_wraps {
        let base_next = next_overrides
            .get(&st_id)
            .copied()
            .or_else(|| orig_next.get(&st_id).copied())
            .unwrap_or(st_id as i64);
        next_overrides.insert(st_id, em.ite(w, cond, xi, base_next));
    }

    let btor2 = em.finish(&next_overrides, &output_overrides, false);
    Ok(PaModel {
        btor2,
        domains,
        retained_regs,
        non_retained_states,
        crossings,
        cond_divergences,
        cond_state_corruptions,
    })
}
