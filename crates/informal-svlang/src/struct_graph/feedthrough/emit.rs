//! Downstream parent-net fanout resolution, sub-interval feedthrough
//! classification, and deduplicated [`CrossingEdge`] emission.

use std::collections::HashSet;

use super::super::ft_alias::{
    collect_dst_sub_intervals, collect_parent_alias_reach, project_range, ParentAliasQuery,
};
use super::super::ft_classify::{classify_feedthrough_in_cell, ClassifyRoute};
use super::super::{BitRange, CellId, EdgeId, InlineClampInfo, NetSegId, PinId, StructuralGraph};
use super::{op_is_inverting, CrossingEdge, FeedthroughKind, FeedthroughRoute};

type SeenKey = (NetSegId, BitRange, NetSegId, BitRange, CellId, CellId);

/// Stateful collector that resolves downstream loads, splits sub-intervals when
/// feedthrough or inversion differs across lanes, and deduplicates emitted
/// [`CrossingEdge`]s.
pub(super) struct CrossingEmitter<'a> {
    graph: &'a StructuralGraph,
    domain_of: &'a dyn Fn(CellId) -> Option<u32>,
    seen_keys: HashSet<SeenKey>,
    edges: Vec<CrossingEdge>,
}

/// Source-side context for tracing a child output net into a parent net.
pub(super) struct ParentNetOrigin {
    pub(super) src_cell: CellId,
    pub(super) d_src: Option<u32>,
    pub(super) src_net: NetSegId,
    pub(super) src_range: BitRange,
    pub(super) boundary_pin: Option<PinId>,
    pub(super) parent_cell: CellId,
    pub(super) d_parent: Option<u32>,
    pub(super) pnet: NetSegId,
    pub(super) prange: BitRange,
    pub(super) loc: svlang::Loc,
}

/// Unclassified candidate crossing before destination-cell feedthrough analysis.
pub(super) struct CrossingCandidate {
    pub(super) src_net: NetSegId,
    pub(super) src_range: BitRange,
    pub(super) dst_net: NetSegId,
    pub(super) dst_range: BitRange,
    pub(super) src_cell: CellId,
    pub(super) dst_cell: CellId,
    pub(super) boundary_pin: Option<PinId>,
    pub(super) mid_cell: Option<CellId>,
    pub(super) mid_nets: Vec<(NetSegId, BitRange)>,
    pub(super) inline_clamps: Vec<InlineClampInfo>,
    pub(super) loc: svlang::Loc,
    pub(super) initial_inv: bool,
}

struct ClassifiedFeedthrough {
    ft_pins: Vec<PinId>,
    ft_nets: Vec<NetSegId>,
    ft_downstream: Vec<CellId>,
    ft_routes: Vec<FeedthroughRoute>,
    feedthrough: FeedthroughKind,
    inverted: bool,
}

impl<'a> CrossingEmitter<'a> {
    pub(super) fn new(
        graph: &'a StructuralGraph,
        domain_of: &'a dyn Fn(CellId) -> Option<u32>,
    ) -> Self {
        Self {
            graph,
            domain_of,
            seen_keys: HashSet::new(),
            edges: Vec::new(),
        }
    }

    pub(super) fn into_edges(self) -> Vec<CrossingEdge> {
        self.edges
    }

