//! Bitwuzla frame encoder (`FrameEnv`) for `informal-ic3sa` word-level frames,
//! prophecy bindings, initial/constraint assertions, and cached atom encoding.

#[cfg(informal_bitwuzla)]
use crate::ffi::{const_bits, Bz, T};
#[cfg(informal_bitwuzla)]
use crate::ic3sa::wts::{Atom, Lit, TermRef, Wts};
#[cfg(informal_bitwuzla)]
use anyhow::{anyhow, bail};
#[cfg(informal_bitwuzla)]
use informal_ir::{Line, Model, Op, Sort};
#[cfg(informal_bitwuzla)]
use std::collections::HashMap;

/// One frame's encoded Bitwuzla terms (`nodes`, `prophecies`, `bad_p`).
#[cfg(informal_bitwuzla)]
pub(crate) struct FrameEnv {
    pub(crate) sorts: HashMap<u32, i32>,
    pub(crate) nodes: HashMap<u32, T>,
    pub(crate) prophecies: Vec<T>,
    pub(crate) bad_p: T,
    atom_cache: HashMap<Atom, T>,
}

#[cfg(informal_bitwuzla)]
impl FrameEnv {
    /// Encode one frame of `m` in `bz`.
    /// - If `state_override` is `Some`, uses those pre-built terms for `Op::State`
    ///   (e.g. next-state expressions from frame 0). Otherwise allocates fresh state constants.
    /// - If `prophecy_override` is `Some`, reuses those terms for prophecies (`p' = p`).
    pub(crate) fn encode(
        m: &Model,
        wts: &Wts,
        bz: &Bz,
        sorts: &HashMap<u32, i32>,
        state_override: Option<&HashMap<u32, T>>,
        prophecy_override: Option<&[T]>,
        tag: &str,
    ) -> anyhow::Result<Self> {
        let mut nodes: HashMap<u32, T> = HashMap::new();
        for l in m.lines() {
            if let Some(t) = encode_line(m, bz, sorts, &nodes, state_override, l, tag)? {
                nodes.insert(l.id, t);
            }
        }

        let prophecies: Vec<T> = match prophecy_override {
            Some(ps) => ps.to_vec(),
            None => wts
                .prophecies
                .iter()
                .enumerate()
                .map(|(idx, p)| {
                    let s = *sorts
                        .get(&p.sort_id)
                        .ok_or_else(|| anyhow!("prophecy {idx}: unknown sort {}", p.sort_id))?;
                    bz.konst(s, &format!("_p{idx}_{tag}"))
                })
                .collect::<anyhow::Result<Vec<_>>>()?,
        };

        let mut bads = Vec::new();
        for l in m.with_op(Op::Bad) {
            let arg = *l
                .args
                .first()
                .ok_or_else(|| anyhow!("bad line {} missing operand", l.id))?;
            bads.push(eval_signed(bz, &nodes, arg)?);
        }
        let mut bad = *bads
            .first()
            .ok_or_else(|| anyhow!("model has no bad-state property"))?;
        for &b in &bads[1..] {
            bad = bz.op("or", &[bad, b], 0, 0)?;
        }

        let mut bad_p = bad;
        for (p, &pt) in wts.prophecies.iter().zip(&prophecies) {
            if let Some(bind) = p.bind_node {
                let idx_t = eval_signed(bz, &nodes, bind)?;
                let eq = bz.op("eq", &[pt, idx_t], 0, 0)?;
                bad_p = bz.op("and", &[bad_p, eq], 0, 0)?;
            }
        }

        Ok(FrameEnv {
            sorts: sorts.clone(),
            nodes,
            prophecies,
            bad_p,
            atom_cache: HashMap::new(),
        })
    }

    /// Assert `Init(s)` on this frame.
    pub(crate) fn assert_init(&self, m: &Model, wts: &Wts, bz: &Bz) -> anyhow::Result<()> {
        for (&s, &v) in &wts.init {
            let st = self.node(s)?;
            let mut val = eval_signed(bz, &self.nodes, v)?;
            let ss = m
                .line(s)
                .and_then(|l| l.sort)
                .ok_or_else(|| anyhow!("init state n{s} missing sort"))?;
            if matches!(m.sort(ss), Some(Sort::Array { .. }))
                && m.line(v.unsigned_abs() as u32)
                    .and_then(|l| l.sort)
                    .is_some_and(|vs| m.width(vs).is_some())
            {
                let arr_s = *self
                    .sorts
                    .get(&ss)
                    .ok_or_else(|| anyhow!("init state n{s}: unknown sort {ss}"))?;
                val = bz.const_array(arr_s, val)?;
            }
            let eq = bz.op("eq", &[st, val], 0, 0)?;
            bz.assert(eq)?;
        }
        Ok(())
    }

