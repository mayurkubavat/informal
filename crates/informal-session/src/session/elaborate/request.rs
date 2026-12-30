//! Unified `informal_svlang::Request` construction, name/clock/cut validation,
//! and lowering configuration diagnostics for [`Session`].

use super::super::types::*;
use super::super::{has_leading_clock, target_name};

impl Session {
    /// Builds the shared [`informal_svlang::Request`] fields used identically by
    /// both [`Session::elaborate`] and [`Session::lower_opts_full`].
    ///
    /// When `already_relative` is `true` (post-elaboration, after
    /// `validate_black_boxes` has stripped a single leading `<top>.`), each
    /// entry in `design.bbox_instances` is prefixed with `<top>.` directly so a
    /// child instance sharing the top module's name (e.g. `dut.dut.u_leaf`) is
    /// never stripped a second time.
    pub(super) fn base_request(
        &self,
        top: Option<String>,
        already_relative: bool,
    ) -> informal_svlang::Request {
        let top_ref = top.as_deref().unwrap_or("");
        let black_box_instances = self
            .design
            .bbox_instances
            .iter()
            .map(|inst| {
                if top_ref.is_empty() {
                    inst.clone()
                } else if already_relative {
                    format!("{top_ref}.{inst}")
                } else if let Some(rel) =
                    inst.strip_prefix(top_ref).and_then(|r| r.strip_prefix('.'))
                {
                    format!("{top_ref}.{rel}")
                } else {
                    format!("{top_ref}.{inst}")
                }
            })
            .collect();
        informal_svlang::Request {
            files: self.design.files.clone(),
            defines: self.design.defines.clone(),
            incdirs: self.design.incdirs.clone(),
            library_dirs: self.design.library_dirs.clone(),
            library_files: self.design.library_files.clone(),
            library_exts: self.design.library_exts.clone(),
            top,
            params: self.design.params.clone(),
            black_box_modules: self.design.bbox.clone(),
            black_box_instances,
            bbox_mul_width: self.design.bbox_mul,
            bbox_array_words: self.design.bbox_a,
            bbox_array_bits: self.design.bbox_a_bits,
            blast_max_bits: self.blast_max_bits,
            trace_outputs: false,
            skip_initial_checks: self.design.skip_initial_checks,
            verify_initial_checks: self.design.verify_initial_checks,
            isunknown_is_false: self.design.isunknown_is_false,
            strict_isunknown: self.design.strict_isunknown,
            strict_case_eq: self.design.strict_case_eq,
            transparent_async_reset: self.transparent_async_reset,
            ..Default::default()
        }
    }

    /// Builds a full lowering [`informal_svlang::Request`] for `task` on top of
    /// [`Self::base_request`], adding clocks, reset, cuts, bound command
    /// properties, memory-blast exclusions, and cover options.
    pub(super) fn lowering_request(
        &self,
        task: &str,
        branch_covers: bool,
        toggle_covers: bool,
    ) -> Result<informal_svlang::Request, String> {
        let top_prefix = self
            .design
            .top
            .as_deref()
            .map(|t| format!("{t}."))
            .unwrap_or_default();
        let blast_exclude: Vec<String> = self
            .memory_abstractions
            .iter()
            .map(|m| {
                if !top_prefix.is_empty() && !m.signal.starts_with(&top_prefix) {
                    format!("{top_prefix}{}", m.signal)
                } else {
                    m.signal.clone()
                }
            })
            .collect();
        let mut req = self.base_request(self.design.top.clone(), self.elaborated);
        // Appends named outputs for combinational nets after
        // informal_svlang::TRACE_MARKER: engines get the text before it
        // (unchanged), the trace replay all of it.
        req.trace_outputs = true;
        req.cut_points = self.cut_points(task);
        req.properties = self.bound_properties(task)?;
        req.clocks = self
            .clocks
            .iter()
            .map(|c| (c.signal.clone(), c.factor, c.phase))
            .collect();
        req.async_clock_groups = self.async_clock_groups.clone();
        req.async_progress = self.async_progress;
        req.cover_targets = true;
        req.precondition_covers = self.preconditions && !branch_covers && !toggle_covers;
        req.witness_covers =
            (self.witnesses || self.effort == Effort::Max) && !branch_covers && !toggle_covers;
        req.blast_exclude = blast_exclude;
        req.branch_covers = branch_covers;
        req.toggle_covers = toggle_covers;
        req.reset = self.reset.clone();
        req.non_resettable_regs = self.non_resettable_regs;
        req.tick = self.tick_reset();
        Ok(req)
    }

