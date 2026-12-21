//! Pass 2 (port connection stitching) and Pass 3 (instance item traversal)
//! for [`Builder`], plus coupled driver/load edge insertion.

use svlang::semantic::expr::{ExprArena, ExprBinder};
use svlang::semantic::{ElabItemKind, InstanceId, PortDir, SymbolKind};

use super::super::{
    BitRange, DriverEdge, DriverOrigin, ExprOpSummary, LoadEdge, NetSegId, NetSegKind,
    PinConnBinding, PinId,
};
use super::{Builder, DriverLoadSpec};

impl<'a> Builder<'a> {
    pub(super) fn stitch_port_conns(&mut self) {
        let inst_ids: Vec<InstanceId> = self.graph.inst_to_cell.keys().copied().collect();
        for child_inst_id in inst_ids {
            let child_inst = self.design.instance(child_inst_id);
            let Some(parent_inst_id) = child_inst.parent else {
                continue;
            };
            let child_cell_id = self.graph.inst_to_cell[&child_inst_id];
            let pin_ids = self.graph.cells[child_cell_id.0 as usize].pins.clone();

            for (port_idx, pid) in pin_ids.into_iter().enumerate() {
                let pin = self.graph.pins[pid.0 as usize].clone();
                let conn_opt = child_inst
                    .port_conns
                    .iter()
                    .find(|c| c.port_name.as_deref() == Some(pin.name.as_str()))
                    .or_else(|| {
                        child_inst.port_conns.iter().find(|c| {
                            c.port_name.is_none() && !c.wildcard && c.arg_index == port_idx
                        })
                    })
                    .or_else(|| child_inst.port_conns.iter().find(|c| c.wildcard))
                    .cloned();

                let Some(conn) = conn_opt else {
                    self.graph.pins[pid.0 as usize].unconnected = true;
                    continue;
                };

                if conn.implicit_named || conn.wildcard {
                    let parent_inst = self.design.instance(parent_inst_id);
                    if let Some(psid) = parent_inst.resolve_lexical(&conn.scope_prefix, &pin.name) {
                        if let Some(&pnet) = self.graph.sym_to_net.get(&psid) {
                            let pw = self.graph.nets[pnet.0 as usize].width;
                            let eff_w = if pin.dir.is_none() {
                                let w = pw.max(1);
                                self.graph.pins[pid.0 as usize].width = w;
                                if let Some(inet) = pin.internal_net {
                                    self.graph.nets[inet.0 as usize].width = w;
                                }
                                w
                            } else {
                                pin.width.min(pw).max(1)
                            };
                            let pr = BitRange::full(eff_w);
                            let binding = PinConnBinding {
                                pin_range: pr,
                                parent_net: Some(pnet),
                                parent_range: pr,
                                expr_op: ExprOpSummary::Identity,
                                expr_deps: vec![(pnet, pr)],
                                dep_ops: vec![ExprOpSummary::Identity],
                                inline_clamp: None,
                                loc: conn.loc,
                            };
                            self.apply_pin_binding(pid, pin.dir, pin.internal_net, binding);
                        }
                    } else {
                        self.graph.pins[pid.0 as usize].unconnected = true;
                    }
                    continue;
                }

                let Some((tr, nd)) = conn.expr else {
                    self.graph.pins[pid.0 as usize].unconnected = true;
                    continue;
                };
                let mut arena = ExprArena::new();
                let eid_opt = {
                    let mut binder = ExprBinder::new(
                        self.trees,
                        self.design,
                        parent_inst_id,
                        &conn.scope_prefix,
                        &conn.gen_consts,
                        &mut arena,
                    );
                    if pin.dir == Some(PortDir::Input) {
                        if let Some(psym) = pin.symbol {
                            let port_ty = self.design.symbol(psym).ty.clone();
                            binder.bind_assigned(tr, nd, &port_ty)
                        } else {
                            binder.bind_self(tr, nd)
                        }
                    } else {
                        binder.bind_self(tr, nd)
                    }
                };
                if let Some(eid) = eid_opt {
                    let eff_w = if pin.dir.is_none() {
                        let w = arena.get(eid).ty.bit_width().unwrap_or(pin.width).max(1);
                        self.graph.pins[pid.0 as usize].width = w;
                        if let Some(inet) = pin.internal_net {
                            self.graph.nets[inet.0 as usize].width = w;
                        }
                        w
                    } else {
                        pin.width
                    };
                    let bindings =
                        self.decompose_pin_bindings(&arena, eid, BitRange::full(eff_w), conn.loc);
                    for bnd in bindings {
                        self.apply_pin_binding(pid, pin.dir, pin.internal_net, bnd);
                    }
                }
            }
        }
    }

