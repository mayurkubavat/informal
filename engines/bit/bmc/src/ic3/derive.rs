//! H13 derived OR-predicates: grouping near-identical lemmas into compact
//! predicate clauses and widening newly generalized cubes.

use super::{cube_sig, t, Cube, Ic3, LemmaGroup};
use crate::cnf::TLit;
use informal_aig::{is_neg, neg, var, Lit};

impl<'g> Ic3<'g> {
    #[inline]
    pub(super) fn sig_of(&self, cube: &[Lit]) -> u64 {
        if cube.iter().any(|&l| self.is_aux(l)) {
            0
        } else {
            cube_sig(cube)
        }
    }

    /// Returns `true` when `l` is the cube literal of a derived predicate.
    pub(super) fn is_aux(&self, l: Lit) -> bool {
        var(l) as usize >= self.g.nodes.len()
    }

    /// Returns `true` if `lemma` (possibly containing derived predicates)
    /// excludes every state in `cube` (pure latch literals).
    pub(super) fn covers(&self, lemma: &[Lit], cube: &[Lit]) -> bool {
        lemma.iter().all(|&l| {
            if self.is_aux(l) {
                let k = var(l) as usize - self.g.nodes.len();
                self.aux[k].iter().any(|m| cube.binary_search(m).is_ok())
            } else {
                cube.binary_search(&l).is_ok()
            }
        })
    }

    /// Expand any derived predicate in `cube` into equivalent latch-only cubes
    /// (one per non-contradictory member).
    ///
    /// # Representation invariant
    /// Every lemma contains at most one derived predicate literal, which sorts
    /// after all latch literals (`var >= g.nodes.len()`).
    pub(super) fn expand(&self, cube: &Cube) -> Vec<Cube> {
        let Some(pos) = cube.iter().position(|&l| self.is_aux(l)) else {
            return vec![cube.clone()];
        };
        let k = var(cube[pos]) as usize - self.g.nodes.len();
        let rest: Vec<Lit> = cube.iter().copied().filter(|&l| !self.is_aux(l)).collect();
        self.aux[k]
            .iter()
            .filter(|&&m| rest.binary_search(&neg(m)).is_err())
            .map(|&m| {
                let mut c = rest.clone();
                if let Err(i) = c.binary_search(&m) {
                    c.insert(i, m);
                }
                c
            })
            .collect()
    }

    /// Define (or look up) the derived predicate "some literal of `members`
    /// holds" in both the frame solver and the lifting solver. Returns `None`
    /// once `self.aux_cap` predicates have been allocated.
    fn define_aux(&mut self, members: Vec<Lit>) -> Option<Lit> {
        let n = self.g.nodes.len();
        if let Some(&k) = self.aux_index.get(&members) {
            return Some(2 * (n + k) as Lit);
        }
        if self.aux.len() >= self.aux_cap {
            return None;
        }
        let k = self.aux.len();
        let lit = 2 * (n + k) as Lit;
        let x = t(lit);
        let xp = (n + 1 + self.aux_cap + k) as TLit;
        let now: Vec<TLit> = members.iter().map(|&m| t(m)).collect();
        let next: Vec<TLit> = self.primed(&members);
        for s in [&mut self.solvers[0], &mut self.lift] {
            for (v, ms) in [(x, &now), (xp, &next)] {
                let mut or = vec![-v];
                or.extend(ms.iter());
                s.sat.add_clause(&or);
                for &m in ms.iter() {
                    s.sat.add_clause(&[v, -m]);
                }
            }
        }
        self.next_of.insert(var(lit), xp);
        // Initially: true if some member is, false if none can be.
        let inits: Vec<Option<bool>> = members
            .iter()
            .map(|&m| self.init_of[var(m) as usize].map(|v| v != is_neg(m)))
            .collect();
        self.init_of[n + k] = if inits.contains(&Some(true)) {
            Some(true)
        } else if inits.iter().all(|i| *i == Some(false)) {
            Some(false)
        } else {
            None
        };
        for &m in &members {
            self.aux_of[var(m) as usize].push(k as u32);
        }
        self.aux_index.insert(members.clone(), k);
        self.aux.push(members);
        self.stats_aux += 1;
        Some(lit)
    }

