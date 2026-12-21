//! Three-pass builder constructing [`StructuralGraph`] from `svlang::ElaboratedDesign`.
//!
//! - **Pass 1 (`alloc_cell_recursive`)**: allocates cells, packed/unpacked nets,
//!   ports, pins, and blackbox stubs without flattening instance hierarchy.
//! - **Pass 2 (`stitch_port_conns`)**: binds child pins to parent net expressions
//!   and installs corresponding `DriverEdge` / `LoadEdge` records.
//! - **Pass 3 (`collect_instance_items`)**: walks supply nets, initializers,
//!   continuous assignments, gates, UDPs, net aliases, and procedural blocks.

mod stitch;

use std::collections::{BTreeSet, HashMap};

use svlang::semantic::{ElaboratedDesign, InstanceId, PortDir, RtlType, SymbolId, SymbolKind};
use svlang::syntax::Tree;
use svlang::Loc;

use super::{
    normalize_query_path, normalize_sv_leaf, BitRange, CellId, CellNode, DriverEdge, DriverOrigin,
    ExprOpSummary, InlineClampInfo, NetSegId, NetSegKind, NetSegment, PinId, PinNode,
    StructuralGraph,
};

pub(crate) struct Builder<'a> {
    pub(crate) trees: &'a [Tree],
    pub(crate) design: &'a ElaboratedDesign,
    pub(crate) graph: StructuralGraph,
    pub(crate) unpacked_field_nets: HashMap<(SymbolId, String), NetSegId>,
    pub(crate) unpacked_elem_nets: HashMap<(SymbolId, i128), NetSegId>,
}

/// Parameters for inserting a coupled [`DriverEdge`] and [`super::LoadEdge`] pair.
pub(crate) struct DriverLoadSpec {
    pub(crate) dst_net: NetSegId,
    pub(crate) dst_range: BitRange,
    pub(crate) src_net: Option<NetSegId>,
    pub(crate) src_range: Option<BitRange>,
    pub(crate) origin: DriverOrigin,
    pub(crate) op: ExprOpSummary,
    pub(crate) load_op: Option<ExprOpSummary>,
    pub(crate) extra_deps: Vec<(NetSegId, BitRange)>,
    pub(crate) dep_ops: Vec<ExprOpSummary>,
    pub(crate) inline_clamp: Option<InlineClampInfo>,
    pub(crate) dst_pin: Option<PinId>,
    pub(crate) loc: Loc,
}

struct SymbolNetCtx {
    cid: CellId,
    sid: SymbolId,
    kind: NetSegKind,
    packed_bounds: Option<(i128, i128)>,
    loc: Loc,
    is_root_sym: bool,
    is_top: bool,
}

struct NewNetSpec {
    cell: CellId,
    symbol: Option<SymbolId>,
    name: String,
    full_path: String,
    upf_path: String,
    width: u32,
    packed_bounds: Option<(i128, i128)>,
    kind: NetSegKind,
    loc: Loc,
}

struct NewPinSpec {
    cell: CellId,
    symbol: Option<SymbolId>,
    name: String,
    upf_path: String,
    width: u32,
    packed_bounds: Option<(i128, i128)>,
    dir: Option<PortDir>,
    internal_net: Option<NetSegId>,
    loc: Loc,
}