    fn apply_pin_binding(
        &mut self,
        pid: PinId,
        dir: Option<PortDir>,
        internal_net: Option<NetSegId>,
        bnd: PinConnBinding,
    ) {
        self.graph.pins[pid.0 as usize]
            .external_conns
            .push(bnd.clone());
        let Some(inet) = internal_net else {
            return;
        };
        match dir {
            Some(PortDir::Input) => {
                if let Some(pnet) = bnd.parent_net {
                    self.add_driver_and_load(DriverLoadSpec {
                        dst_net: inet,
                        dst_range: bnd.pin_range,
                        src_net: Some(pnet),
                        src_range: Some(bnd.parent_range),
                        origin: DriverOrigin::ParentPort(pid),
                        op: bnd.expr_op,
                        load_op: None,
                        extra_deps: bnd.expr_deps,
                        dep_ops: bnd.dep_ops,
                        inline_clamp: bnd.inline_clamp,
                        dst_pin: Some(pid),
                        loc: bnd.loc,
                    });
                } else {
                    self.graph.nets[inet.0 as usize].drivers.push(DriverEdge {
                        dst_range: bnd.pin_range,
                        src_net: None,
                        src_range: None,
                        origin: DriverOrigin::ParentPort(pid),
                        op: bnd.expr_op.clone(),
                        extra_deps: bnd.expr_deps.clone(),
                        dep_ops: bnd.dep_ops.clone(),
                        inline_clamp: bnd.inline_clamp,
                        loc: bnd.loc,
                    });
                    for &(dep_n, dep_r) in &bnd.expr_deps {
                        self.graph.nets[dep_n.0 as usize].loads.push(LoadEdge {
                            src_range: dep_r,
                            dst_net: Some(inet),
                            dst_pin: Some(pid),
                            dst_range: bnd.pin_range,
                            op: bnd.expr_op.clone(),
                            loc: bnd.loc,
                        });
                    }
                }
            }
            Some(PortDir::Output) => {
                if let Some(pnet) = bnd.parent_net {
                    self.add_driver_and_load(DriverLoadSpec {
                        dst_net: pnet,
                        dst_range: bnd.parent_range,
                        src_net: Some(inet),
                        src_range: Some(bnd.pin_range),
                        origin: DriverOrigin::ChildPin(pid),
                        op: ExprOpSummary::Identity,
                        load_op: None,
                        extra_deps: Vec::new(),
                        dep_ops: Vec::new(),
                        inline_clamp: None,
                        dst_pin: None,
                        loc: bnd.loc,
                    });
                }
            }
            Some(PortDir::Inout) | None => {
                if let Some(pnet) = bnd.parent_net {
                    self.graph.nets[pnet.0 as usize].loads.push(LoadEdge {
                        src_range: bnd.parent_range,
                        dst_net: Some(inet),
                        dst_pin: Some(pid),
                        dst_range: bnd.pin_range,
                        op: ExprOpSummary::Identity,
                        loc: bnd.loc,
                    });
                    self.graph.nets[inet.0 as usize].loads.push(LoadEdge {
                        src_range: bnd.pin_range,
                        dst_net: Some(pnet),
                        dst_pin: Some(pid),
                        dst_range: bnd.parent_range,
                        op: ExprOpSummary::Identity,
                        loc: bnd.loc,
                    });
                } else {
                    for &(dep_n, dep_r) in &bnd.expr_deps {
                        self.graph.nets[dep_n.0 as usize].loads.push(LoadEdge {
                            src_range: dep_r,
                            dst_net: Some(inet),
                            dst_pin: Some(pid),
                            dst_range: bnd.pin_range,
                            op: bnd.expr_op.clone(),
                            loc: bnd.loc,
                        });
                    }
                }
            }
            Some(PortDir::Ref) => {}
        }
    }

