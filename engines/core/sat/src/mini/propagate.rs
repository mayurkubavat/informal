//! Two-watched-literal unit propagation and grouped watch-list dispatch for [`Mini`].

use super::{code, var, Mini, Val, Watch, BASE, BIN_BIT};
use crate::Lit;

impl Mini {
    /// Attach two watches for clause `ci` (binary clauses carry [`BIN_BIT`] so
    /// propagation reads `blocker` without touching `self.lits`).
    pub(super) fn attach(&mut self, ci: u32) {
        let h = self.clauses[ci as usize];
        let s = h.start as usize;
        let (a, b) = (self.lits[s], self.lits[s + 1]);
        let tag = if h.len == 2 { ci | BIN_BIT } else { ci };
        // Watch lists are indexed by the literal whose falsification wakes
        // the clause.
        self.wl(h.group, code(-a)).push(Watch {
            clause: tag,
            blocker: b,
        });
        self.wl(h.group, code(-b)).push(Watch {
            clause: tag,
            blocker: a,
        });
    }

    /// The watch list of `group` for a literal code.
    #[inline]
    pub(super) fn wl(&mut self, group: u32, code: usize) -> &mut Vec<Watch> {
        if group == BASE {
            return &mut self.watches[code];
        }
        let lists = &mut self.gw[code];
        let i = match lists.binary_search_by_key(&group, |e| e.0) {
            Ok(i) => i,
            Err(i) => {
                lists.insert(i, (group, Vec::new()));
                i
            }
        };
        &mut lists[i].1
    }

    #[inline]
    fn outside(&self, dom: bool, l: Lit) -> bool {
        dom && !self.in_domain.get(var(l)).copied().unwrap_or(false)
    }

    /// Propagate one watch list (`g_idx == None` for `watches[c_p]`, else
    /// `gw[c_p][gi].1`) when `p` (`false_lit == -p`) is propagated.
    fn propagate_list(
        &mut self,
        c_p: usize,
        g_idx: Option<usize>,
        false_lit: Lit,
        dom: bool,
    ) -> Option<u32> {
        let mut ws = match g_idx {
            None => std::mem::take(&mut self.watches[c_p]),
            Some(gi) => std::mem::take(&mut self.gw[c_p][gi].1),
        };
        let mut i = 0;
        let mut j = 0;
        let mut confl = None;
        while i < ws.len() {
            let w = ws[i];
            i += 1;
            match self.lit_value(w.blocker) {
                Val::True => {
                    ws[j] = w;
                    j += 1;
                    continue;
                }
                Val::Undef if self.outside(dom, w.blocker) => {
                    ws[j] = w;
                    j += 1;
                    continue;
                }
                _ => {}
            }
            if (w.clause & BIN_BIT) != 0 {
                let ci = (w.clause & !BIN_BIT) as usize;
                if self.clauses[ci].deleted {
                    continue;
                }
                ws[j] = w;
                j += 1;
                if self.lit_value(w.blocker) == Val::False {
                    confl = Some(ci as u32);
                    while i < ws.len() {
                        ws[j] = ws[i];
                        i += 1;
                        j += 1;
                    }
                } else {
                    self.enqueue(w.blocker, Some(ci as u32));
                }
                continue;
            }
            let ci = w.clause as usize;
            let hdr = self.clauses[ci];
            if hdr.deleted {
                continue;
            }
            let start = hdr.start as usize;
            let end = start + hdr.len as usize;
            if self.lits[start] == false_lit {
                self.lits.swap(start, start + 1);
            }
            let first = self.lits[start];
            if first != w.blocker {
                match self.lit_value(first) {
                    Val::True => {
                        ws[j] = Watch {
                            clause: w.clause,
                            blocker: first,
                        };
                        j += 1;
                        continue;
                    }
                    Val::Undef if self.outside(dom, first) => {
                        ws[j] = Watch {
                            clause: w.clause,
                            blocker: first,
                        };
                        j += 1;
                        continue;
                    }
                    _ => {}
                }
            }
            // Look for a new watch.
            let mut found = false;
            for k in (start + 2)..end {
                let l = self.lits[k];
                if self.lit_value(l) != Val::False {
                    self.lits.swap(start + 1, k);
                    self.wl(hdr.group, code(-l)).push(Watch {
                        clause: w.clause,
                        blocker: first,
                    });
                    found = true;
                    break;
                }
            }
            if found {
                continue;
            }
            ws[j] = Watch {
                clause: w.clause,
                blocker: first,
            };
            j += 1;
            match self.lit_value(first) {
                Val::False => {
                    confl = Some(w.clause);
                    while i < ws.len() {
                        ws[j] = ws[i];
                        i += 1;
                        j += 1;
                    }
                }
                _ => self.enqueue(first, Some(w.clause)),
            }
        }
        ws.truncate(j);
        let dst = match g_idx {
            None => &mut self.watches[c_p],
            Some(gi) => &mut self.gw[c_p][gi].1,
        };
        if !dst.is_empty() {
            ws.extend(std::mem::take(dst));
        }
        *dst = ws;
        confl
    }

    /// Unit propagation; returns the conflicting clause index on failure.
    pub(super) fn propagate(&mut self) -> Option<u32> {
        let dom = self.restricted && self.decision_level() > 0;
        let first_group = if dom { self.active_from as u32 } else { 0 };
        while self.qhead < self.trail.len() {
            let p = self.trail[self.qhead];
            self.qhead += 1;
            let c_p = code(p);
            let false_lit = -p;
            if let Some(confl) = self.propagate_list(c_p, None, false_lit, dom) {
                self.qhead = self.trail.len();
                return Some(confl);
            }
            let start_gi = self.gw[c_p].partition_point(|e| e.0 < first_group);
            let ng = self.gw[c_p].len();
            for gi in start_gi..ng {
                if let Some(confl) = self.propagate_list(c_p, Some(gi), false_lit, dom) {
                    self.qhead = self.trail.len();
                    return Some(confl);
                }
            }
        }
        None
    }
}
