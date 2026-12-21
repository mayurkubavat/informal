//! Domain-crossing extraction and feedthrough classification
//! (pure wire vs buffered vs combinational vs sequential).
//!
//! Walks every child cell pin boundary in a [`StructuralGraph`] and emits
//! deduplicated [`CrossingEdge`]s whenever a signal traverses a domain
//! boundary, preserving exact bit-slice projections, parent wrapper
//! feedthroughs, inline clamp annotations, and inversion polarity.

mod emit;

use emit::{CrossingCandidate, CrossingEmitter, ParentNetOrigin};

use super::ft_alias::{net_has_local_non_childpin_driver, resolve_pure_wire_ft_upstream};
use super::{
    BitRange, CellId, EdgeId, ExprOpSummary, InlineClampInfo, NetSegId, PinId, StructuralGraph,
};

/// Classification of how a crossing signal propagates inside its destination
/// cell toward downstream domain boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FeedthroughKind {
    /// Signal terminates locally inside the destination cell without exiting.
    None,
    /// Signal exits the destination cell solely through unbroken wire aliases.
    PureWire,
    /// Signal exits through non-inverting or inverting single-input buffer hops.
    Buffered,
    /// Signal exits through combinational logic gates or muxes.
    Combinational,
    /// Signal passes through a sequential element (flop or latch) before exiting.
    Sequential,
}

impl FeedthroughKind {
    /// Returns `true` if the feedthrough is purely combinational (pure wire,
    /// buffered, or combinational logic) rather than sequential or terminating.
    pub fn is_comb_feedthrough(self) -> bool {
        matches!(self, Self::PureWire | Self::Buffered | Self::Combinational)
    }
}

/// Per-downstream-cell feedthrough route for a bit slice of a [`CrossingEdge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedthroughRoute {
    /// Physical bit range on the source net feeding this route.
    pub src_range: BitRange,
    /// Physical bit range on the destination net traversed by this route.
    pub dst_range: BitRange,
    /// Feedthrough classification along this route.
    pub kind: FeedthroughKind,
    /// Downstream cell reached after exiting the intermediate cell.
    pub downstream_cell: CellId,
    /// Exit pins and their projected bit ranges reaching `downstream_cell`.
    pub reaching_pins: Vec<(PinId, BitRange)>,
    /// Intermediate nets and projected bit ranges along the feedthrough path.
    pub reaching_nets: Vec<(NetSegId, BitRange)>,
}

/// Directed domain-crossing edge between a source net slice and destination net
/// slice across hierarchical cell boundaries.
#[derive(Debug, Clone)]
pub struct CrossingEdge {
    /// Unique identifier of this edge within the extracted crossing vector.
    pub id: EdgeId,
    /// Driving net segment in the source domain.
    pub src_net: NetSegId,
    /// Physical bit slice on `src_net` that drives this crossing.
    pub src_range: BitRange,
    /// Receiving net segment in the destination domain.
    pub dst_net: NetSegId,
    /// Physical bit slice on `dst_net` driven by this crossing.
    pub dst_range: BitRange,
    /// Hierarchical cell owning `src_net`.
    pub src_cell: CellId,
    /// Hierarchical cell owning `dst_net`.
    pub dst_cell: CellId,
    /// Child boundary pin through which the signal leaves or enters, if any.
    pub boundary_pin: Option<PinId>,
    /// Intermediate cell if signal passed purely through a parent wrapper between siblings.
    pub mid_cell: Option<CellId>,
    /// Intermediate parent wrapper nets and bit ranges traversed when `mid_cell` is `Some`.
    pub mid_nets: Vec<(NetSegId, BitRange)>,
    /// Destination-cell exit pins participating in any feedthrough.
    pub feedthrough_pins: Vec<PinId>,
    /// Destination-cell nets participating in any feedthrough.
    pub feedthrough_nets: Vec<NetSegId>,
    /// Downstream cells reached via feedthrough from `dst_cell`.
    pub feedthrough_downstream_cells: Vec<CellId>,
    /// Detailed per-slice, per-downstream-cell feedthrough routes.
    pub feedthrough_routes: Vec<FeedthroughRoute>,
    /// Aggregate feedthrough classification for this crossing edge.
    pub feedthrough: FeedthroughKind,
    /// `true` when an odd number of logical inversions occur along the crossing path.
    pub inverted: bool,
    /// Inline isolation clamp gates recognized along the boundary or parent alias path.
    pub inline_clamps: Vec<InlineClampInfo>,
    /// Source location of the port binding or assignment establishing this edge.
    pub loc: svlang::Loc,
}