    pub(crate) fn add_driver_and_load(&mut self, spec: DriverLoadSpec) {
        self.graph.nets[spec.dst_net.0 as usize]
            .drivers
            .push(DriverEdge {
                dst_range: spec.dst_range,
                src_net: spec.src_net,
                src_range: spec.src_range,
                origin: spec.origin,
                op: spec.op.clone(),
                extra_deps: spec.extra_deps.clone(),
                dep_ops: spec.dep_ops,
                inline_clamp: spec.inline_clamp,
                loc: spec.loc,
            });
        let effective_load_op = spec.load_op.unwrap_or(spec.op);
        if let Some(sn) = spec.src_net {
            let sr = spec
                .src_range
                .unwrap_or_else(|| BitRange::full(self.graph.nets[sn.0 as usize].width));
            self.graph.nets[sn.0 as usize].loads.push(LoadEdge {
                src_range: sr,
                dst_net: Some(spec.dst_net),
                dst_pin: spec.dst_pin,
                dst_range: spec.dst_range,
                op: effective_load_op.clone(),
                loc: spec.loc,
            });
        }
        for (dn, dr) in spec.extra_deps {
            if Some(dn) == spec.src_net {
                continue;
            }
            self.graph.nets[dn.0 as usize].loads.push(LoadEdge {
                src_range: dr,
                dst_net: Some(spec.dst_net),
                dst_pin: spec.dst_pin,
                dst_range: spec.dst_range,
                op: effective_load_op.clone(),
                loc: spec.loc,
            });
        }
    }

    pub(super) fn collect_instance_items(&mut self) {
        let inst_ids: Vec<InstanceId> = self.graph.inst_to_cell.keys().copied().collect();
        for inst_id in inst_ids {
            let inst = self.design.instance(inst_id);
            let cid = self.graph.inst_to_cell[&inst_id];
            for &sid in &inst.symbols {
                let sym = self.design.symbol(sid);
                let Some(&nid) = self.graph.sym_to_net.get(&sid) else {
                    continue;
                };
                if matches!(
                    self.graph.nets[nid.0 as usize].kind,
                    NetSegKind::Supply0 | NetSegKind::Supply1
                ) {
                    let is_zero = self.graph.nets[nid.0 as usize].kind == NetSegKind::Supply0;
                    let w = self.graph.nets[nid.0 as usize].width;
                    self.graph.nets[nid.0 as usize].drivers.push(DriverEdge {
                        dst_range: BitRange::full(w),
                        src_net: None,
                        src_range: None,
                        origin: DriverOrigin::Supply,
                        op: ExprOpSummary::Const {
                            is_zero,
                            is_all_ones: !is_zero,
                        },
                        extra_deps: Vec::new(),
                        dep_ops: Vec::new(),
                        inline_clamp: None,
                        loc: sym.loc,
                    });
                }
                if let Some((tr, init_nd)) = sym.init_node {
                    if !matches!(
                        sym.kind,
                        SymbolKind::Param { .. } | SymbolKind::Genvar | SymbolKind::Port { .. }
                    ) {
                        let mut arena = ExprArena::new();
                        let eid_opt = {
                            let mut binder = ExprBinder::new(
                                self.trees,
                                self.design,
                                inst_id,
                                &sym.init_scope_prefix,
                                &[],
                                &mut arena,
                            );
                            binder.bind_assigned(tr, init_nd, &sym.ty)
                        };
                        if let Some(eid) = eid_opt {
                            let w = self.graph.nets[nid.0 as usize].width;
                            self.emit_rhs_drivers(
                                &arena,
                                nid,
                                BitRange::full(w),
                                eid,
                                DriverOrigin::Assign,
                                sym.loc,
                            );
                        }
                    }
                }
            }
            for item in &inst.items {
                match item.kind {
                    ElabItemKind::ContinuousAssign => self.walk_continuous_assign(inst_id, item),
                    ElabItemKind::GateInst => self.walk_gate_inst(inst_id, item),
                    ElabItemKind::UdpInst => self.walk_udp_inst(inst_id, item),
                    ElabItemKind::NetAlias => self.walk_net_alias(inst_id, item),
                    ElabItemKind::ProceduralBlock => self.walk_procedural_block(inst_id, cid, item),
                    _ => {}
                }
            }
        }
    }
}