    /// Emits user-visible provenance notes for active lowering relaxations,
    /// black boxes, and cut points on `req`.
    pub(super) fn log_lowering_config(&self, task: &str, req: &informal_svlang::Request) {
        if let Some(w) = req.bbox_mul_width {
            self.log(&format!("elaborate -bbox_mul {w}: variable-by-variable multipliers/dividers of width >= {w} are free cuts in this model"));
        }
        if let Some(n) = req.bbox_array_words {
            self.log(&format!("elaborate -bbox_a {n}: memories of >= {n} words have free read ports in this model"));
        }
        if let Some(bits) = req.bbox_array_bits {
            self.log(&format!("elaborate -bbox_a_bits {bits}: memories of >= {bits} total bits have free read ports in this model"));
        }
        // What the user chose to leave out is said with every model.
        if req.skip_initial_checks {
            self.log("set_lowering skip_initial_checks is on: assertions in initial blocks that check a signal at time zero are left out of this model");
        }
        match (req.strict_isunknown, req.isunknown_is_false, req.strict_case_eq) {
            (false, true, false) => self.log("set_lowering isunknown_is_false is on: $isunknown is 0 and ===/!== against X/Z literals are 0/1 in this model"),
            (false, true, true) => self.log("set_lowering isunknown_is_false and strict_case_eq are on: $isunknown is 0; all 4-state ===/!== comparisons are rejected"),
            (false, false, true) => self.log("set_lowering strict_case_eq is on: all 4-state ===/!== comparisons are rejected"),
            (true, _, true) => self.log("set_lowering strict_isunknown and strict_case_eq are on: all 4-state $isunknown calls and ===/!== comparisons are rejected"),
            (true, true, false) => self.log("set_lowering strict_isunknown is on (overriding isunknown_is_false for $isunknown): all 4-state $isunknown calls are rejected; ===/!== against X/Z literals are 0/1"),
            (true, false, false) => self.log("set_lowering strict_isunknown is on: all 4-state $isunknown calls (including SVA properties) are rejected"),
            (false, false, false) => {}
        }
        if !(req.black_box_modules.is_empty() && req.black_box_instances.is_empty()) {
            self.log(&format!(
                "black boxes in this model (outputs free, contents not modelled): {}. A proof holds for the design; a counterexample may use output values the boxed logic cannot produce",
                self.design
                    .bbox
                    .iter()
                    .chain(&self.design.bbox_instances)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !req.cut_points.is_empty() {
            let cuts = self.stopats_of(task);
            let of = match task {
                EMBEDDED => String::new(),
                t => format!(" of task {t}"),
            };
            self.log(&format!(
                "{} cut point(s) (stopat){of} are free in this model: {}. A proof holds for the design; a counterexample may use values the design cannot produce there",
                cuts.len(),
                cuts.join(", ")
            ));
        }
    }

    /// With the elaborated design view, reject names the top module does
    /// not declare (typos would otherwise become implicit nets that make a
    /// property vacuous).
    pub(in super::super) fn check_names(&self, expr: &str) -> Result<(), String> {
        if let (Some(d), Some(top)) = (&self.elab, &self.design.top) {
            let unknown = d.unknown_names(top, expr);
            if !unknown.is_empty() {
                return Err(format!(
                    "unknown name(s) in module {top}: {}",
                    unknown.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// With the elaborated design view, reject a reset expression or clock
    /// that names a signal the top module does not declare. (Unchecked, a
    /// typo would leave the real reset free and give a wrong verdict.)
    #[doc(hidden)]
    pub fn check_reset_and_clocks(&self) -> Result<(), String> {
        if let Some(r) = &self.reset {
            self.check_names(r)
                .map_err(|e| format!("reset {{{r}}}: {e}"))?;
        }
        for c in &self.clocks {
            self.check_names(&c.signal)
                .map_err(|e| format!("clock {}: {e}", c.signal))?;
        }
        for group in &self.async_clock_groups {
            for sig in group {
                self.check_names(sig)
                    .map_err(|e| format!("clock -async {sig}: {e}"))?;
            }
        }
        Ok(())
    }

    /// `stopat`: the path of a signal to cut, from the top module (a
    /// leading `<top>.` is accepted). After elaboration the name must be a
    /// signal of the design; before it, the check happens at prove.
    pub fn cut_point(&self, name: &str) -> Result<String, String> {
        let top = self.design.top.as_deref().unwrap_or("");
        let rel = name
            .strip_prefix(top)
            .and_then(|r| r.strip_prefix('.'))
            .filter(|_| !top.is_empty())
            .unwrap_or(name);
        if let (Some(d), false) = (&self.elab, top.is_empty()) {
            let full = format!("{top}.{rel}");
            // A whole signal, or a part of one (`pkt.valid`, `mem[3]`).
            let known = d.signals.iter().filter(|s| !s.constant).any(|s| {
                full.strip_prefix(s.path.as_str())
                    .is_some_and(|r| r.is_empty() || r.starts_with(['.', '[']))
            });
            if !known {
                return Err(format!("`{name}` is not a signal of {top}"));
            }
        }
        Ok(rel.to_string())
    }

    /// `task`'s cut points as the front end wants them: full paths.
    fn cut_points(&self, task: &str) -> Vec<String> {
        let top = self.design.top.as_deref().unwrap_or("");
        self.stopats_of(task)
            .iter()
            .map(|s| format!("{top}.{s}"))
            .collect()
    }

    /// How long the reset lasts in a model that drives the clocks (a design
    /// on both clock edges, several clocks or computed clocks), where one
    /// model step is half a period of a `-factor 1` clock: until every
    /// declared clock has had a whole period, and then on to the first
    /// clock's next rising edge, so that registers on any clock and edge
    /// see the reset and the properties start with a clock cycle. With it,
    /// for each declared clock and edge, how many of its edges fall in the
    /// reset: a property on that clock and edge skips those attempts.
    pub(in super::super) fn tick_reset(&self) -> informal_svlang::TickReset {
        if self.reset.is_none() {
            return informal_svlang::TickReset::default();
        }
        // With no clock declared (a property names its own), the one clock
        // in use toggles on every step.
        let default = Clock {
            signal: String::new(),
            edge: "posedge",
            factor: 1,
            phase: 0,
        };
        let c0 = self.clocks.first().unwrap_or(&default);
        // Clock c first completes a period at step phase + 2 * factor, and
        // the first clock's n-th rising edge ends step phase0 + factor0 - 1
        // + (n - 1) * period0.
        let whole = |c: &Clock| c.phase + 2 * c.factor;
        let window = self.clocks.iter().map(whole).max().unwrap_or(whole(c0));
        let rest = window.saturating_sub(c0.phase + c0.factor);
        let cycles = rest.div_ceil(2 * c0.factor) + 1;
        let distinct = self.clocks.iter().any(|c| c.signal != c0.signal);
        // One clock: the reset ends with its first whole period, as soon as
        // its falling edge has passed.
        let steps = match distinct {
            true => c0.phase + c0.factor + (cycles - 1) * 2 * c0.factor,
            false => window,
        };
        let mut by_clock = Vec::new();
        for c in &self.clocks {
            let period = 2 * c.factor;
            let shift = (period - c.phase % period) % period;
            for (posedge, last) in [(true, c.factor - 1), (false, period - 1)] {
                let edges = (0..steps).filter(|t| (t + shift) % period == last).count();
                by_clock.push((c.signal.clone(), posedge, edges as u32));
            }
        }
        informal_svlang::TickReset {
            steps,
            cycles: if distinct { cycles } else { 1 },
            by_clock,
        }
    }

    /// True when `p` is an `assume -from_assert` helper for a top-module RTL
    /// liveness assertion whose standalone source text carries an explicit
    /// leading clock and no enclosing procedural enabling guard, so it can be
    /// recompiled directly by svlang as a command `assume property`.
    pub(super) fn is_top_rtl_liveness_helper(&self, p: &Property) -> bool {
        if !p.enabled || p.kind != Kind::Assume || !p.rtl_from_assert || p.macro_call.is_some() {
            return false;
        }
        let Some(orig) = p.from_assert.as_deref() else {
            return false;
        };
        let Some(top) = self.design.top.as_deref() else {
            return false;
        };
        let in_top = orig
            .strip_prefix(top)
            .and_then(|r| r.strip_prefix('.'))
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('.'));
        if !in_top
            || p.expr.trim().is_empty()
            || !has_leading_clock(&p.expr)
            || self.check_names(&p.expr).is_err()
        {
            return false;
        }
        self.elab.as_ref().is_some_and(|d| {
            d.properties
                .iter()
                .any(|f| target_name(&f.name) == orig && f.liveness && !f.has_proc_enable)
        })
    }

    /// The enabled properties given by command, each as the name of its
    /// check and a whole directive on its clock: its own clocking event, or
    /// the first declared clock.
    fn bound_properties(&self, task: &str) -> Result<Vec<(String, String)>, String> {
        let mut out = Vec::new();
        let given = |p: &&Property| {
            !p.rtl
                && (!p.rtl_from_assert || self.is_top_rtl_liveness_helper(p))
                && !p.miter_backed
                && p.copy_of.is_none()
                && p.enabled
                && p.task == task
        };
        for p in self.props.iter().filter(given) {
            let expr = p.expr.trim();
            let clocked = if has_leading_clock(expr) {
                expr.to_string()
            } else {
                let c = self.clocks.first().ok_or_else(|| {
                    format!(
                        "{}: no clock: declare one with `clock` / `create_clock`",
                        p.name
                    )
                })?;
                let wrap_rst = !self.async_clock_groups.is_empty()
                    && p.kind != Kind::Assume
                    && !expr.starts_with("disable");
                match (wrap_rst, &self.reset) {
                    (true, Some(rst)) => {
                        format!("@({} {}) disable iff ({rst}) ({expr})", c.edge, c.signal)
                    }
                    _ => format!("@({} {}) {expr}", c.edge, c.signal),
                }
            };
            out.push((
                target_name(&p.name),
                format!("{} property ({clocked})", p.kind.label()),
            ));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn base_request_and_lowering_request_share_all_design_fields_and_bbox_instances() {
        let mut s = Session::new(Vec::new(), PathBuf::from("/tmp/informal_req_parity"));
        s.design.files = vec![PathBuf::from("a.sv"), PathBuf::from("b.sv")];
        s.design.defines = vec![("FOO".into(), Some("1".into())), ("BAR".into(), None)];
        s.design.incdirs = vec![PathBuf::from("inc")];
        s.design.library_dirs = vec![PathBuf::from("lib_dir")];
        s.design.library_files = vec![PathBuf::from("lib.sv")];
        s.design.library_exts = vec![".sv".into()];
        s.design.top = Some("top".into());
        s.design.params = vec![("W".into(), "16".into())];
        s.design.bbox = vec!["sram_macro".into()];
        s.design.bbox_instances = vec!["u_sub".into(), "top.u_other".into()];
        s.design.bbox_mul = Some(12);
        s.design.bbox_a = Some(64);
        s.design.bbox_a_bits = Some(2048);
        s.blast_max_bits = Some(4096);
        s.design.skip_initial_checks = true;
        s.design.verify_initial_checks = false;
        s.design.isunknown_is_false = true;
        s.design.strict_isunknown = true;
        s.design.strict_case_eq = true;
        s.transparent_async_reset = false;

        let elab_req = s.base_request(s.design.top.clone(), false);
        let lower_req = s.lowering_request(EMBEDDED, false, false).unwrap();

        assert_eq!(elab_req.files, lower_req.files);
        assert_eq!(elab_req.defines, lower_req.defines);
        assert_eq!(elab_req.incdirs, lower_req.incdirs);
        assert_eq!(elab_req.library_dirs, lower_req.library_dirs);
        assert_eq!(elab_req.library_files, lower_req.library_files);
        assert_eq!(elab_req.library_exts, lower_req.library_exts);
        assert_eq!(elab_req.top, lower_req.top);
        assert_eq!(elab_req.params, lower_req.params);
        assert_eq!(elab_req.black_box_modules, lower_req.black_box_modules);
        assert_eq!(elab_req.black_box_instances, lower_req.black_box_instances);
        assert_eq!(
            elab_req.black_box_instances,
            vec!["top.u_sub".to_string(), "top.u_other".to_string()]
        );
        assert_eq!(elab_req.bbox_mul_width, lower_req.bbox_mul_width);
        assert_eq!(elab_req.bbox_array_words, lower_req.bbox_array_words);
        assert_eq!(elab_req.bbox_array_bits, lower_req.bbox_array_bits);
        assert_eq!(elab_req.blast_max_bits, lower_req.blast_max_bits);
        assert_eq!(elab_req.skip_initial_checks, lower_req.skip_initial_checks);
        assert_eq!(
            elab_req.verify_initial_checks,
            lower_req.verify_initial_checks
        );
        assert_eq!(elab_req.isunknown_is_false, lower_req.isunknown_is_false);
        assert_eq!(elab_req.strict_isunknown, lower_req.strict_isunknown);
        assert_eq!(elab_req.strict_case_eq, lower_req.strict_case_eq);
        assert_eq!(
            elab_req.transparent_async_reset,
            lower_req.transparent_async_reset
        );
        assert!(!elab_req.trace_outputs);
        assert!(lower_req.trace_outputs);
    }

    #[test]
    fn nested_same_name_instance_bbox_not_double_stripped_after_elaborate() {
        let dir =
            std::env::temp_dir().join(format!("informal_bbox_nested_top_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sv = dir.join("nested.sv");
        std::fs::write(
            &sv,
            "module leaf(input logic a, output logic y); assign y = a; endmodule\n\
             module mid(input logic a, output logic y); leaf u_leaf(.a(a), .y(y)); endmodule\n\
             module dut(input logic a, output logic y); mid dut(.a(a), .y(y)); endmodule\n",
        )
        .unwrap();

        let mut s = Session::new(Vec::new(), dir.join("work"));
        s.design.files.push(sv);
        s.design.bbox_instances = vec!["dut.dut.u_leaf".into()];
        s.elaborate(Some("dut".into())).unwrap();

        assert_eq!(s.design.bbox_instances, vec!["dut.u_leaf"]);
        let lower_req = s.lowering_request(EMBEDDED, false, false).unwrap();
        assert_eq!(lower_req.black_box_instances, vec!["dut.dut.u_leaf"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