    /// Assert all `Constraint` lines on this frame.
    pub(crate) fn assert_constraints(&self, m: &Model, bz: &Bz) -> anyhow::Result<()> {
        for l in m.with_op(Op::Constraint) {
            let arg = *l
                .args
                .first()
                .ok_or_else(|| anyhow!("constraint line {} missing operand", l.id))?;
            bz.assert(eval_signed(bz, &self.nodes, arg)?)?;
        }
        Ok(())
    }

    /// Checked lookup for an encoded Btor2 node handle.
    pub(crate) fn node(&self, id: u32) -> anyhow::Result<T> {
        self.nodes
            .get(&id)
            .copied()
            .ok_or_else(|| anyhow!("missing encoded node n{id}"))
    }

    /// Compute the next-state term map `{ state_id -> next_term }` from this frame.
    pub(crate) fn next_state_terms(
        &self,
        m: &Model,
        wts: &Wts,
        bz: &Bz,
        tag: &str,
    ) -> anyhow::Result<HashMap<u32, T>> {
        let mut out = HashMap::new();
        for l in m.with_op(Op::State) {
            let t = match wts.next.get(&l.id) {
                Some(&n) => eval_signed(bz, &self.nodes, n)?,
                None => {
                    let sid = l
                        .sort
                        .ok_or_else(|| anyhow!("state {} missing sort", l.id))?;
                    let s = *self
                        .sorts
                        .get(&sid)
                        .ok_or_else(|| anyhow!("state {}: unknown sort {sid}", l.id))?;
                    bz.konst(s, &format!("_free_{}_{tag}", l.id))?
                }
            };
            out.insert(l.id, t);
        }
        Ok(out)
    }

    /// Encode a [`TermRef`] in this frame.
    fn encode_term_ref(&self, bz: &Bz, tr: &TermRef) -> anyhow::Result<T> {
        match tr {
            TermRef::State(id) => self.node(*id),
            TermRef::Prophecy(p) => self
                .prophecies
                .get(*p)
                .copied()
                .ok_or_else(|| anyhow!("prophecy index {p} out of bounds")),
            TermRef::ArrayRead { arr_id, p_idx } => {
                let arr = self.node(*arr_id)?;
                let p = *self
                    .prophecies
                    .get(*p_idx)
                    .ok_or_else(|| anyhow!("prophecy index {p_idx} out of bounds"))?;
                bz.op("read", &[arr, p], 0, 0)
            }
        }
    }