    /// H13, stage A: in each frame, replace groups of 4 or more lemmas that
    /// agree on all literals except one by a single lemma over a derived
    /// OR-predicate.
    ///
    /// # Equivalence invariant
    /// Because `x <-> OR(members)`, the single clause `!(rest & x)` is
    /// logically equivalent to the conjunction of `!(rest & m)` for `m in
    /// members`, so frame semantics are unchanged while propagation pushes the
    /// entire group in one query.
    pub(super) fn derive_groups(&mut self) {
        for lvl in 1..=self.top() {
            let lemmas = &self.frames[lvl];
            let mut groups: std::collections::HashMap<Vec<Lit>, Vec<(usize, Lit)>> =
                std::collections::HashMap::new();
            for (i, c) in lemmas.iter().enumerate() {
                if c.len() < 2 || c.iter().any(|&l| self.is_aux(l)) {
                    continue;
                }
                for k in 0..c.len() {
                    let mut rest = c.clone();
                    let m = rest.remove(k);
                    groups.entry(rest).or_default().push((i, m));
                }
            }
            let mut big: Vec<LemmaGroup> =
                groups.into_iter().filter(|(_, v)| v.len() >= 4).collect();
            if big.is_empty() {
                continue;
            }
            // Largest first; ties by the shared part, for a fixed order.
            big.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
            let mut used = vec![false; lemmas.len()];
            let mut merged: Vec<Cube> = Vec::new();
            for (rest, members) in big {
                let free: Vec<(usize, Lit)> =
                    members.into_iter().filter(|&(i, _)| !used[i]).collect();
                if free.len() < 4 {
                    continue;
                }
                let mut ms: Vec<Lit> = free.iter().map(|&(_, m)| m).collect();
                ms.sort_unstable();
                ms.dedup();
                let Some(x) = self.define_aux(ms) else { break };
                for &(i, _) in &free {
                    used[i] = true;
                }
                self.stats_aux_merged += free.len();
                let mut cube = rest;
                cube.push(x); // sorts after every latch literal
                merged.push(cube);
            }
            if merged.is_empty() {
                continue;
            }
            let old = std::mem::take(&mut self.frames[lvl]);
            let old_sigs = std::mem::take(&mut self.frame_sigs[lvl]);
            let mut kept_frames = Vec::with_capacity(old.len());
            let mut kept_sigs = Vec::with_capacity(old.len());
            for ((c, s), u) in old.into_iter().zip(old_sigs).zip(used) {
                if !u {
                    kept_frames.push(c);
                    kept_sigs.push(s);
                }
            }
            self.frames[lvl] = kept_frames;
            self.frame_sigs[lvl] = kept_sigs;
            for cube in merged {
                let clause: Vec<i32> = cube.iter().map(|&l| -t(l)).collect();
                self.add_frame_clause(lvl, &clause);
                let sig = self.sig_of(&cube);
                self.frames[lvl].push(cube);
                self.frame_sigs[lvl].push(sig);
            }
        }
    }

    /// H13, stage B: try replacing one literal of a generalized lemma with a
    /// derived predicate containing it (testing at most 2 largest candidates).
    pub(super) fn widen_with_predicate(&mut self, cube: Cube, i: usize) -> Cube {
        if cube.iter().any(|&l| self.is_aux(l)) {
            return cube;
        }
        let n = self.g.nodes.len();
        let mut cands: Vec<(usize, usize, usize)> = Vec::new(); // (size, k, position)
        for (pos, &l) in cube.iter().enumerate() {
            for &k in self.aux_of.get(var(l) as usize).into_iter().flatten() {
                let ms = &self.aux[k as usize];
                // The literal itself must be a member (same polarity), and
                // no other cube literal may contradict or repeat one.
                if ms.binary_search(&l).is_ok()
                    && !cube.iter().any(|&o| {
                        o != l
                            && (ms.binary_search(&o).is_ok() || ms.binary_search(&neg(o)).is_ok())
                    })
                {
                    cands.push((ms.len(), k as usize, pos));
                }
            }
        }
        cands.sort_by(|a, b| b.cmp(a));
        for &(_, k, pos) in cands.iter().take(2) {
            let mut wide = cube.clone();
            wide.remove(pos);
            wide.push(2 * (n + k) as Lit);
            self.stats_widen_tried += 1;
            if self.intersects_init(&wide) {
                continue;
            }
            if let Ok(core) = self.relative_inductive(&wide, i, false) {
                // Only a core that kept the predicate is a gain.
                if core.iter().any(|&l| self.is_aux(l)) {
                    self.stats_widened += 1;
                    return core;
                }
            }
        }
        cube
    }
}
