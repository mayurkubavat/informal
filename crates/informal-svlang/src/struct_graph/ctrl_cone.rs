//! Backward control-cone tracer with a 4-valued parity lattice for isolation
//! enables (`iso_en`), retention `save`/`restore`, and power-switch controls.

use std::collections::{BTreeSet, HashMap, VecDeque};

use super::{BitRange, CellId, DriverOrigin, ExprOpSummary, NetSegId, NetSegKind, StructuralGraph};

/// 4-valued parity lattice along backward combinational control cones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Polarity {
    /// Strictly non-inverting path(s) from root driver.
    Positive,
    /// Odd number of inversions on all path(s) from root driver.
    Negative,
    /// Reconvergent paths from the same root with BOTH Positive and Negative parity.
    Mixed,
    /// Non-unate (`xor`, arithmetic, dynamic index, general mux, blackbox, unresolved).
    Unknown,
}

impl Polarity {
    /// Lattice join at reconvergent paths.
    pub fn join(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Mixed, _) | (_, Self::Mixed) => Self::Mixed,
            (Self::Positive, Self::Negative) | (Self::Negative, Self::Positive) => Self::Mixed,
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            _ => Self::Unknown,
        }
    }

    /// Invert parity (`Positive <-> Negative`, preserving `Mixed` and `Unknown`).
    pub fn invert(self) -> Self {
        match self {
            Self::Positive => Self::Negative,
            Self::Negative => Self::Positive,
            Self::Mixed => Self::Mixed,
            Self::Unknown => Self::Unknown,
        }
    }

    /// Compose accumulated parity across a combinational edge op.
    pub fn compose(self, op: &ExprOpSummary) -> Self {
        match op {
            ExprOpSummary::Identity => self,
            ExprOpSummary::Invert => self.invert(),
            ExprOpSummary::UnateGate { is_inverting } => {
                if *is_inverting {
                    self.invert()
                } else {
                    self
                }
            }
            ExprOpSummary::Mux { sel_const_true, .. } => match sel_const_true {
                Some(true) => self,
                Some(false) => self.invert(),
                None => Self::Unknown,
            },
            ExprOpSummary::Const { .. } | ExprOpSummary::Comb | ExprOpSummary::Seq => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct PolarityAcc {
    has_pos: bool,
    has_neg: bool,
    has_unk: bool,
}

impl PolarityAcc {
    fn from_polarity(p: Polarity) -> Self {
        match p {
            Polarity::Positive => Self {
                has_pos: true,
                has_neg: false,
                has_unk: false,
            },
            Polarity::Negative => Self {
                has_pos: false,
                has_neg: true,
                has_unk: false,
            },
            Polarity::Mixed => Self {
                has_pos: true,
                has_neg: true,
                has_unk: false,
            },
            Polarity::Unknown => Self {
                has_pos: false,
                has_neg: false,
                has_unk: true,
            },
        }
    }

    fn merge(&mut self, p: Polarity) {
        let other = Self::from_polarity(p);
        self.has_pos |= other.has_pos;
        self.has_neg |= other.has_neg;
        self.has_unk |= other.has_unk;
    }

    fn collapse(self) -> Polarity {
        if self.has_pos && self.has_neg {
            Polarity::Mixed
        } else if self.has_unk {
            Polarity::Unknown
        } else if self.has_pos {
            Polarity::Positive
        } else if self.has_neg {
            Polarity::Negative
        } else {
            Polarity::Unknown
        }
    }
}

/// Root driver discovered at the boundary of a backward control cone.
#[derive(Debug, Clone)]
pub struct CtrlRoot {
    /// Net segment where the backward trace terminated.
    pub net: NetSegId,
    /// Physical bit range on `net` contributing to the control cone.
    pub range: BitRange,
    /// Hierarchical cell owning `net`.
    pub cell: CellId,
    /// Collapsed 4-valued parity from `net` to the control-cone start net.
    pub polarity: Polarity,
    /// `true` if the root is driven by a sequential element (flop or latch).
    pub is_seq: bool,
    /// `true` if the root is a constant expression or supply net.
    pub is_const: bool,
    /// `true` if the root is a top-level primary input port.
    pub is_primary_input: bool,
    /// `true` if the root originates from a black-boxed cell or stub driver.
    pub is_blackbox: bool,
    /// Shortest combinational hop count from the start net to this root.
    pub hops: usize,
}

/// Backward combinational control cone traced from a control signal net.
#[derive(Debug, Clone)]
pub struct CtrlCone {
    /// Starting control net from which the backward trace began.
    pub start_net: NetSegId,
    /// Aggregate parity across all roots in the cone (`Mixed` if any path reconverges with opposite polarity).
    pub overall_polarity: Polarity,
    /// Terminal driver roots sorted by `(hops, net.0)`.
    pub roots: Vec<CtrlRoot>,
    /// Unique cells visited anywhere inside the backward control cone.
    pub cone_cells: Vec<CellId>,
    /// Unique net segments visited anywhere inside the backward control cone.
    pub cone_nets: Vec<NetSegId>,
    /// Collapsed parity from each visited net to `start_net`.
    pub net_polarities: HashMap<NetSegId, Polarity>,
    /// Distinct physical bit ranges visited on each net in the cone.
    pub net_ranges: HashMap<NetSegId, Vec<BitRange>>,
}

impl CtrlCone {
    /// Returns the parity from `target_net` to `start_net`, if `target_net` is in the cone.
    pub fn polarity_from(&self, target_net: NetSegId) -> Option<Polarity> {
        self.net_polarities.get(&target_net).copied()
    }
}

/// Traces backward along drivers from `(start_net, start_range)` across hierarchy
/// boundaries, accumulating 4-valued parity lattice labels.
pub fn trace_ctrl_cone(
    graph: &StructuralGraph,
    start_net: NetSegId,
    start_range: BitRange,
    max_depth: usize,
) -> CtrlCone {
    let mut state = ConeTraceState::default();
    let mut cone_cells_set: BTreeSet<CellId> = BTreeSet::new();
    let mut cone_nets_set: BTreeSet<NetSegId> = BTreeSet::new();
    let mut root_map: HashMap<NetSegId, CtrlRoot> = HashMap::new();

    state.enqueue(start_net, start_range, Polarity::Positive, 0);

    while let Some((cur_net, cur_range, cur_pol, depth)) = state.queue.pop_front() {
        let seg = graph.net(cur_net);
        cone_cells_set.insert(seg.cell);
        cone_nets_set.insert(cur_net);

        let is_supply = matches!(seg.kind, NetSegKind::Supply0 | NetSegKind::Supply1);
        let is_blackbox = graph.cell(seg.cell).is_blackbox;
        if seg.is_seq_state
            || is_supply
            || is_blackbox
            || seg.drivers.is_empty()
            || depth >= max_depth
        {
            record_root(
                &mut root_map,
                CtrlRoot {
                    net: cur_net,
                    range: cur_range,
                    cell: seg.cell,
                    polarity: cur_pol,
                    is_seq: seg.is_seq_state,
                    is_const: is_supply,
                    is_primary_input: false,
                    is_blackbox,
                    hops: depth,
                },
            );
            continue;
        }

        let mut pushed_any = false;
        for drv in &seg.drivers {
            if !drv.dst_range.overlaps(cur_range) {
                continue;
            }
            match &drv.origin {
                DriverOrigin::PrimaryInput(_) => {
                    record_root(
                        &mut root_map,
                        CtrlRoot {
                            net: cur_net,
                            range: cur_range,
                            cell: seg.cell,
                            polarity: cur_pol,
                            is_seq: false,
                            is_const: false,
                            is_primary_input: true,
                            is_blackbox: false,
                            hops: depth,
                        },
                    );
                    continue;
                }
                DriverOrigin::Supply => {
                    record_root(
                        &mut root_map,
                        CtrlRoot {
                            net: cur_net,
                            range: cur_range,
                            cell: seg.cell,
                            polarity: cur_pol,
                            is_seq: false,
                            is_const: true,
                            is_primary_input: false,
                            is_blackbox: false,
                            hops: depth,
                        },
                    );
                    continue;
                }
                DriverOrigin::AlwaysFf | DriverOrigin::AlwaysLatch => {
                    record_root(
                        &mut root_map,
                        CtrlRoot {
                            net: cur_net,
                            range: cur_range,
                            cell: seg.cell,
                            polarity: cur_pol,
                            is_seq: true,
                            is_const: false,
                            is_primary_input: false,
                            is_blackbox: false,
                            hops: depth,
                        },
                    );
                    continue;
                }
                DriverOrigin::Blackbox => {
                    record_root(
                        &mut root_map,
                        CtrlRoot {
                            net: cur_net,
                            range: cur_range,
                            cell: seg.cell,
                            polarity: Polarity::Unknown,
                            is_seq: false,
                            is_const: false,
                            is_primary_input: false,
                            is_blackbox: true,
                            hops: depth,
                        },
                    );
                    continue;
                }
                _ => {}
            }

            if matches!(drv.op, ExprOpSummary::Const { .. }) && drv.src_net.is_none() {
                record_root(
                    &mut root_map,
                    CtrlRoot {
                        net: cur_net,
                        range: cur_range,
                        cell: seg.cell,
                        polarity: cur_pol,
                        is_seq: false,
                        is_const: true,
                        is_primary_input: false,
                        is_blackbox: false,
                        hops: depth,
                    },
                );
                continue;
            }

            if let ExprOpSummary::Mux {
                sel: Some((sel_net, sel_range)),
                sel_const_true: Some(const_t),
            } = drv.op
            {
                let edge_pol = if const_t { cur_pol } else { cur_pol.invert() };
                state.enqueue(sel_net, sel_range, edge_pol, depth + 1);
                pushed_any = true;
                continue;
            }

            let next_pol = match &drv.op {
                ExprOpSummary::Mux {
                    sel_const_true: None,
                    ..
                } => {
                    // For a general mux `sel ? a : b`, push `a`, `b` with `cur_pol`,
                    // and `sel` with `Unknown` (non-unate select).
                    if let ExprOpSummary::Mux {
                        sel: Some((sel_net, sel_range)),
                        ..
                    } = drv.op
                    {
                        state.enqueue(sel_net, sel_range, Polarity::Unknown, depth + 1);
                        pushed_any = true;
                    }
                    cur_pol
                }
                other => cur_pol.compose(other),
            };

            if let Some(sn) = drv.src_net {
                let sr = drv
                    .src_range
                    .unwrap_or_else(|| BitRange::full(graph.net(sn).width));
                let next_range =
                    if matches!(drv.op, ExprOpSummary::Identity | ExprOpSummary::Invert)
                        && drv.dst_range.width() == sr.width()
                    {
                        if let Some(ov) = drv.dst_range.intersect(cur_range) {
                            let lo_off = ov.lo - drv.dst_range.lo;
                            let hi_off = ov.hi - drv.dst_range.lo;
                            BitRange {
                                lo: sr.lo + lo_off,
                                hi: sr.lo + hi_off,
                            }
                        } else {
                            sr
                        }
                    } else {
                        sr
                    };
                state.enqueue(sn, next_range, next_pol, depth + 1);
                pushed_any = true;
            }
            for (idx, &(dep_net, dep_range)) in drv.extra_deps.iter().enumerate() {
                if drv.src_net == Some(dep_net) && drv.src_range == Some(dep_range) {
                    continue;
                }
                let dep_pol = drv
                    .dep_ops
                    .get(idx)
                    .map(|op| cur_pol.compose(op))
                    .unwrap_or(next_pol);
                state.enqueue(dep_net, dep_range, dep_pol, depth + 1);
                pushed_any = true;
            }
        }

        if !pushed_any && !root_map.contains_key(&cur_net) {
            record_root(
                &mut root_map,
                CtrlRoot {
                    net: cur_net,
                    range: cur_range,
                    cell: seg.cell,
                    polarity: cur_pol,
                    is_seq: seg.is_seq_state,
                    is_const: is_supply,
                    is_primary_input: false,
                    is_blackbox,
                    hops: depth,
                },
            );
        }
    }

    let net_polarities: HashMap<NetSegId, Polarity> = state
        .net_acc
        .into_iter()
        .map(|(n, acc)| (n, acc.collapse()))
        .collect();

    let mut roots: Vec<CtrlRoot> = root_map.into_values().collect();
    roots.sort_by_key(|r| (r.hops, r.net.0));
    for r in &mut roots {
        if let Some(&pol) = net_polarities.get(&r.net) {
            r.polarity = pol;
        }
    }
    let has_mixed = roots.iter().any(|r| r.polarity == Polarity::Mixed)
        || net_polarities.values().any(|&p| p == Polarity::Mixed);
    let overall_polarity = if has_mixed {
        Polarity::Mixed
    } else if roots.is_empty() {
        Polarity::Positive
    } else {
        let first = roots[0].polarity;
        if roots.iter().all(|r| r.polarity == first) {
            first
        } else {
            Polarity::Unknown
        }
    };

    CtrlCone {
        start_net,
        overall_polarity,
        roots,
        cone_cells: cone_cells_set.into_iter().collect(),
        cone_nets: cone_nets_set.into_iter().collect(),
        net_polarities,
        net_ranges: state.net_ranges,
    }
}

#[derive(Default)]
struct ConeTraceState {
    net_acc: HashMap<NetSegId, PolarityAcc>,
    net_ranges: HashMap<NetSegId, Vec<BitRange>>,
    visited: HashMap<(NetSegId, BitRange, Polarity), usize>,
    queue: VecDeque<(NetSegId, BitRange, Polarity, usize)>,
}

impl ConeTraceState {
    fn enqueue(&mut self, net: NetSegId, range: BitRange, pol: Polarity, depth: usize) {
        self.net_acc.entry(net).or_default().merge(pol);
        let list = self.net_ranges.entry(net).or_default();
        if !list.contains(&range) {
            list.push(range);
        }
        let prev = self.visited.get(&(net, range, pol)).copied();
        if prev.is_none_or(|d| depth < d) {
            self.visited.insert((net, range, pol), depth);
            self.queue.push_back((net, range, pol, depth));
        }
    }
}

fn record_root(root_map: &mut HashMap<NetSegId, CtrlRoot>, root: CtrlRoot) {
    root_map
        .entry(root.net)
        .and_modify(|e| {
            e.polarity = e.polarity.join(root.polarity);
            e.is_seq |= root.is_seq;
            e.is_const |= root.is_const;
            e.is_primary_input |= root.is_primary_input;
            e.is_blackbox |= root.is_blackbox;
            e.hops = e.hops.min(root.hops);
        })
        .or_insert(root);
}
