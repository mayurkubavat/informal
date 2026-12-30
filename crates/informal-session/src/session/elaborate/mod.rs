//! Design elaboration, RTL/SVA lowering to BTOR2, and per-property model extraction
//! for [`Session`].

mod request;
pub(super) mod transforms;

#[cfg(test)]
pub(super) use transforms::inject_rtl_assert_assumptions;

use super::target_name;
use super::types::*;
use anyhow::bail;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;

struct ValidatedBlackBoxes {
    used_modules: Vec<String>,
    unused_modules: Vec<String>,
    instance_paths: Vec<String>,
}

impl Session {
    /// The COI-pruned Btor2 model property `i` is proved on: the property's
    /// backward cone with every active assumption of its task (excluding its
    /// own `assume -from_assert` helper) and this one target. Lowers the design.
    pub fn model_for(&self, i: usize) -> Result<String, String> {
        let task = &self.props[i].task;
        let (btor, _) = self.lower(task)?;
        let keep = self.check_name(i);
        let self_helpers: Vec<String> = self
            .props
            .iter()
            .filter(|p| {
                p.enabled
                    && p.kind == Kind::Assume
                    && &p.task == task
                    && p.from_assert.as_deref() == Some(keep.as_str())
            })
            .map(|p| target_name(&p.name))
            .collect();
        transforms::isolate_property_model(&btor, &keep, &self_helpers, |msg| self.log(msg))
    }

    /// Elaborates the analyzed SystemVerilog design (optionally overriding the `top` module).
    ///
    /// Stages all fallible compilation, elaboration, black-box validation, and
    /// hierarchy persistence steps before mutating `self`, so a failed elaboration
    /// preserves any prior elaborated state atomically.
    pub fn elaborate(&mut self, top: Option<String>) -> anyhow::Result<()> {
        let requested_top = top.or_else(|| self.design.top.clone());
        if self.dry_run {
            self.design.top = requested_top;
            self.elaborated = true;
            return Ok(());
        }
        if self.design.files.is_empty() {
            bail!("no design files: run analyze / read_file first");
        }
        if self.stop.load(Ordering::SeqCst) {
            bail!("stopped");
        }
        if let Some(ref lib) = self.lp.liberty {
            if let Some(fast) = informal_svlang::try_elaborate_fast_cached(
                self.fast_gate.as_ref(),
                &self.design.files,
                requested_top.as_deref(),
                lib,
            )
            .map_err(|e| anyhow::anyhow!("Gate/PG elaboration error:\n{e}"))?
            {
                let (d, top) = (fast.design.clone(), fast.top.clone());
                return self.commit_elaboration(d, top, None, Some(fast));
            }
        }
        let req = self.base_request(requested_top.clone(), false);
        let compiled = informal_svlang::compile_cached_cancel(
            self.compiled.as_ref(),
            &req,
            Some(self.stop.as_ref()),
        )
        .map_err(|e| match e.as_str() {
            "cancelled" => anyhow::anyhow!("stopped"),
            _ => anyhow::anyhow!("SystemVerilog errors:\nerror: {e}"),
        })?;
        if self.stop.load(Ordering::SeqCst) {
            bail!("stopped");
        }
        let d = informal_svlang::design_from_compiled(&compiled, &req);
        let errors: Vec<String> = d.errors().take(20).map(|e| e.to_string()).collect();
        if !errors.is_empty() {
            bail!("SystemVerilog errors:\n{}", errors.join("\n"));
        }
        let resolved_top = match requested_top {
            Some(t) => t,
            None => match d.tops.as_slice() {
                [t] => t.clone(),
                tops => bail!("cannot tell the top module (candidates: {tops:?}); use -top"),
            },
        };
        self.commit_elaboration(d, resolved_top, Some(compiled), None)
    }