    /// Encode an [`Atom`] as a `bv1` Bitwuzla term in this frame (cached).
    pub(crate) fn encode_atom(&mut self, m: &Model, bz: &Bz, atom: &Atom) -> anyhow::Result<T> {
        if let Some(&t) = self.atom_cache.get(atom) {
            return Ok(t);
        }
        let t = match atom {
            Atom::Syntax { node, subst: None } => self.node(*node)?,
            Atom::Syntax {
                node,
                subst: Some((from_id, p_idx)),
            } => {
                let p = *self
                    .prophecies
                    .get(*p_idx)
                    .ok_or_else(|| anyhow!("prophecy index {p_idx} out of bounds"))?;
                let mut memo: HashMap<u32, T> = HashMap::new();
                memo.insert(*from_id, p);
                eval_with_subst(m, bz, &self.nodes, *node, &mut memo)?
            }
            Atom::StateEqConst { state_id, bits } => {
                let s = self.node(*state_id)?;
                let sid = m
                    .line(*state_id)
                    .and_then(|l| l.sort)
                    .ok_or_else(|| anyhow!("state n{state_id} missing sort"))?;
                let sort_h = *self
                    .sorts
                    .get(&sid)
                    .ok_or_else(|| anyhow!("state n{state_id}: unknown sort {sid}"))?;
                let val = bz.value(sort_h, bits)?;
                bz.op("eq", &[s, val], 0, 0)?
            }
            Atom::ArrayReadEqConst {
                arr_id,
                p_idx,
                bits,
            } => {
                let arr = self.node(*arr_id)?;
                let p = *self
                    .prophecies
                    .get(*p_idx)
                    .ok_or_else(|| anyhow!("prophecy index {p_idx} out of bounds"))?;
                let r = bz.op("read", &[arr, p], 0, 0)?;
                let sid = m
                    .line(*arr_id)
                    .and_then(|l| l.sort)
                    .ok_or_else(|| anyhow!("array n{arr_id} missing sort"))?;
                let elem_sort = match m.sort(sid) {
                    Some(Sort::Array { element, .. }) => element,
                    _ => bail!("expected array sort for n{arr_id}"),
                };
                let es = *self
                    .sorts
                    .get(&elem_sort)
                    .ok_or_else(|| anyhow!("array n{arr_id}: unknown element sort {elem_sort}"))?;
                let val = bz.value(es, bits)?;
                bz.op("eq", &[r, val], 0, 0)?
            }
            Atom::TermEq(a, b) => {
                let ta = self.encode_term_ref(bz, a)?;
                let tb = self.encode_term_ref(bz, b)?;
                bz.op("eq", &[ta, tb], 0, 0)?
            }
        };
        self.atom_cache.insert(atom.clone(), t);
        Ok(t)
    }

    /// Encode a signed [`Lit`] as a `bv1` term.
    pub(crate) fn encode_lit(&mut self, m: &Model, bz: &Bz, lit: &Lit) -> anyhow::Result<T> {
        let a = self.encode_atom(m, bz, &lit.atom)?;
        if lit.neg {
            bz.op("not", &[a], 0, 0)
        } else {
            Ok(a)
        }
    }

    /// Encode the blocking clause `!cube = \/_{l in cube} !l` as a `bv1` term.
    pub(crate) fn encode_clause(&mut self, m: &Model, bz: &Bz, cube: &[Lit]) -> anyhow::Result<T> {
        let first = cube
            .first()
            .ok_or_else(|| anyhow!("cannot encode empty cube"))?;
        let mut acc = self.encode_lit(m, bz, &first.clone().not())?;
        for l in &cube[1..] {
            let nl = self.encode_lit(m, bz, &l.clone().not())?;
            acc = bz.op("or", &[acc, nl], 0, 0)?;
        }
        Ok(acc)
    }
}

#[cfg(informal_bitwuzla)]
fn eval_signed(bz: &Bz, nodes: &HashMap<u32, T>, a: i64) -> anyhow::Result<T> {
    let t = *nodes
        .get(&(a.unsigned_abs() as u32))
        .ok_or_else(|| anyhow!("node {} used before definition", a.abs()))?;
    if a < 0 {
        bz.op("not", &[t], 0, 0)
    } else {
        Ok(t)
    }
}