/// Extracts all domain-crossing edges across the hierarchical [`StructuralGraph`]
/// using `domain_of(cell_id) -> Option<u32>`.
pub fn extract_crossings(
    graph: &StructuralGraph,
    domain_of: &dyn Fn(CellId) -> Option<u32>,
) -> Vec<CrossingEdge> {
    let mut emitter = CrossingEmitter::new(graph, domain_of);

    for pin in &graph.pins {
        let child_cell = pin.cell;
        let Some(parent_cell) = graph.cell(child_cell).parent else {
            continue;
        };
        let d_child = domain_of(child_cell);
        let d_parent = domain_of(parent_cell);
        let Some(internal_net) = pin.internal_net else {
            continue;
        };

        match pin.dir {
            Some(svlang::PortDir::Output) => {
                // Child output drives parent bindings -> trace to local parent loads and/or sibling child pins.
                for conn in &pin.external_conns {
                    let Some(pnet) = conn.parent_net else {
                        continue;
                    };
                    let mut inline_clamps = Vec::new();
                    if let Some(ic) = conn.inline_clamp {
                        inline_clamps.push(ic);
                    }
                    let sources = resolve_pure_wire_ft_upstream(
                        graph,
                        child_cell,
                        internal_net,
                        conn.pin_range,
                    )
                    .unwrap_or_else(|| {
                        vec![(child_cell, internal_net, conn.pin_range, Some(pin.id))]
                    });
                    for (src_c, src_n, src_r, src_bpin) in sources {
                        emitter.collect_downstream_from_parent_net(
                            &ParentNetOrigin {
                                src_cell: src_c,
                                d_src: domain_of(src_c),
                                src_net: src_n,
                                src_range: src_r,
                                boundary_pin: src_bpin,
                                parent_cell,
                                d_parent,
                                pnet,
                                prange: conn.parent_range,
                                loc: conn.loc,
                            },
                            &inline_clamps,
                        );
                    }
                }
            }
            Some(svlang::PortDir::Input) => {
                // Parent drives child input pin: only emit here if parent net has non-ChildPin drivers
                // (sibling ChildPin -> ChildPin crossings are handled in Output branch above so we avoid duplicates
                // and preserve exact `u_src -> u_dst` source net attribution).
                if d_parent == d_child {
                    continue;
                }
                for conn in &pin.external_conns {
                    if let Some(pnet) = conn.parent_net {
                        let pseg = graph.net(pnet);
                        let has_local_driver =
                            net_has_local_non_childpin_driver(graph, pnet, conn.parent_range);
                        // If `pseg` has drivers from `expr_deps` (e.g., `.in_sig(!iso_en & raw)`), collect clamps too.
                        let mut inline_clamps =
                            collect_clamps_on_net(graph, pnet, conn.parent_range);
                        if let Some(ic) = conn.inline_clamp {
                            inline_clamps.push(ic);
                        }
                        let init_inv = op_is_inverting(&conn.expr_op);
                        let direct = has_local_driver
                            || (pseg.drivers.is_empty()
                                && !has_blackbox_driver(graph, pnet, conn.parent_range));
                        let clamped_expr =
                            !conn.expr_deps.is_empty() && conn.inline_clamp.is_some();
                        if direct || clamped_expr {
                            emitter.push_crossing(CrossingCandidate {
                                src_net: pnet,
                                src_range: conn.parent_range,
                                dst_net: internal_net,
                                dst_range: conn.pin_range,
                                src_cell: parent_cell,
                                dst_cell: child_cell,
                                boundary_pin: Some(pin.id),
                                mid_cell: None,
                                mid_nets: Vec::new(),
                                inline_clamps,
                                loc: conn.loc,
                                initial_inv: init_inv,
                            });
                        }
                    } else if !conn.expr_deps.is_empty() {
                        for (idx, &(dep_net, dep_range)) in conn.expr_deps.iter().enumerate() {
                            let dseg = graph.net(dep_net);
                            let has_local_driver =
                                net_has_local_non_childpin_driver(graph, dep_net, dep_range);
                            if !(has_local_driver
                                || (dseg.drivers.is_empty()
                                    && !has_blackbox_driver(graph, dep_net, dep_range)))
                            {
                                continue;
                            }
                            let mut inline_clamps =
                                collect_clamps_on_net(graph, dep_net, dep_range);
                            if let Some(ic) = conn.inline_clamp {
                                inline_clamps.push(ic);
                            }
                            let op = conn.dep_ops.get(idx).unwrap_or(&conn.expr_op);
                            emitter.push_crossing(CrossingCandidate {
                                src_net: dep_net,
                                src_range: dep_range,
                                dst_net: internal_net,
                                dst_range: conn.pin_range,
                                src_cell: parent_cell,
                                dst_cell: child_cell,
                                boundary_pin: Some(pin.id),
                                mid_cell: None,
                                mid_nets: Vec::new(),
                                inline_clamps,
                                loc: conn.loc,
                                initial_inv: op_is_inverting(op),
                            });
                        }
                    }
                }
            }
            Some(svlang::PortDir::Inout) => {
                for conn in &pin.external_conns {
                    let Some(pnet) = conn.parent_net else {
                        continue;
                    };
                    if d_parent != d_child {
                        let pseg = graph.net(pnet);
                        let has_local_driver =
                            net_has_local_non_childpin_driver(graph, pnet, conn.parent_range);
                        if has_local_driver
                            || (pseg.drivers.is_empty()
                                && !has_blackbox_driver(graph, pnet, conn.parent_range))
                        {
                            let mut inline_clamps =
                                collect_clamps_on_net(graph, pnet, conn.parent_range);
                            if let Some(ic) = conn.inline_clamp {
                                inline_clamps.push(ic);
                            }
                            emitter.push_crossing(CrossingCandidate {
                                src_net: pnet,
                                src_range: conn.parent_range,
                                dst_net: internal_net,
                                dst_range: conn.pin_range,
                                src_cell: parent_cell,
                                dst_cell: child_cell,
                                boundary_pin: Some(pin.id),
                                mid_cell: None,
                                mid_nets: Vec::new(),
                                inline_clamps,
                                loc: conn.loc,
                                initial_inv: false,
                            });
                        }
                    }
                    let mut inline_clamps = Vec::new();
                    if let Some(ic) = conn.inline_clamp {
                        inline_clamps.push(ic);
                    }
                    emitter.collect_downstream_from_parent_net(
                        &ParentNetOrigin {
                            src_cell: child_cell,
                            d_src: d_child,
                            src_net: internal_net,
                            src_range: conn.pin_range,
                            boundary_pin: Some(pin.id),
                            parent_cell,
                            d_parent,
                            pnet,
                            prange: conn.parent_range,
                            loc: conn.loc,
                        },
                        &inline_clamps,
                    );
                }
            }
            None => {
                // Blackbox stub pin (undirected): infer direction from whether parent net already has a driver.
                for conn in &pin.external_conns {
                    if let Some(pnet) = conn.parent_net {
                        let pseg = graph.net(pnet);
                        let has_any_driver = pseg
                            .drivers
                            .iter()
                            .any(|drv| drv.dst_range.overlaps(conn.parent_range));
                        let has_local_driver =
                            net_has_local_non_childpin_driver(graph, pnet, conn.parent_range);
                        if has_any_driver {
                            if d_parent != d_child && has_local_driver {
                                let mut inline_clamps =
                                    collect_clamps_on_net(graph, pnet, conn.parent_range);
                                if let Some(ic) = conn.inline_clamp {
                                    inline_clamps.push(ic);
                                }
                                emitter.push_crossing(CrossingCandidate {
                                    src_net: pnet,
                                    src_range: conn.parent_range,
                                    dst_net: internal_net,
                                    dst_range: conn.pin_range,
                                    src_cell: parent_cell,
                                    dst_cell: child_cell,
                                    boundary_pin: Some(pin.id),
                                    mid_cell: None,
                                    mid_nets: Vec::new(),
                                    inline_clamps,
                                    loc: conn.loc,
                                    initial_inv: false,
                                });
                            }
                        } else {
                            let mut inline_clamps = Vec::new();
                            if let Some(ic) = conn.inline_clamp {
                                inline_clamps.push(ic);
                            }
                            emitter.collect_downstream_from_parent_net(
                                &ParentNetOrigin {
                                    src_cell: child_cell,
                                    d_src: d_child,
                                    src_net: internal_net,
                                    src_range: conn.pin_range,
                                    boundary_pin: Some(pin.id),
                                    parent_cell,
                                    d_parent,
                                    pnet,
                                    prange: conn.parent_range,
                                    loc: conn.loc,
                                },
                                &inline_clamps,
                            );
                        }
                    } else if d_parent != d_child && !conn.expr_deps.is_empty() {
                        for (idx, &(dep_net, dep_range)) in conn.expr_deps.iter().enumerate() {
                            let dseg = graph.net(dep_net);
                            let has_local_driver =
                                net_has_local_non_childpin_driver(graph, dep_net, dep_range);
                            if !(has_local_driver
                                || (dseg.drivers.is_empty()
                                    && !has_blackbox_driver(graph, dep_net, dep_range)))
                            {
                                continue;
                            }
                            let mut inline_clamps =
                                collect_clamps_on_net(graph, dep_net, dep_range);
                            if let Some(ic) = conn.inline_clamp {
                                inline_clamps.push(ic);
                            }
                            let op = conn.dep_ops.get(idx).unwrap_or(&conn.expr_op);
                            emitter.push_crossing(CrossingCandidate {
                                src_net: dep_net,
                                src_range: dep_range,
                                dst_net: internal_net,
                                dst_range: conn.pin_range,
                                src_cell: parent_cell,
                                dst_cell: child_cell,
                                boundary_pin: Some(pin.id),
                                mid_cell: None,
                                mid_nets: Vec::new(),
                                inline_clamps,
                                loc: conn.loc,
                                initial_inv: op_is_inverting(op),
                            });
                        }
                    }
                }
            }
            Some(svlang::PortDir::Ref) => {}
        }
    }

    emitter.into_edges()
}

pub(super) fn op_is_inverting(op: &ExprOpSummary) -> bool {
    matches!(
        op,
        ExprOpSummary::Invert | ExprOpSummary::UnateGate { is_inverting: true }
    )
}

fn has_blackbox_driver(graph: &StructuralGraph, pnet: NetSegId, range: BitRange) -> bool {
    let pseg = graph.net(pnet);
    let has_drv = pseg.drivers.iter().any(|d| d.dst_range.overlaps(range));
    if has_drv {
        return false;
    }
    pseg.loads.iter().any(|l| {
        l.src_range.overlaps(range) && l.dst_pin.is_some_and(|pid| graph.pin(pid).dir.is_none())
    })
}

fn collect_clamps_on_net(
    graph: &StructuralGraph,
    net: NetSegId,
    range: BitRange,
) -> Vec<InlineClampInfo> {
    let mut out = Vec::new();
    for drv in &graph.net(net).drivers {
        if drv.dst_range.overlaps(range) {
            if let Some(ic) = drv.inline_clamp {
                out.push(ic);
            }
        }
    }
    out
}