    /// Runs all remaining fallible post-elaboration checks (`validate_black_boxes`
    /// and hierarchy persistence) and then atomically commits staged state into `self`.
    fn commit_elaboration(
        &mut self,
        d: informal_svlang::Design,
        resolved_top: String,
        compiled: Option<Arc<informal_svlang::CompiledDesign>>,
        fast_gate: Option<Arc<informal_svlang::FastGateDesign>>,
    ) -> anyhow::Result<()> {
        let bbox = self.validate_black_boxes(&d, &resolved_top)?;
        write_hierarchy_file(&self.workdir, &d.hierarchy)?;

        // --- Atomic commit point: infallible from here on ---
        self.design.top = Some(resolved_top);
        self.design.bbox = bbox.used_modules;
        self.design.bbox_instances = bbox.instance_paths;
        for m in bbox.unused_modules {
            self.log(&format!(
                "black box {m}: the design has no instance of that module (ignored)"
            ));
        }
        self.hierarchy = d.instances.clone();
        self.design.hierarchy = d.hierarchy.clone();
        if !d.not_lowered.is_empty() {
            self.log("NOT MODELLED: the design does not lower, so its own properties are not listed and nothing can be proved until this is resolved:");
            for line in d.not_lowered.iter().take(20) {
                self.log(&format!("  {line}"));
            }
        }
        self.rtl_properties(&d.properties);
        let design_assumes: Vec<usize> = (0..self.props.len())
            .filter(|&i| self.props[i].rtl && self.props[i].kind == Kind::Assume)
            .collect();
        let others: Vec<String> = self.tasks[1..].iter().map(|t| t.name.clone()).collect();
        for t in others {
            let _ = self.copy_into(&t, &design_assumes);
        }
        self.elab = Some(d);
        self.mark_boxed_properties();
        self.compiled = compiled;
        self.fast_gate = fast_gate;
        self.elaborated = true;
        self.lp.invalidate_design();
        self.publish_snapshot();
        Ok(())
    }

    /// List concurrent RTL properties beside command-created ones, replacing earlier RTL ones.
    fn rtl_properties(&mut self, found: &[informal_svlang::RtlProperty]) {
        self.props.retain(|p| !p.rtl);
        for f in found {
            if self.props.iter().any(|p| p.name == f.name) {
                self.log(&format!(
                    "{} in the RTL is not listed: a property of that name exists",
                    f.name
                ));
                continue;
            }
            let kind = match f.kind.as_str() {
                "assume" => Kind::Assume,
                "cover" => Kind::Cover,
                _ => Kind::Assert,
            };
            self.props.push(Property {
                name: f.name.clone(),
                kind,
                expr: f.text.clone().unwrap_or_default(),
                enabled: true,
                status: Status::Unprocessed,
                trace: None,
                source: f.file.as_ref().map(|file| SourceLoc {
                    file: file.clone(),
                    line: f.line.unwrap_or(0),
                }),
                rtl: true,
                engines: Vec::new(),
                ai: false,
                under_ai: Vec::new(),
                vacuity: None,
                witness_trace: None,
                task: EMBEDDED.to_string(),
                copy_of: None,
                bound: None,
                proof_core: None,
                from_assert: None,
                rtl_from_assert: false,
                miter_backed: false,
                macro_call: f.macro_call.clone(),
                span: f.span.clone(),
                stats: None,
                certificate: None,
            });
        }
    }

    /// Validate requested black boxes against a candidate elaborated design
    /// without mutating `self`.
    fn validate_black_boxes(
        &self,
        d: &informal_svlang::Design,
        top: &str,
    ) -> anyhow::Result<ValidatedBlackBoxes> {
        if self.design.bbox.iter().any(|m| m == top) {
            bail!("the top module {top} cannot be a black box");
        }
        let (used_modules, unused_modules) = self
            .design
            .bbox
            .iter()
            .cloned()
            .partition(|m| d.instances.iter().any(|i| &i.module == m));
        let mut instance_paths = Vec::with_capacity(self.design.bbox_instances.len());
        for p in &self.design.bbox_instances {
            let rel = p
                .strip_prefix(top)
                .and_then(|r| r.strip_prefix('.'))
                .unwrap_or(p)
                .to_string();
            if !d.instances.iter().any(|i| i.path == format!("{top}.{rel}")) {
                bail!("black box `{p}` is not an instance of {top}");
            }
            instance_paths.push(rel);
        }
        Ok(ValidatedBlackBoxes {
            used_modules,
            unused_modules,
            instance_paths,
        })
    }