pub(crate) fn build_structural_graph(
    trees: &[Tree],
    design: &ElaboratedDesign,
    top: Option<&str>,
) -> StructuralGraph {
    let mut selected_tops = Vec::new();
    if let Some(t) = top {
        for &tid in &design.tops {
            let inst = design.instance(tid);
            if inst.definition == t || inst.name == t {
                selected_tops.push(tid);
            }
        }
    }
    if selected_tops.is_empty() {
        selected_tops = design.tops.clone();
    }
    let top_names: Vec<String> = selected_tops
        .iter()
        .map(|&id| normalize_sv_leaf(&design.instance(id).name))
        .collect();

    let mut b = Builder {
        trees,
        design,
        graph: StructuralGraph {
            files: design.files.clone(),
            top_names,
            tops: Vec::new(),
            cells: Vec::new(),
            pins: Vec::new(),
            nets: Vec::new(),
            cell_by_path: HashMap::new(),
            cell_by_upf: HashMap::new(),
            net_by_path: HashMap::new(),
            net_by_upf: HashMap::new(),
            sym_to_net: HashMap::new(),
            pin_by_upf: HashMap::new(),
            inst_to_cell: HashMap::new(),
        },
        unpacked_field_nets: HashMap::new(),
        unpacked_elem_nets: HashMap::new(),
    };

    for tid in selected_tops {
        let cid = b.alloc_cell_recursive(tid, None);
        b.graph.tops.push(cid);
    }

    b.stitch_port_conns();
    b.collect_instance_items();
    b.graph
}

impl<'a> Builder<'a> {
    fn alloc_cell_recursive(&mut self, inst_id: InstanceId, parent: Option<CellId>) -> CellId {
        let inst = self.design.instance(inst_id);
        let cid = CellId(self.graph.cells.len() as u32);
        let is_top = parent.is_none();
        let norm_name = normalize_sv_leaf(&inst.name);
        let upf_path = match parent {
            None => String::new(),
            Some(pid) => join_upf(&self.graph.cells[pid.0 as usize].upf_path, &inst.name),
        };

        self.graph.cells.push(CellNode {
            id: cid,
            inst_id: Some(inst_id),
            parent,
            children: Vec::new(),
            name: norm_name,
            raw_name: inst.name.clone(),
            path: inst.path.clone(),
            upf_path: upf_path.clone(),
            module: inst.definition.clone(),
            is_top,
            is_interface: inst.is_interface,
            is_checker: inst.is_checker,
            is_blackbox: inst.is_blackbox_stub,
            is_bound: inst.is_bound,
            pins: Vec::new(),
            nets: Vec::new(),
            flops: Vec::new(),
            latches: Vec::new(),
            loc: inst.loc,
        });
        self.graph.inst_to_cell.insert(inst_id, cid);
        self.graph.cell_by_path.insert(inst.path.clone(), cid);
        self.graph
            .cell_by_upf
            .insert(normalize_query_path(&inst.path), cid);
        self.graph.cell_by_upf.insert(upf_path.clone(), cid);

        if let Some(pid) = parent {
            self.graph.cells[pid.0 as usize].children.push(cid);
        }

        for &sid in &inst.symbols {
            let sym = self.design.symbol(sid);
            if matches!(sym.kind, SymbolKind::Param { .. } | SymbolKind::Genvar)
                || matches!(
                    sym.ty,
                    RtlType::Event
                        | RtlType::Void
                        | RtlType::NonSynthesizable(_)
                        | RtlType::Interface { .. }
                )
            {
                continue;
            }
            let base_kind = match &sym.kind {
                SymbolKind::Port { dir, .. } => NetSegKind::Port(*dir),
                SymbolKind::Var => NetSegKind::Var,
                SymbolKind::Net { net_type } => match net_type.as_str() {
                    "supply0" => NetSegKind::Supply0,
                    "supply1" => NetSegKind::Supply1,
                    _ => NetSegKind::Wire,
                },
                SymbolKind::Param { .. } | SymbolKind::Genvar => continue,
            };
            self.alloc_symbol_nets(
                &SymbolNetCtx {
                    cid,
                    sid,
                    kind: base_kind,
                    packed_bounds: sym.packed_bounds,
                    loc: sym.loc,
                    is_root_sym: true,
                    is_top,
                },
                &sym.ty,
                &sym.rel_path,
                &sym.full_path,
            );
        }

        if inst.is_blackbox_stub && inst.ports.is_empty() {
            let mut seen_names = BTreeSet::new();
            for conn in &inst.port_conns {
                if conn.wildcard {
                    continue;
                }
                let pname = conn
                    .port_name
                    .as_deref()
                    .map(normalize_sv_leaf)
                    .unwrap_or_else(|| format!("port_{}", conn.arg_index));
                if !seen_names.insert(pname.clone()) {
                    continue;
                }
                let full_path = format!("{}.{pname}", inst.path);
                let upf_p = join_upf(&upf_path, &pname);
                let nid = self.push_net(NewNetSpec {
                    cell: cid,
                    symbol: None,
                    name: pname.clone(),
                    full_path,
                    upf_path: upf_p.clone(),
                    width: 1,
                    packed_bounds: None,
                    kind: NetSegKind::BlackboxStub,
                    loc: conn.loc,
                });
                self.push_pin(NewPinSpec {
                    cell: cid,
                    symbol: None,
                    name: pname,
                    upf_path: upf_p,
                    width: 1,
                    packed_bounds: None,
                    dir: None,
                    internal_net: Some(nid),
                    loc: conn.loc,
                });
            }
        }

        for ch_id in inst.children.clone() {
            self.alloc_cell_recursive(ch_id, Some(cid));
        }
        cid
    }

