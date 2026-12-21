//! Max-heap of decision variables ordered by VSIDS activity.

use super::{Val, Var};

/// Max-heap of variables by activity.
#[derive(Default)]
pub(super) struct Heap {
    heap: Vec<Var>,
    pos: Vec<Option<usize>>,
}

impl Heap {
    pub(super) fn rebuild(&mut self, nvars: usize, assign: &[Val], act: &[f64]) {
        self.heap.clear();
        self.pos.clear();
        self.pos.resize(nvars, None);
        for v in 1..nvars {
            if assign[v] == Val::Undef {
                let i = self.heap.len();
                self.heap.push(v);
                self.pos[v] = Some(i);
            }
        }
        let n = self.heap.len();
        for i in (0..n / 2).rev() {
            self.down(i, act);
        }
    }

    pub(super) fn insert(&mut self, v: Var, act: &[f64]) {
        if self.pos.len() <= v {
            self.pos.resize(v + 1, None);
        }
        if v == 0 || self.pos[v].is_some() {
            return;
        }
        self.heap.push(v);
        let i = self.heap.len() - 1;
        self.pos[v] = Some(i);
        self.up(i, act);
    }

    pub(super) fn update(&mut self, v: Var, act: &[f64]) {
        if let Some(Some(i)) = self.pos.get(v) {
            self.up(*i, act);
        }
    }

    pub(super) fn pop(&mut self, act: &[f64]) -> Option<Var> {
        if self.heap.is_empty() {
            return None;
        }
        let top = self.heap[0];
        let last = self.heap.pop().unwrap();
        self.pos[top] = None;
        if !self.heap.is_empty() {
            self.heap[0] = last;
            self.pos[last] = Some(0);
            self.down(0, act);
        }
        Some(top)
    }

    fn up(&mut self, mut i: usize, act: &[f64]) {
        let v = self.heap[i];
        while i > 0 {
            let p = (i - 1) / 2;
            if act[self.heap[p]] >= act[v] {
                break;
            }
            self.heap[i] = self.heap[p];
            self.pos[self.heap[i]] = Some(i);
            i = p;
        }
        self.heap[i] = v;
        self.pos[v] = Some(i);
    }

    fn down(&mut self, mut i: usize, act: &[f64]) {
        let v = self.heap[i];
        loop {
            let l = 2 * i + 1;
            if l >= self.heap.len() {
                break;
            }
            let r = l + 1;
            let c = if r < self.heap.len() && act[self.heap[r]] > act[self.heap[l]] {
                r
            } else {
                l
            };
            if act[self.heap[c]] <= act[v] {
                break;
            }
            self.heap[i] = self.heap[c];
            self.pos[self.heap[i]] = Some(i);
            i = c;
        }
        self.heap[i] = v;
        self.pos[v] = Some(i);
    }
}
