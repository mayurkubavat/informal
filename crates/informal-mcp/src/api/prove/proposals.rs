//! AI proposal lifecycle handlers (`proposal_add`, `proposal_list`,
//! `proposal_undo`, `proposals`, and human approval via `decide`) implementing
//! decision D17 provenance tagging and rollback semantics.

use crate::api::{err, opt_str, opt_u64, req_str, Api, ApiError, Mode, Proposal, Reply};
use crate::diagnose;
use informal_fpv::{Kind, Session, Shell};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;

impl Api {
    pub(in crate::api) fn proposal_add(&self, args: &Value) -> Reply {
        self.changing()?;
        let kind = req_str(args, "kind")?;
        let rationale = req_str(args, "rationale")?;
        let name = opt_str(args, "name")?;
        let text = match kind.as_str() {
            "assume" | "assert" | "cover" => req_str(args, "expr")?,
            "cut_point" => req_str(args, "signal")?,
            _ => {
                return Err(err(
                    "arguments",
                    "kind must be assume, assert, cover or cut_point",
                ))
            }
        };
        self.propose(Proposal {
            id: 0,
            kind,
            name,
            text,
            rationale,
            state: "pending".into(),
            error: None,
        })
    }

    /// Check a proposal against the session and record it: applied at once
    /// in automatic mode, pending otherwise. One that the session rejects
    /// is not recorded.
    pub(in crate::api) fn propose(&self, mut p: Proposal) -> Reply {
        let auto = self.opts.mode == Mode::Auto;
        let long = p.kind == "command";
        let p = self.on_shell(long, move |sh| {
            if auto {
                apply(sh, &mut p)?;
                p.state = "applied".into();
            } else {
                check(&sh.session.borrow(), &p)?;
            }
            Ok(p)
        })??;
        let mut i = self.state.inner.lock().unwrap();
        i.next_id += 1;
        let p = Proposal { id: i.next_id, ..p };
        i.proposals.push(p.clone());
        Ok(json!({"schema": "informal.proposal/1", "proposal": p}))
    }

    pub(in crate::api) fn proposal_list(&self, args: &Value) -> Reply {
        let state = opt_str(args, "state")?;
        // An applied proposal whose property or cut point the session no
        // longer has (`clear -all`, a new elaboration) is gone.
        let applied: Vec<Proposal> = {
            let i = self.state.inner.lock().unwrap();
            i.proposals
                .iter()
                .filter(|p| p.state == "applied")
                .cloned()
                .collect()
        };
        if !applied.is_empty() {
            let gone: Vec<u32> = self.on_shell(false, move |sh| {
                let s = sh.session.borrow();
                applied
                    .iter()
                    .filter(|p| match p.kind.as_str() {
                        "command" => false,
                        "cut_point" => !s.tasks.iter().any(|t| t.ai_stopats.contains(&p.text)),
                        _ => !s
                            .props
                            .iter()
                            .any(|q| q.ai && Some(&q.name) == p.name.as_ref()),
                    })
                    .map(|p| p.id)
                    .collect()
            })?;
            let mut i = self.state.inner.lock().unwrap();
            for p in i.proposals.iter_mut().filter(|p| gone.contains(&p.id)) {
                p.state = "gone".into();
            }
        }
        let i = self.state.inner.lock().unwrap();
        let list: Vec<&Proposal> = i
            .proposals
            .iter()
            .filter(|p| state.as_deref().is_none_or(|s| p.state == s))
            .collect();
        Ok(
            json!({"schema": "informal.proposals/1", "mode": self.opts.mode.label(), "proposals": list}),
        )
    }

    /// Take back one proposal (`id`) or every pending and applied one: a
    /// pending one is withdrawn, an applied one is removed from the
    /// session, and the results found with it in the model are reset.
    pub(in crate::api) fn proposal_undo(&self, args: &Value) -> Reply {
        self.changing()?;
        let id = opt_u64(args, "id")?.map(|i| i as u32);
        let targets: Vec<Proposal> = {
            let i = self.state.inner.lock().unwrap();
            let live = |p: &&Proposal| p.state == "pending" || p.state == "applied";
            match id {
                None => i.proposals.iter().filter(live).cloned().collect(),
                Some(id) => {
                    let p = i
                        .proposals
                        .iter()
                        .find(|p| p.id == id)
                        .ok_or_else(|| err("not_found", format!("no proposal {id}")))?;
                    if !live(&p) {
                        return Err(err("rejected", format!("proposal {id} is {}", p.state)));
                    }
                    if p.kind == "command" && p.state == "applied" {
                        return Err(err("rejected", "a Tcl command that ran cannot be undone"));
                    }
                    vec![p.clone()]
                }
            }
        };
        // Last added first, so each removal finds the session as it left it.
        let work: Vec<Proposal> = targets
            .iter()
            .rev()
            .filter(|p| p.state == "applied" && p.kind != "command")
            .cloned()
            .collect();
        let (removed, reset) = self.on_shell(false, move |sh| {
            let mut s = sh.session.borrow_mut();
            let (mut removed, mut reset) = (Vec::new(), Vec::new());
            for p in &work {
                let r = match p.kind.as_str() {
                    "cut_point" => s.remove_ai_cut_point(&p.text),
                    _ => s.remove_ai_property(p.name.as_deref().unwrap_or_default()),
                };
                // Already gone with a cleared session: nothing to remove.
                reset.extend(r.unwrap_or_default());
                removed.push(p.id);
            }
            reset.sort();
            reset.dedup();
            (removed, reset)
        })?;
        let mut i = self.state.inner.lock().unwrap();
        let mut undone = Vec::new();
        for p in i.proposals.iter_mut() {
            if !targets.iter().any(|t| t.id == p.id) {
                continue;
            }
            p.state = match p.state.as_str() {
                "pending" => "withdrawn".into(),
                _ if removed.contains(&p.id) => "undone".into(),
                _ => continue,
            };
            undone.push(p.id);
        }
        Ok(json!({"schema": "informal.undo/1", "undone": undone, "reset": reset}))
    }