    pub(super) fn collect_downstream_from_parent_net(
        &mut self,
        origin: &ParentNetOrigin,
        inline_clamps: &[InlineClampInfo],
    ) {
        let reach = collect_parent_alias_reach(
            self.graph,
            &ParentAliasQuery {
                src_cell: origin.src_cell,
                parent_cell: origin.parent_cell,
                pnet: origin.pnet,
                prange: origin.prange,
                src_range: origin.src_range,
            },
            &op_is_inverting,
        );

        // Collect any 1-hop inline clamp gates in `parent_cell` driven by `mid_nets`.
        let mut parent_clamps: Vec<InlineClampInfo> = Vec::new();
        for &(mn, mr) in &reach.mid_nets {
            for load in &self.graph.net(mn).loads {
                if !load.src_range.overlaps(mr) || load.dst_pin.is_some() {
                    continue;
                }
                if let Some(dn) = load.dst_net {
                    let dseg = self.graph.net(dn);
                    if dseg.cell == origin.parent_cell {
                        for drv in &dseg.drivers {
                            if let Some(ic) = drv.inline_clamp {
                                if ic.data_net == mn
                                    && ic.data_range.overlaps(mr)
                                    && !parent_clamps.contains(&ic)
                                {
                                    parent_clamps.push(ic);
                                }
                            }
                        }
                    }
                }
            }
        }

        // 1. If `parent_cell` itself consumes `pnet` locally and has a different domain, emit `src_cell -> parent_cell`.
        if origin.d_src != origin.d_parent {
            for (dst_pnet, src_sub, overlap_p, boundary_inv) in reach.parent_loads {
                let mut clamps = inline_clamps.to_vec();
                for &ic in &parent_clamps {
                    if (ic.data_net != dst_pnet || ic.data_range.overlaps(overlap_p))
                        && !clamps.contains(&ic)
                    {
                        clamps.push(ic);
                    }
                }
                self.push_crossing(CrossingCandidate {
                    src_net: origin.src_net,
                    src_range: src_sub,
                    dst_net: dst_pnet,
                    dst_range: overlap_p,
                    src_cell: origin.src_cell,
                    dst_cell: origin.parent_cell,
                    boundary_pin: origin.boundary_pin,
                    mid_cell: None,
                    mid_nets: Vec::new(),
                    inline_clamps: clamps,
                    loc: origin.loc,
                    initial_inv: boundary_inv,
                });
            }
        }

        // 2. For direct/aliased sibling pins fed by `pnet`, emit `src_cell -> dst_child`.
        for s in reach.sibling_loads {
            let dst_cell = self.graph.pin(s.dpin_id).cell;
            let d_dst = (self.domain_of)(dst_cell);
            if d_dst == origin.d_src && origin.d_parent == origin.d_src {
                continue;
            }
            let mid = (origin.d_parent != origin.d_src && origin.d_parent != d_dst)
                .then_some(origin.parent_cell);
            if d_dst == origin.d_src && mid.is_none() {
                continue;
            }
            let mut clamps = inline_clamps.to_vec();
            for &ic in &parent_clamps {
                if ic.data_range.overlaps(s.overlap_p) && !clamps.contains(&ic) {
                    clamps.push(ic);
                }
            }
            if let Some(c) = s.conn_clamp {
                if !clamps.contains(&c) {
                    clamps.push(c);
                }
            }
            let mid_nets = if mid.is_some() {
                s.mid_nets
            } else {
                Vec::new()
            };
            self.push_crossing(CrossingCandidate {
                src_net: origin.src_net,
                src_range: s.src_sub,
                dst_net: s.dnet,
                dst_range: s.drange,
                src_cell: origin.src_cell,
                dst_cell,
                boundary_pin: origin.boundary_pin,
                mid_cell: mid,
                mid_nets,
                inline_clamps: clamps,
                loc: origin.loc,
                initial_inv: s.boundary_inv,
            });
        }
    }