    fn alloc_symbol_nets(
        &mut self,
        ctx: &SymbolNetCtx,
        ty: &RtlType,
        rel_name: &str,
        full_path: &str,
    ) {
        if let Some(w) = ty.bit_width() {
            let width = w.max(1);
            let cell_upf = &self.graph.cells[ctx.cid.0 as usize].upf_path;
            let leaf_upf = if rel_name.starts_with('\\') {
                normalize_sv_leaf(rel_name)
            } else {
                normalize_query_path(rel_name)
            };
            let upf_p = if cell_upf.is_empty() {
                leaf_upf
            } else if leaf_upf.is_empty() {
                cell_upf.clone()
            } else {
                format!("{cell_upf}/{leaf_upf}")
            };
            let nid = self.push_net(NewNetSpec {
                cell: ctx.cid,
                symbol: ctx.is_root_sym.then_some(ctx.sid),
                name: rel_name.to_string(),
                full_path: full_path.to_string(),
                upf_path: upf_p.clone(),
                width,
                packed_bounds: ctx.packed_bounds,
                kind: ctx.kind,
                loc: ctx.loc,
            });
            if ctx.is_root_sym {
                self.graph.sym_to_net.insert(ctx.sid, nid);
                if let NetSegKind::Port(dir) = ctx.kind {
                    let pid = self.push_pin(NewPinSpec {
                        cell: ctx.cid,
                        symbol: Some(ctx.sid),
                        name: rel_name.to_string(),
                        upf_path: upf_p,
                        width,
                        packed_bounds: ctx.packed_bounds,
                        dir: Some(dir),
                        internal_net: Some(nid),
                        loc: ctx.loc,
                    });
                    if ctx.is_top && matches!(dir, PortDir::Input | PortDir::Inout) {
                        self.graph.nets[nid.0 as usize].drivers.push(DriverEdge {
                            dst_range: BitRange::full(width),
                            src_net: None,
                            src_range: None,
                            origin: DriverOrigin::PrimaryInput(pid),
                            op: ExprOpSummary::Identity,
                            extra_deps: Vec::new(),
                            dep_ops: Vec::new(),
                            inline_clamp: None,
                            loc: ctx.loc,
                        });
                    }
                }
            }
            return;
        }
        match ty {
            RtlType::UnpackedStruct { fields, .. } => {
                let child_ctx = SymbolNetCtx {
                    packed_bounds: None,
                    is_root_sym: false,
                    is_top: false,
                    ..*ctx
                };
                for (fname, fty) in fields {
                    let prev_len = self.graph.nets.len();
                    self.alloc_symbol_nets(
                        &child_ctx,
                        fty,
                        &format!("{rel_name}.{fname}"),
                        &format!("{full_path}.{fname}"),
                    );
                    if self.graph.nets.len() > prev_len {
                        self.unpacked_field_nets
                            .insert((ctx.sid, fname.clone()), NetSegId(prev_len as u32));
                    }
                }
            }
            RtlType::UnpackedArray { elem, dims } if dims.len() == 1 && elem.is_packed() => {
                let (l, r) = dims[0];
                let cnt = (l - r).unsigned_abs().saturating_add(1);
                if cnt > 64 {
                    let w = elem.bit_width().unwrap_or(1).max(1);
                    let cell_upf = &self.graph.cells[ctx.cid.0 as usize].upf_path;
                    let leaf_upf = if rel_name.starts_with('\\') {
                        normalize_sv_leaf(rel_name)
                    } else {
                        normalize_query_path(rel_name)
                    };
                    let upf_p = if cell_upf.is_empty() {
                        leaf_upf
                    } else if leaf_upf.is_empty() {
                        cell_upf.clone()
                    } else {
                        format!("{cell_upf}/{leaf_upf}")
                    };
                    let nid = self.push_net(NewNetSpec {
                        cell: ctx.cid,
                        symbol: Some(ctx.sid),
                        name: rel_name.to_string(),
                        full_path: full_path.to_string(),
                        upf_path: upf_p,
                        width: w,
                        packed_bounds: None,
                        kind: NetSegKind::Memory,
                        loc: ctx.loc,
                    });
                    self.graph.sym_to_net.insert(ctx.sid, nid);
                    return;
                }
                let lo = l.min(r);
                let hi = l.max(r).min(lo + 4095);
                let child_ctx = SymbolNetCtx {
                    packed_bounds: None,
                    is_root_sym: false,
                    is_top: false,
                    ..*ctx
                };
                for idx in lo..=hi {
                    let prev_len = self.graph.nets.len();
                    self.alloc_symbol_nets(
                        &child_ctx,
                        elem,
                        &format!("{rel_name}[{idx}]"),
                        &format!("{full_path}[{idx}]"),
                    );
                    if self.graph.nets.len() > prev_len {
                        self.unpacked_elem_nets
                            .insert((ctx.sid, idx), NetSegId(prev_len as u32));
                    }
                }
            }
            _ => {}
        }
    }