    /// Mark RTL properties inside a black box as unprovable (`Status::Error`).
    fn mark_boxed_properties(&mut self) {
        let (Some(d), Some(top)) = (&self.elab, self.design.top.as_deref()) else {
            return;
        };
        let mut boxed: Vec<String> = d
            .instances
            .iter()
            .filter(|i| self.design.bbox.contains(&i.module))
            .map(|i| format!("{}.", i.path))
            .collect();
        for r in &self.design.bbox_instances {
            boxed.push(format!("{top}.{r}."));
        }
        if boxed.is_empty() {
            return;
        }
        let mut inside = Vec::new();
        for p in self.props.iter_mut() {
            if p.rtl && boxed.iter().any(|b| p.name.starts_with(b.as_str())) {
                p.status = Status::Error {
                    message: "not in the model (inside a black box)".to_string(),
                };
                inside.push(p.name.clone());
            }
        }
        if !inside.is_empty() {
            self.log(&format!(
                "{} propert{} inside black boxes cannot be proved (not in the model): {}",
                inside.len(),
                if inside.len() == 1 { "y" } else { "ies" },
                inside.join(", ")
            ));
        }
    }

    pub(super) fn lower(
        &self,
        task: &str,
    ) -> Result<(String, Vec<informal_svlang::RtlProperty>), String> {
        self.lower_opts_full(task, false, false)
            .map(|l| (l.btor2, l.properties))
    }

    pub(crate) fn lower_for_coverage(
        &self,
        task: &str,
        branch_covers: bool,
        toggle_covers: bool,
    ) -> Result<(String, Vec<informal_svlang::RtlProperty>), String> {
        self.lower_opts_full(task, branch_covers, toggle_covers)
            .map(|l| (l.btor2, l.properties))
    }

    pub(crate) fn lower_for_xprop(&self, task: &str) -> Result<informal_svlang::Lowered, String> {
        self.lower_opts_full(task, false, false)
    }

    fn lower_opts_full(
        &self,
        task: &str,
        branch_covers: bool,
        toggle_covers: bool,
    ) -> Result<informal_svlang::Lowered, String> {
        let req = self.lowering_request(task, branch_covers, toggle_covers)?;
        self.log_lowering_config(task, &req);
        if self.stop.load(Ordering::SeqCst) {
            return Err("stopped".into());
        }
        let cancel = Some(self.stop.as_ref());
        let mut l = match self.compiled.as_deref() {
            Some(c) if c.matches_request(&req) && c.is_fresh() => {
                informal_svlang::lower_from_compiled_cancel(c, &req, cancel)
            }
            _ => informal_svlang::lower_cancel(&req, cancel),
        };
        if !l.ok && l.errors.iter().any(|e| e == "cancelled") {
            return Err("stopped".into());
        }
        for n in &l.notes {
            self.log(&format!("svlang: {n}"));
        }
        if !l.ok {
            return Err(format!("svlang: {}", l.errors.join("\n")));
        }
        let btor2 = std::mem::take(&mut l.btor2);
        l.btor2 = self.apply_post_lower_transforms(task, btor2)?;
        Ok(l)
    }

    /// The Btor2 model of `task` as the engines get it (without trace-output aliases).
    pub fn task_model(&self, task: &str) -> Result<String, String> {
        Ok(informal_svlang::split_trace(&self.lower(task)?.0)
            .0
            .to_string())
    }
}