    pub(super) fn push_crossing(&mut self, cand: CrossingCandidate) {
        let sub_intervals = collect_dst_sub_intervals(
            self.graph,
            self.domain_of,
            cand.dst_cell,
            cand.dst_net,
            cand.dst_range,
        );
        if sub_intervals.len() > 1 {
            #[derive(Clone)]
            struct SubRes {
                range: BitRange,
                ft_kind: FeedthroughKind,
                ft_pins: Vec<PinId>,
                ft_nets: Vec<NetSegId>,
                ft_downstream: Vec<CellId>,
                ft_routes: Vec<ClassifyRoute>,
                inverted: bool,
            }
            let mut results: Vec<SubRes> = Vec::with_capacity(sub_intervals.len());
            for sr in &sub_intervals {
                let (fk, fp, fnets, fd, froutes, inv) = classify_feedthrough_in_cell(
                    self.graph,
                    self.domain_of,
                    cand.dst_cell,
                    cand.dst_net,
                    *sr,
                    cand.initial_inv,
                );
                if let Some(last) = results.last_mut() {
                    if last.ft_kind == fk
                        && last.ft_pins == fp
                        && last.ft_nets == fnets
                        && last.ft_downstream == fd
                        && last.ft_routes == froutes
                        && last.inverted == inv
                        && last.range.hi + 1 == sr.lo
                    {
                        last.range.hi = sr.hi;
                        continue;
                    }
                }
                results.push(SubRes {
                    range: *sr,
                    ft_kind: fk,
                    ft_pins: fp,
                    ft_nets: fnets,
                    ft_downstream: fd,
                    ft_routes: froutes,
                    inverted: inv,
                });
            }
            let inv_diff = results.iter().any(|r| r.inverted != cand.initial_inv)
                && results.iter().any(|r| r.inverted == cand.initial_inv);
            let active: Vec<&SubRes> = results
                .iter()
                .filter(|r| r.ft_kind != FeedthroughKind::None)
                .collect();
            let distinct_active_diff = active.windows(2).any(|w| {
                w[0].ft_kind != w[1].ft_kind
                    || w[0].ft_pins != w[1].ft_pins
                    || w[0].ft_nets != w[1].ft_nets
                    || w[0].ft_downstream != w[1].ft_downstream
                    || w[0].ft_routes != w[1].ft_routes
                    || w[0].inverted != w[1].inverted
            });
            let split = results.len() > 1 && (inv_diff || distinct_active_diff);
            if split {
                for r in results {
                    let src_sub = project_range(r.range, cand.dst_range, cand.src_range);
                    let emit_fk = if cand.mid_cell.is_some() && r.ft_kind == FeedthroughKind::None {
                        FeedthroughKind::PureWire
                    } else {
                        r.ft_kind
                    };
                    let routes = build_feedthrough_routes(src_sub, r.range, r.ft_routes);
                    let sub_mids: Vec<(NetSegId, BitRange)> = cand
                        .mid_nets
                        .iter()
                        .map(|&(mn, mr)| {
                            let narrowed = if mr.width() == cand.dst_range.width() {
                                project_range(r.range, cand.dst_range, mr)
                            } else {
                                mr
                            };
                            (mn, narrowed)
                        })
                        .collect();
                    let sub_cand = CrossingCandidate {
                        src_net: cand.src_net,
                        src_range: src_sub,
                        dst_net: cand.dst_net,
                        dst_range: r.range,
                        src_cell: cand.src_cell,
                        dst_cell: cand.dst_cell,
                        boundary_pin: cand.boundary_pin,
                        mid_cell: cand.mid_cell,
                        mid_nets: sub_mids,
                        inline_clamps: cand.inline_clamps.clone(),
                        loc: cand.loc,
                        initial_inv: cand.initial_inv,
                    };
                    self.emit_crossing_edge(
                        sub_cand,
                        ClassifiedFeedthrough {
                            ft_pins: r.ft_pins,
                            ft_nets: r.ft_nets,
                            ft_downstream: r.ft_downstream,
                            ft_routes: routes,
                            feedthrough: emit_fk,
                            inverted: r.inverted,
                        },
                    );
                }
                return;
            }

            let mut agg_kind = FeedthroughKind::None;
            let mut agg_pins = Vec::new();
            let mut agg_nets = Vec::new();
            let mut agg_downstream = Vec::new();
            let mut agg_routes = Vec::new();
            let mut agg_inv = cand.initial_inv;
            let mut saw_active = false;
            for r in results {
                if r.ft_kind != FeedthroughKind::None {
                    if !saw_active {
                        agg_kind = r.ft_kind;
                        agg_inv = r.inverted;
                        saw_active = true;
                    }
                    for p in r.ft_pins {
                        if !agg_pins.contains(&p) {
                            agg_pins.push(p);
                        }
                    }
                    for n in r.ft_nets {
                        if !agg_nets.contains(&n) {
                            agg_nets.push(n);
                        }
                    }
                    for d in r.ft_downstream {
                        if !agg_downstream.contains(&d) {
                            agg_downstream.push(d);
                        }
                    }
                    let src_sub = project_range(r.range, cand.dst_range, cand.src_range);
                    agg_routes.extend(build_feedthrough_routes(src_sub, r.range, r.ft_routes));
                }
            }
            let kind = if cand.mid_cell.is_some() && agg_kind == FeedthroughKind::None {
                FeedthroughKind::PureWire
            } else {
                agg_kind
            };
            self.emit_crossing_edge(
                cand,
                ClassifiedFeedthrough {
                    ft_pins: agg_pins,
                    ft_nets: agg_nets,
                    ft_downstream: agg_downstream,
                    ft_routes: agg_routes,
                    feedthrough: kind,
                    inverted: agg_inv,
                },
            );
            return;
        }

        let (ft_kind, ft_pins, ft_nets, ft_downstream, ft_routes, inverted) =
            classify_feedthrough_in_cell(
                self.graph,
                self.domain_of,
                cand.dst_cell,
                cand.dst_net,
                cand.dst_range,
                cand.initial_inv,
            );
        let kind = if cand.mid_cell.is_some() && ft_kind == FeedthroughKind::None {
            FeedthroughKind::PureWire
        } else {
            ft_kind
        };
        let routes = build_feedthrough_routes(cand.src_range, cand.dst_range, ft_routes);
        self.emit_crossing_edge(
            cand,
            ClassifiedFeedthrough {
                ft_pins,
                ft_nets,
                ft_downstream,
                ft_routes: routes,
                feedthrough: kind,
                inverted,
            },
        );
    }