#[cfg(informal_bitwuzla)]
fn encode_line(
    m: &Model,
    bz: &Bz,
    sorts: &HashMap<u32, i32>,
    nodes: &HashMap<u32, T>,
    state_override: Option<&HashMap<u32, T>>,
    l: &Line,
    tag: &str,
) -> anyhow::Result<Option<T>> {
    let req_sort = || -> anyhow::Result<i32> {
        let sid = l
            .sort
            .ok_or_else(|| anyhow!("line {} ({}) missing sort", l.id, l.op.name()))?;
        sorts
            .get(&sid)
            .copied()
            .ok_or_else(|| anyhow!("line {}: unknown sort {sid}", l.id))
    };
    let req_arg = |idx: usize| -> anyhow::Result<i64> {
        l.args
            .get(idx)
            .copied()
            .ok_or_else(|| anyhow!("line {} ({}) missing arg {idx}", l.id, l.op.name()))
    };
    let req_num = |idx: usize| -> anyhow::Result<u64> {
        let s = l.nums.get(idx).ok_or_else(|| {
            anyhow!(
                "line {} ({}) missing numeric param {idx}",
                l.id,
                l.op.name()
            )
        })?;
        s.parse()
            .map_err(|e| anyhow!("line {}: bad numeric param `{s}`: {e}", l.id))
    };
    let t = match l.op {
        Op::State => {
            if let Some(ov) = state_override {
                *ov.get(&l.id)
                    .ok_or_else(|| anyhow!("state override missing state n{}", l.id))?
            } else {
                let nm = l.symbol.as_deref().unwrap_or("");
                bz.konst(req_sort()?, &format!("{nm}_{tag}"))?
            }
        }
        Op::Input => {
            let nm = l.symbol.as_deref().unwrap_or("");
            bz.konst(req_sort()?, &format!("{nm}_{tag}"))?
        }
        Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth => {
            let s = req_sort()?;
            let w = l
                .sort
                .and_then(|sid| m.width(sid))
                .ok_or_else(|| anyhow!("line {}: constant must have bitvec sort", l.id))?;
            bz.value(s, &const_bits(l, w)?)?
        }
        Op::Sext | Op::Uext => bz.op(
            l.op.name(),
            &[eval_signed(bz, nodes, req_arg(0)?)?],
            req_num(0)?,
            0,
        )?,
        Op::Slice => bz.op(
            "slice",
            &[eval_signed(bz, nodes, req_arg(0)?)?],
            req_num(0)?,
            req_num(1)?,
        )?,
        Op::Init | Op::Next | Op::Bad | Op::Constraint | Op::Output | Op::Fair | Op::Justice => {
            return Ok(None)
        }
        op => {
            let args = l
                .args
                .iter()
                .map(|&a| eval_signed(bz, nodes, a))
                .collect::<anyhow::Result<Vec<_>>>()?;
            bz.op(op.name(), &args, 0, 0)?
        }
    };
    Ok(Some(t))
}

#[cfg(informal_bitwuzla)]
fn eval_with_subst(
    m: &Model,
    bz: &Bz,
    base_nodes: &HashMap<u32, T>,
    id: u32,
    memo: &mut HashMap<u32, T>,
) -> anyhow::Result<T> {
    if let Some(&t) = memo.get(&id) {
        return Ok(t);
    }
    let l = m.line(id).ok_or_else(|| anyhow!("missing node {id}"))?;
    let req_arg = |idx: usize| -> anyhow::Result<i64> {
        l.args
            .get(idx)
            .copied()
            .ok_or_else(|| anyhow!("line {id} ({}) missing arg {idx}", l.op.name()))
    };
    let req_num = |idx: usize| -> anyhow::Result<u64> {
        let s = l
            .nums
            .get(idx)
            .ok_or_else(|| anyhow!("line {id} ({}) missing numeric param {idx}", l.op.name()))?;
        s.parse()
            .map_err(|e| anyhow!("line {id}: bad numeric param `{s}`: {e}"))
    };
    let t = match l.op {
        Op::State
        | Op::Input
        | Op::Zero
        | Op::One
        | Op::Ones
        | Op::Const
        | Op::Constd
        | Op::Consth => *base_nodes
            .get(&id)
            .ok_or_else(|| anyhow!("missing base node n{id}"))?,
        Op::Sext | Op::Uext => {
            let a0 = eval_signed_subst(m, bz, base_nodes, req_arg(0)?, memo)?;
            bz.op(l.op.name(), &[a0], req_num(0)?, 0)?
        }
        Op::Slice => {
            let a0 = eval_signed_subst(m, bz, base_nodes, req_arg(0)?, memo)?;
            bz.op("slice", &[a0], req_num(0)?, req_num(1)?)?
        }
        op => {
            let args = l
                .args
                .iter()
                .map(|&a| eval_signed_subst(m, bz, base_nodes, a, memo))
                .collect::<anyhow::Result<Vec<_>>>()?;
            bz.op(op.name(), &args, 0, 0)?
        }
    };
    memo.insert(id, t);
    Ok(t)
}

#[cfg(informal_bitwuzla)]
fn eval_signed_subst(
    m: &Model,
    bz: &Bz,
    base_nodes: &HashMap<u32, T>,
    a: i64,
    memo: &mut HashMap<u32, T>,
) -> anyhow::Result<T> {
    let t = eval_with_subst(m, bz, base_nodes, a.unsigned_abs() as u32, memo)?;
    if a < 0 {
        bz.op("not", &[t], 0, 0)
    } else {
        Ok(t)
    }
}
