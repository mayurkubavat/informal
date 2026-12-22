//! Multi-worker lemma pool and cross-engine `LemmaHub` sharing for IC3.

use super::{Cube, Ic3, Import};
use informal_engine::RunContext;

/// Thread-safe append-only lemma pool shared across sibling IC3 workers.
///
/// Each entry records `(cube, frame_level, publisher_id)` where
/// `frame_level == usize::MAX` denotes a standing inductive invariant.
#[derive(Default)]
pub struct LemmaPool {
    lemmas: std::sync::Mutex<Vec<(Cube, usize, usize)>>,
    len: std::sync::atomic::AtomicUsize,
}

impl LemmaPool {
    pub(super) fn publish(&self, cube: &Cube, level: usize, id: usize) {
        let mut v = self.lemmas.lock().unwrap();
        v.push((cube.clone(), level, id));
        self.len
            .store(v.len(), std::sync::atomic::Ordering::Release);
    }
}

pub(super) struct Share {
    pub(super) pool: std::sync::Arc<LemmaPool>,
    pub(super) id: usize,
    pub(super) seen: usize,
}

impl<'g> Ic3<'g> {
    /// Publish this IC3's lemmas to `pool` as worker `id` and import lemmas
    /// published by sibling workers.
    pub fn share(&mut self, pool: std::sync::Arc<LemmaPool>, id: usize) {
        self.share = Some(Share { pool, id, seen: 0 });
    }

    /// Attach a cross-engine [`crate::hub::HubBridge`] for live cooperative
    /// lemma export and zero-trust import.
    pub fn attach_hub(&mut self, bridge: crate::hub::HubBridge) {
        self.hub = Some(bridge);
    }

    /// Detach and return the attached [`crate::hub::HubBridge`], if any.
    pub fn take_hub(&mut self) -> Option<crate::hub::HubBridge> {
        self.hub.take()
    }

    pub(super) fn publish(&self, cube: &Cube, level: usize) {
        if self.share.is_none() && self.hub.is_none() {
            return;
        }
        if !self.has_inn {
            // Other IC3s and external engines do not know this one's derived predicates.
            let expanded = self.expand(cube);
            if let Some(sh) = &self.share {
                for c in &expanded {
                    sh.pool.publish(c, level, sh.id);
                }
            }
            if let Some(hub) = &self.hub {
                if level != usize::MAX && level >= 2 {
                    for c in &expanded {
                        hub.publish_frame(c, level as u32);
                    }
                }
            }
        } else if let Some(hub) = &self.hub {
            // IC3-INN: publish any pure-latch frame cubes directly (`encode_cube`
            // ignores internal AND-gate shadow literals).
            if level != usize::MAX && level >= 2 {
                hub.publish_frame(cube, level as u32);
            }
        }
    }

    /// Ingest new lemmas from sibling IC3 workers and any attached `LemmaHub`.
    ///
    /// # Trace-prefix invariant
    /// Read as "cube `c` is blocked in frames `1..=l`", the pool is a valid IC3
    /// trace: every entry was relatively inductive to its publisher's frames,
    /// which held only earlier pool entries. An importer that holds the whole
    /// pool prefix at `min(l, top)` preserves a valid trace provided:
    /// 1. Entries clamped above `top` are recorded in `self.cut` and raised
    ///    when `top` grows (later entries may rely on them at their original
    ///    level).
    /// 2. Standing invariants promoted by Houdini are published at
    ///    `usize::MAX` so sibling frames hold the invariants their lemmas
    ///    depend on.
    pub(super) fn import(&mut self, ctx: &RunContext) {
        if self.hub.is_some() {
            self.import_from_hub(ctx);
        }
        let mode = self.cfg.import;
        if mode == Import::Off {
            return;
        }
        let Some(sh) = &mut self.share else { return };
        let pending = sh.pool.len.load(std::sync::atomic::Ordering::Acquire) != sh.seen;
        let raises = matches!(mode, Import::Validate | Import::Unchecked);
        if !pending && (!raises || self.cut_top == self.frames.len()) {
            return;
        }
        let new: Vec<(Cube, usize)> = if pending {
            let v = sh.pool.lemmas.lock().unwrap();
            let new = v[sh.seen..]
                .iter()
                .filter(|(_, _, id)| *id != sh.id)
                .map(|(c, l, _)| (c.clone(), *l))
                .collect();
            sh.seen = v.len();
            new
        } else {
            Vec::new()
        };
        // First raise entries clamped by an earlier, lower frontier in pool order.
        if raises && self.cut_top != self.frames.len() {
            self.cut_top = self.frames.len();
            for (c, l) in std::mem::take(&mut self.cut) {
                self.adopt(c, l, false);
            }
        }
        for (c, l) in new {
            if ctx.should_stop() {
                return;
            }
            self.stats_import_seen += 1;
            self.adopt(c, l, true);
        }
    }