    fn emit_crossing_edge(&mut self, cand: CrossingCandidate, ft: ClassifiedFeedthrough) {
        let key = (
            cand.src_net,
            cand.src_range,
            cand.dst_net,
            cand.dst_range,
            cand.src_cell,
            cand.dst_cell,
        );
        if !self.seen_keys.insert(key) {
            return;
        }
        let id = EdgeId(self.edges.len() as u32);
        self.edges.push(CrossingEdge {
            id,
            src_net: cand.src_net,
            src_range: cand.src_range,
            dst_net: cand.dst_net,
            dst_range: cand.dst_range,
            src_cell: cand.src_cell,
            dst_cell: cand.dst_cell,
            boundary_pin: cand.boundary_pin,
            mid_cell: cand.mid_cell,
            mid_nets: cand.mid_nets,
            feedthrough_pins: ft.ft_pins,
            feedthrough_nets: ft.ft_nets,
            feedthrough_downstream_cells: ft.ft_downstream,
            feedthrough_routes: ft.ft_routes,
            feedthrough: ft.feedthrough,
            inverted: ft.inverted,
            inline_clamps: cand.inline_clamps,
            loc: cand.loc,
        });
    }
}

fn build_feedthrough_routes(
    src_range: BitRange,
    dst_range: BitRange,
    routes: Vec<ClassifyRoute>,
) -> Vec<FeedthroughRoute> {
    routes
        .into_iter()
        .map(|r| FeedthroughRoute {
            src_range,
            dst_range,
            kind: r.kind,
            downstream_cell: r.downstream_cell,
            reaching_pins: r.reaching_pins,
            reaching_nets: r.reaching_nets,
        })
        .collect()
}