    /// The proposals as recorded, for the front end that shows them.
    pub fn proposals(&self) -> Vec<Proposal> {
        self.state.inner.lock().unwrap().proposals.clone()
    }

    /// A person's answer to a pending proposal: apply it, or reject it.
    /// Not a tool: only the front end a person works in calls it.
    pub fn decide(&self, id: u32, accept: bool) -> Reply {
        let mut p = {
            let i = self.state.inner.lock().unwrap();
            let p = i.proposals.iter().find(|p| p.id == id);
            p.cloned()
                .ok_or_else(|| err("not_found", format!("no proposal {id}")))?
        };
        if p.state != "pending" {
            return Err(err("rejected", format!("proposal {id} is {}", p.state)));
        }
        if accept {
            let long = p.kind == "command";
            let _held = if long { Some(self.begin_long()?) } else { None };
            p = self.on_shell(long, move |sh| {
                match apply(sh, &mut p) {
                    Ok(()) => p.state = "applied".into(),
                    Err(e) => {
                        p.state = "failed".into();
                        p.error = Some(e.message);
                    }
                }
                p
            })?;
        } else {
            p.state = "rejected".into();
        }
        let mut i = self.state.inner.lock().unwrap();
        if let Some(q) = i.proposals.iter_mut().find(|q| q.id == id) {
            *q = p.clone();
        }
        drop(i);
        self.changed("decide");
        Ok(json!({"schema": "informal.proposal/1", "proposal": p}))
    }
}

/// What applying `p` would reject, without changing the session.
pub(super) fn check(s: &Session, p: &Proposal) -> Result<(), ApiError> {
    match p.kind.as_str() {
        "command" => Ok(()),
        "cut_point" => match s.cut_point(&p.text) {
            Ok(cut) if s.stopats_of(&s.current_task).contains(&cut) => {
                Err(err("rejected", format!("`{cut}` is already a cut point"))
                    .with_tool("session_summary"))
            }
            Ok(_) => Ok(()),
            Err(msg) => {
                let sigs = diagnose::all_signal_paths(&s.design.hierarchy);
                let cands = diagnose::closest_matches(&p.text, sigs.iter().map(String::as_str), 3);
                Err(err("rejected", msg)
                    .with_tool("design_hierarchy")
                    .with_hint("Use a signal name from design_hierarchy or property_cone.")
                    .with_candidates(cands))
            }
        },
        _ => s.check_property(p.name.as_deref(), &p.text).map_err(|msg| {
            let sigs = diagnose::all_signal_paths(&s.design.hierarchy);
            let mut cands = Vec::new();
            for id in diagnose::expr_identifiers(&p.text) {
                for m in diagnose::closest_matches(&id, sigs.iter().map(String::as_str), 2) {
                    if !cands.contains(&m) {
                        cands.push(m);
                    }
                }
            }
            cands.truncate(4);
            err("rejected", msg)
                .with_tool("design_hierarchy")
                .with_hint("Check signal names against design_hierarchy and SVA operator syntax.")
                .with_candidates(cands)
        }),
    }
}

/// Make the change, tagged AI-added.
fn apply(sh: &Shell, p: &mut Proposal) -> Result<(), ApiError> {
    let rejected = |e: String| err("rejected", e);
    match p.kind.as_str() {
        "command" => {
            sh.session.borrow().stop.store(false, Ordering::SeqCst);
            sh.eval(&p.text).map_err(|e| rejected(e.message))?;
        }
        "cut_point" => {
            p.text = sh
                .session
                .borrow_mut()
                .add_ai_cut_point(&p.text)
                .map_err(rejected)?;
        }
        kind => {
            let kind = match kind {
                "assume" => Kind::Assume,
                "cover" => Kind::Cover,
                _ => Kind::Assert,
            };
            let mut s = sh.session.borrow_mut();
            p.name = Some(
                s.add_ai_property(kind, p.name.clone(), &p.text)
                    .map_err(rejected)?,
            );
        }
    }
    Ok(())
}