    /// Zero-trust import of standing and (when opted in) bounded frame lemmas
    /// from `LemmaHub`. Lock-free no-op when neither hub cursor has moved.
    fn import_from_hub(&mut self, ctx: &RunContext) {
        let has_work = self.hub.as_ref().is_some_and(|h| {
            h.has_new_standing()
                || (h.import_frames_enabled() && self.top() >= 1 && h.has_new_frames())
        });
        if !has_work || ctx.should_stop() {
            return;
        }
        let Some(mut hub) = self.hub.take() else {
            return;
        };
        if hub.has_new_standing() {
            let existing: Vec<Cube> = self.inf.iter().flat_map(|c| self.expand(c)).collect();
            let new_inv = hub.poll_standing_verified(
                self.g,
                &existing,
                ctx,
                std::time::Duration::from_millis(50),
            );
            if !new_inv.is_empty() {
                for c in &new_inv {
                    self.level_of.insert(c.clone(), usize::MAX);
                }
                self.stats_imported += new_inv.len();
                self.assume_invariant(new_inv);
            }
        }
        if hub.import_frames_enabled()
            && self.top() >= 1
            && hub.has_new_frames()
            && !ctx.should_stop()
        {
            let cands = hub.poll_frame_candidates();
            for (c, l) in cands {
                if ctx.should_stop() {
                    break;
                }
                self.stats_import_seen += 1;
                if self.intersects_init(&c) {
                    hub.record_frame_result(false);
                    continue;
                }
                let target = (l as usize).min(self.top());
                if target < 1
                    || self.level_of.get(&c).is_some_and(|&x| x >= target)
                    || self.already_blocked(&c, target)
                {
                    continue;
                }
                let mut lvl = target;
                let mut accepted = false;
                while lvl >= 1 && !self.already_blocked(&c, lvl) {
                    self.stats_import_queries += 1;
                    if self.relative_inductive(&c, lvl, false).is_ok() {
                        self.trace_src = "import";
                        self.add_lemma_quiet(c, lvl);
                        self.trace_src = "po";
                        self.stats_imported += 1;
                        accepted = true;
                        break;
                    }
                    lvl -= 1;
                }
                hub.record_frame_result(accepted);
            }
        }
        self.hub = Some(hub);
    }

    /// Adopt one pool entry (`fresh = true`) or raise a previously clamped
    /// entry (`fresh = false`).
    fn adopt(&mut self, c: Cube, l: usize, fresh: bool) {
        let mode = self.cfg.import;
        if l == usize::MAX {
            // A publisher's standing invariant: inductive on its own, so
            // it can stand in every frame of ours as well.
            if matches!(mode, Import::Unchecked | Import::Core)
                && self.level_of.get(&c) != Some(&usize::MAX)
            {
                self.level_of.insert(c.clone(), usize::MAX);
                self.assume_invariant(vec![c]);
                self.stats_imported += 1;
            }
            return;
        }
        let target = l.min(self.top());
        if target < 1 || mode == Import::Core {
            return;
        }
        if mode != Import::Checked && l > target {
            self.cut.push((c.clone(), l));
        }
        if self.level_of.get(&c).is_some_and(|&x| x >= target) {
            self.stats_import_dup += fresh as usize;
            return;
        }
        if self.already_blocked(&c, target) {
            return;
        }
        if mode == Import::Unchecked {
            self.trace_src = "import";
            self.add_lemma_quiet(c, target);
            self.trace_src = "po";
            if fresh {
                self.stats_imported += 1;
            } else {
                self.stats_import_raised += 1;
            }
            return;
        }
        // A lemma is only relatively inductive to its publisher's frames;
        // re-check it against ours and add it at the highest level where
        // it holds.
        let mut lvl = target;
        while lvl >= 1 && !self.already_blocked(&c, lvl) {
            self.stats_import_queries += 1;
            if self.relative_inductive(&c, lvl, false).is_ok() {
                self.trace_src = "import";
                self.add_lemma_quiet(c, lvl);
                self.trace_src = "po";
                if fresh {
                    self.stats_imported += 1;
                } else if lvl == target {
                    self.stats_import_raised += 1;
                }
                break;
            }
            if lvl == target {
                if fresh {
                    self.stats_import_first_fail += 1;
                } else {
                    self.stats_import_raise_fail += 1;
                }
                if self.stats_import_first_fail + self.stats_import_raise_fail == 1
                    && std::env::var_os("INFORMAL_IC3_STATS").is_some()
                {
                    eprintln!(
                        "import: first lemma to fail its re-check ({}): level {l} (ours {target}, top {}), {} literals, entry {} of the pool",
                        if fresh { "new" } else { "raise" },
                        self.top(),
                        c.len(),
                        self.stats_import_seen
                    );
                }
            }
            lvl -= 1;
        }
    }
}