fn write_hierarchy_file(workdir: &Path, hier: &[informal_svlang::Scope]) -> anyhow::Result<()> {
    std::fs::create_dir_all(workdir)?;
    let tree = workdir.join("design.hierarchy.json");
    if hier.is_empty() {
        let _ = std::fs::remove_file(&tree);
    } else {
        std::fs::write(&tree, serde_json::to_string_pretty(hier)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::SessionSnapshot;
    use std::path::PathBuf;
    use std::sync::{atomic::AtomicUsize, Mutex};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "informal_elab_{tag}_{}_{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn failed_elaborate_preserves_prior_hierarchy_compiled_and_top_atomically() {
        let dir = temp_dir("atomic");
        let (good_sv, bad_sv) = (dir.join("good.sv"), dir.join("bad.sv"));
        std::fs::write(
            &good_sv,
            "module sub(input logic a, output logic y); assign y = a; endmodule\n\
             module good_top(input logic a, output logic y); sub u_sub(.a(a), .y(y)); endmodule\n",
        )
        .unwrap();
        std::fs::write(&bad_sv, "module broken(input logic a; syntax error !!!").unwrap();

        let mut s = Session::new(Vec::new(), dir.join("work"));
        s.design.files.push(good_sv.clone());
        s.elaborate(Some("good_top".into())).unwrap();
        let ptr = Arc::as_ptr(s.compiled.as_ref().unwrap());
        let (hier_n, inst_n) = (s.design.hierarchy.len(), s.hierarchy.len());
        assert!(hier_n > 0);

        s.design.files = vec![bad_sv];
        assert!(s.elaborate(Some("broken".into())).is_err());
        assert_eq!(s.design.top.as_deref(), Some("good_top"));
        assert_eq!(
            (s.design.hierarchy.len(), s.hierarchy.len()),
            (hier_n, inst_n)
        );
        assert_eq!(Arc::as_ptr(s.compiled.as_ref().unwrap()), ptr);

        s.design.files = vec![good_sv];
        s.design.bbox_instances = vec!["good_top.no_such_inst".into()];
        assert!(s.elaborate(Some("good_top".into())).is_err());
        assert_eq!(s.design.bbox_instances, vec!["good_top.no_such_inst"]);
        assert_eq!(Arc::as_ptr(s.compiled.as_ref().unwrap()), ptr);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_gate_enforces_black_box_validation_rtl_cleanup_and_snapshot() {
        let dir = temp_dir("fast_gate");
        let (lib_p, net_v) = (dir.join("mini.lib"), dir.join("top_pg.v"));
        std::fs::write(
            &lib_p,
            "library (mini) { cell (BUF_X1) { pg_pin (VDD) { pg_type : primary_power; }\n\
               pg_pin (VSS) { pg_type : primary_ground; } pin (A) { direction : input; }\n\
               pin (Y) { direction : output; function : \"A\"; } } }\n",
        )
        .unwrap();
        std::fs::write(
            &net_v,
            "module sub_pg(input wire VDD, input wire VSS, input wire a, output wire y);\n\
               BUF_X1 u_b(.A(a), .Y(y), .VDD(VDD), .VSS(VSS)); endmodule\n\
             module top_pg(input wire VDD, input wire VSS, input wire a, output wire y);\n\
               sub_pg u_sub(.VDD(VDD), .VSS(VSS), .a(a), .y(y)); endmodule\n",
        )
        .unwrap();

        let mut s = Session::new(Vec::new(), dir.join("work"));
        let slot = Arc::new(Mutex::new(Arc::new(SessionSnapshot::from_session(&s))));
        s.snapshot_slot = Some(slot.clone());
        crate::lp::read_liberty(&mut s, std::slice::from_ref(&lib_p)).unwrap();
        s.design.files.push(net_v);
        let stale: informal_svlang::RtlProperty =
            serde_json::from_str(r#"{"name":"old_top.stale","kind":"assert"}"#).unwrap();
        s.rtl_properties(&[stale]);

        s.design.bbox = vec!["top_pg".into()];
        assert!(s.elaborate(Some("top_pg".into())).is_err());
        assert!(!s.elaborated && s.fast_gate.is_none() && !slot.lock().unwrap().elaborated);

        s.design.bbox.clear();
        s.design.bbox_instances = vec!["top_pg.missing_inst".into()];
        assert!(s.elaborate(Some("top_pg".into())).is_err());
        assert_eq!(s.design.bbox_instances, vec!["top_pg.missing_inst"]);

        s.design.bbox = vec!["UNUSED_MOD".into()];
        s.design.bbox_instances = vec!["top_pg.u_sub".into()];
        s.elaborate(Some("top_pg".into())).unwrap();
        assert!(s.fast_gate.is_some() && s.elaborated && s.design.bbox.is_empty());
        assert_eq!(s.design.bbox_instances, vec!["u_sub"]);
        assert!(s.props.is_empty());
        let snap = slot.lock().unwrap().clone();
        assert!(snap.elaborated && snap.design.top.as_deref() == Some("top_pg"));
        assert!(!snap.hierarchy.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