    fn push_net(&mut self, spec: NewNetSpec) -> NetSegId {
        let nid = NetSegId(self.graph.nets.len() as u32);
        let full_path = spec.full_path;
        let upf_path = spec.upf_path;
        let cell = spec.cell;
        self.graph.nets.push(NetSegment {
            id: nid,
            cell,
            symbol: spec.symbol,
            name: spec.name,
            full_path: full_path.clone(),
            upf_path: upf_path.clone(),
            width: spec.width,
            packed_bounds: spec.packed_bounds,
            kind: spec.kind,
            is_seq_state: false,
            drivers: Vec::new(),
            loads: Vec::new(),
            loc: spec.loc,
        });
        self.graph.cells[cell.0 as usize].nets.push(nid);
        self.graph.net_by_path.insert(full_path.clone(), nid);
        self.graph.net_by_upf.insert(upf_path, nid);
        self.graph
            .net_by_upf
            .entry(normalize_query_path(&full_path))
            .or_insert(nid);
        nid
    }

    fn push_pin(&mut self, spec: NewPinSpec) -> PinId {
        let pid = PinId(self.graph.pins.len() as u32);
        let upf_path = spec.upf_path;
        let cell = spec.cell;
        self.graph.pins.push(PinNode {
            id: pid,
            cell,
            symbol: spec.symbol,
            name: spec.name,
            upf_path: upf_path.clone(),
            width: spec.width,
            packed_bounds: spec.packed_bounds,
            dir: spec.dir,
            internal_net: spec.internal_net,
            external_conns: Vec::new(),
            unconnected: false,
            loc: spec.loc,
        });
        self.graph.cells[cell.0 as usize].pins.push(pid);
        self.graph.pin_by_upf.insert(upf_path, pid);
        pid
    }
}

fn join_upf(base: &str, leaf: &str) -> String {
    let nleaf = normalize_sv_leaf(leaf);
    if base.is_empty() {
        nleaf
    } else {
        format!("{base}/{nleaf}")
    }
}
