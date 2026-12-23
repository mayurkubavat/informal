//! AIGER 1.9 reader (binary `aig` and ASCII `aag`) and ASCII writer.
//! Bad-state, constraint, justice, fairness and latch-reset sections are
//! supported; outputs count as bad states when a file has no bad or justice
//! section (AIGER 1.0 style).

use crate::{Aig, Init, Lit, Node};
use anyhow::{anyhow, bail, Context, Result};

/// Read an AIGER 1.9 buffer, converting any justice/fairness properties to
/// safety via [`crate::l2s::to_safety`].
pub fn read(bytes: &[u8]) -> Result<Aig> {
    let mut g = read_raw(bytes)?;
    crate::l2s::to_safety(&mut g);
    Ok(g)
}

/// Read an AIGER 1.9 buffer, keeping [`Aig::justice`] and [`Aig::fairness`]
/// untouched before liveness-to-safety conversion.
pub fn read_raw(bytes: &[u8]) -> Result<Aig> {
    let mut r = Reader { b: bytes, pos: 0 };
    let header = r.line()?;
    let h: Vec<&str> = header.split_whitespace().collect();
    let binary = match h.first() {
        Some(&"aig") => true,
        Some(&"aag") => false,
        _ => bail!("not an AIGER file"),
    };
    let num = |i: usize| -> Result<u32> {
        h.get(i)
            .map_or(Ok(0), |s| s.parse().context("bad AIGER header"))
    };
    let (m, ni, nl, no, na, nb, nc, nj, nf) = (
        num(1)?,
        num(2)?,
        num(3)?,
        num(4)?,
        num(5)?,
        num(6)?,
        num(7)?,
        num(8)?,
        num(9)?,
    );
    let expected_m = ni
        .checked_add(nl)
        .and_then(|x| x.checked_add(na))
        .ok_or_else(|| anyhow!("AIGER header counts overflow u32"))?;
    if m != expected_m {
        bail!("AIGER header: M must equal I + L + A");
    }
    if m.checked_add(1).and_then(|v| v.checked_mul(2)).is_none() {
        bail!("AIGER header: M too large for 32-bit literal encoding");
    }
    let mut g = Aig::new();
    // Inputs and latches keep their AIGER variable numbers.
    if binary {
        for _ in 0..ni {
            g.input();
        }
    } else {
        for k in 0..ni {
            let l: u32 = r.line()?.trim().parse()?;
            if l != 2 * (k + 1) {
                bail!("ASCII AIGER inputs must be numbered 2, 4, ... in order");
            }
            g.input();
        }
    }
    let mut latch_lines = Vec::new();
    for _ in 0..nl {
        latch_lines.push(r.line()?);
    }
    let mut outs = Vec::new();
    for _ in 0..no {
        outs.push(r.lit_line()?);
    }
    let mut bads = Vec::new();
    for _ in 0..nb {
        bads.push(r.lit_line()?);
    }
    let mut cons = Vec::new();
    for _ in 0..nc {
        cons.push(r.lit_line()?);
    }
    let mut justice_sizes = Vec::with_capacity(nj as usize);
    for _ in 0..nj {
        let count: usize = r.line()?.trim().parse().context("bad AIGER justice size")?;
        justice_sizes.push(count);
    }
    let mut justice = Vec::with_capacity(nj as usize);
    for count in justice_sizes {
        let mut conds = Vec::with_capacity(count);
        for _ in 0..count {
            conds.push(r.lit_line()?);
        }
        justice.push(conds);
    }
    let mut fairness = Vec::with_capacity(nf as usize);
    for _ in 0..nf {
        fairness.push(r.lit_line()?);
    }
    let first_latch = ni + 1;
    for (k, line) in latch_lines.iter().enumerate() {
        let w: Vec<Lit> = line
            .split_whitespace()
            .map(|s| s.parse::<Lit>())
            .collect::<Result<_, _>>()?;
        let own = 2 * (first_latch + k as u32);
        let (next, reset) = if binary {
            let Some(&next) = w.first() else {
                bail!("empty binary AIGER latch line");
            };
            (next, w.get(1).copied())
        } else {
            if w.len() < 2 {
                bail!("truncated ASCII AIGER latch line");
            }
            if w[0] != own {
                bail!("ASCII AIGER latches must be numbered in order");
            }
            (w[1], w.get(2).copied())
        };
        let init = match reset {
            None | Some(0) => Init::Zero,
            Some(1) => Init::One,
            Some(x) if x == own => Init::Free,
            Some(x) => bail!("latch reset {x} must be 0, 1 or the latch itself"),
        };
        let l = g.latch(init);
        debug_assert_eq!(l, own);
        g.latches.last_mut().unwrap().next = next;
    }
    if binary {
        for k in 0..na {
            let lhs = 2 * (ni + nl + 1 + k);
            let d0 = r.varint()?;
            let d1 = r.varint()?;
            let a = lhs
                .checked_sub(d0)
                .ok_or_else(|| anyhow!("bad AND delta"))?;
            let b = a.checked_sub(d1).ok_or_else(|| anyhow!("bad AND delta"))?;
            g.raw_and(a, b);
        }
    } else {
        for k in 0..na {
            let w: Vec<Lit> = r
                .line()?
                .split_whitespace()
                .map(|s| s.parse::<Lit>())
                .collect::<Result<_, _>>()?;
            let lhs = 2 * (ni + nl + 1 + k);
            if w.len() != 3 || w[0] != lhs || w[1] >= lhs || w[2] >= lhs {
                bail!("ASCII AIGER ANDs must be numbered in order with smaller inputs");
            }
            g.raw_and(w[1], w[2]);
        }
    }
    // Symbols: i<k>, l<k>, o<k>, b<k>, c<k>, j<k>, f<k> name (UTF-8 safe and
    // bounds-checked). Comment section starts only on a bare `"c"` line, NOT
    // on `c<k> <name>` constraint symbols.
    let mut out_names: Vec<Option<String>> = vec![None; no as usize];
    let mut bad_names: Vec<Option<String>> = vec![None; nb as usize];
    let mut constraint_names: Vec<Option<String>> = vec![None; nc as usize];
    let mut justice_names: Vec<Option<String>> = vec![None; nj as usize];
    let mut fairness_names: Vec<Option<String>> = vec![None; nf as usize];
    while let Ok(line) = r.line() {
        let line = line.trim_end_matches('\r');
        if line == "c" {
            break;
        }
        if let Some((tag, name)) = line.split_once(' ') {
            let mut chars = tag.chars();
            if let Some(kind) = chars.next() {
                if let Ok(i) = chars.as_str().parse::<u32>() {
                    let idx = i as usize;
                    match kind {
                        'i' if i < ni => {
                            g.names.insert(1 + i, name.to_string());
                        }
                        'l' if i < nl => {
                            g.names.insert(first_latch + i, name.to_string());
                        }
                        'o' if i < no => out_names[idx] = Some(name.to_string()),
                        'b' if i < nb => bad_names[idx] = Some(name.to_string()),
                        'c' if i < nc => constraint_names[idx] = Some(name.to_string()),
                        'j' if i < nj => justice_names[idx] = Some(name.to_string()),
                        'f' if i < nf => fairness_names[idx] = Some(name.to_string()),
                        _ => {}
                    }
                }
            }
        }
    }
    let trim_names = |v: Vec<Option<String>>| {
        if v.iter().any(Option::is_some) {
            v
        } else {
            Vec::new()
        }
    };
    let use_outs_as_bads = bads.is_empty() && justice.is_empty();
    g.bads = if use_outs_as_bads { outs } else { bads };
    g.bad_names = trim_names(if use_outs_as_bads {
        out_names
    } else {
        bad_names
    });
    g.constraints = cons;
    g.constraint_names = trim_names(constraint_names);
    g.justice = justice;
    g.justice_names = trim_names(justice_names);
    g.fairness = fairness;
    g.fairness_names = trim_names(fairness_names);
    let maxv = g.num_vars();
    for l in g
        .bads
        .iter()
        .chain(&g.constraints)
        .chain(g.justice.iter().flatten())
        .chain(&g.fairness)
        .chain(g.latches.iter().map(|l| &l.next))
    {
        if l >> 1 >= maxv {
            bail!("literal {l} out of range");
        }
    }
    Ok(g)
}

/// Read an AIGER file from `path`, converting liveness properties to safety.
pub fn read_file(path: &std::path::Path) -> Result<Aig> {
    let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    read(&b).with_context(|| format!("parsing {}", path.display()))
}

/// Read an AIGER file from `path`, keeping [`Aig::justice`] and [`Aig::fairness`] raw.
pub fn read_file_raw(path: &std::path::Path) -> Result<Aig> {
    let b = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    read_raw(&b).with_context(|| format!("parsing {}", path.display()))
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn line(&mut self) -> Result<String> {
        if self.pos >= self.b.len() {
            bail!("unexpected end of AIGER file");
        }
        let end = self.b[self.pos..]
            .iter()
            .position(|&c| c == b'\n')
            .map_or(self.b.len(), |e| self.pos + e);
        let s = String::from_utf8_lossy(&self.b[self.pos..end]).into_owned();
        self.pos = end + 1;
        Ok(s)
    }
    fn lit_line(&mut self) -> Result<Lit> {
        Ok(self.line()?.trim().parse()?)
    }
    fn varint(&mut self) -> Result<u32> {
        let mut x: u32 = 0;
        let mut shift = 0u32;
        loop {
            if shift >= 35 {
                bail!("AIGER varint overflow");
            }
            let c = *self
                .b
                .get(self.pos)
                .ok_or_else(|| anyhow!("truncated AND section"))?;
            self.pos += 1;
            if shift == 28 && (c & 0x70) != 0 {
                bail!("AIGER varint overflow");
            }
            x |= ((c & 0x7f) as u32) << shift;
            if c & 0x80 == 0 {
                return Ok(x);
            }
            shift += 7;
        }
    }
}

/// Lower any [`Init::Expr`] latch initializers into standard AIGER 1.9
/// constraints using a single `init_done` latch (`init = 0`, `next = 1`),
/// so the resulting circuit has only constant/free latch resets and can be
/// written to `.aig`/`.aag` without losing initial-state semantics.
pub fn lower_expr_inits(g: &Aig) -> Aig {
    if !g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
        return g.clone();
    }
    let mut out = g.clone();
    let init_done = out.latch(Init::Zero);
    out.set_next(init_done, crate::TRUE);
    out.names
        .insert(init_done >> 1, "__aiger_init_done".to_string());
    let mut eq_pairs = Vec::new();
    for l in &mut out.latches {
        if let Init::Expr(e) = l.init {
            eq_pairs.push((l.lit, e));
            l.init = Init::Free;
        }
    }
    for (lit, e) in eq_pairs {
        let eq = crate::neg(out.xor(lit, e));
        let c = out.or(init_done, eq);
        out.constraints.push(c);
    }
    out
}

fn format_header(tag: &str, max_var: u32, g: &Aig) -> String {
    let mut s = format!(
        "{tag} {} {} {} 0 {}",
        max_var,
        g.inputs.len(),
        g.latches.len(),
        g.num_ands(),
    );
    let nb = g.bads.len();
    let nc = g.constraints.len();
    let nj = g.justice.len();
    let nf = g.fairness.len();
    if nb > 0 || nc > 0 || nj > 0 || nf > 0 {
        s += &format!(" {nb}");
    }
    if nc > 0 || nj > 0 || nf > 0 {
        s += &format!(" {nc}");
    }
    if nj > 0 || nf > 0 {
        s += &format!(" {nj}");
    }
    if nf > 0 {
        s += &format!(" {nf}");
    }
    s.push('\n');
    s
}

fn append_prop_symbols(g: &Aig, out: &mut String) {
    use std::fmt::Write;
    for (idx, name) in g.bad_names.iter().enumerate().take(g.bads.len()) {
        if let Some(name) = name {
            let _ = writeln!(out, "b{idx} {name}");
        }
    }
    for (idx, name) in g
        .constraint_names
        .iter()
        .enumerate()
        .take(g.constraints.len())
    {
        if let Some(name) = name {
            let _ = writeln!(out, "c{idx} {name}");
        }
    }
    for (idx, name) in g.justice_names.iter().enumerate().take(g.justice.len()) {
        if let Some(name) = name {
            let _ = writeln!(out, "j{idx} {name}");
        }
    }
    for (idx, name) in g.fairness_names.iter().enumerate().take(g.fairness.len()) {
        if let Some(name) = name {
            let _ = writeln!(out, "f{idx} {name}");
        }
    }
}

/// ASCII AIGER 1.9 text. Any [`Init::Expr`] latch resets are automatically
/// lowered via [`lower_expr_inits`] so initial-state semantics are preserved.
pub fn write_ascii(g: &Aig) -> String {
    let lowered;
    let g = if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
        lowered = lower_expr_inits(g);
        &lowered
    } else {
        g
    };
    // Renumber: inputs, latches, ands.
    let mut map = vec![0u32; g.nodes.len()];
    let mut next = 1;
    for &i in &g.inputs {
        map[(i >> 1) as usize] = next;
        next += 1;
    }
    for l in &g.latches {
        map[(l.lit >> 1) as usize] = next;
        next += 1;
    }
    for (v, n) in g.nodes.iter().enumerate() {
        if matches!(n, Node::And(..)) {
            map[v] = next;
            next += 1;
        }
    }
    let m = |l: Lit| 2 * map[(l >> 1) as usize] + (l & 1);
    let mut s = format_header("aag", next - 1, g);
    for &i in &g.inputs {
        s += &format!("{}\n", m(i));
    }
    for l in &g.latches {
        let r = match l.init {
            Init::Zero => "0".to_string(),
            Init::One => "1".to_string(),
            Init::Free | Init::Expr(_) => m(l.lit).to_string(),
        };
        s += &format!("{} {} {}\n", m(l.lit), m(l.next), r);
    }
    for &b in &g.bads {
        s += &format!("{}\n", m(b));
    }
    for &c in &g.constraints {
        s += &format!("{}\n", m(c));
    }
    for j in &g.justice {
        s += &format!("{}\n", j.len());
    }
    for j in &g.justice {
        for &lit in j {
            s += &format!("{}\n", m(lit));
        }
    }
    for &f in &g.fairness {
        s += &format!("{}\n", m(f));
    }
    for (v, n) in g.nodes.iter().enumerate() {
        if let Node::And(a, b) = *n {
            s += &format!("{} {} {}\n", 2 * map[v], m(a), m(b));
        }
    }
    append_prop_symbols(g, &mut s);
    s
}

/// Binary AIGER 1.9 (the format ABC and rIC3 read fastest). Any [`Init::Expr`]
/// latch resets are automatically lowered via [`lower_expr_inits`] so
/// initial-state semantics are preserved.
pub fn write_binary(g: &Aig) -> Vec<u8> {
    let lowered;
    let g = if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
        lowered = lower_expr_inits(g);
        &lowered
    } else {
        g
    };
    let mut map = vec![0u32; g.nodes.len()];
    let mut next = 1;
    for &i in &g.inputs {
        map[(i >> 1) as usize] = next;
        next += 1;
    }
    for l in &g.latches {
        map[(l.lit >> 1) as usize] = next;
        next += 1;
    }
    for (v, n) in g.nodes.iter().enumerate() {
        if matches!(n, Node::And(..)) {
            map[v] = next;
            next += 1;
        }
    }
    let m = |l: Lit| 2 * map[(l >> 1) as usize] + (l & 1);
    let mut out = format_header("aig", next - 1, g).into_bytes();
    for l in &g.latches {
        let r = match l.init {
            Init::Zero => String::new(),
            Init::One => " 1".into(),
            Init::Free | Init::Expr(_) => format!(" {}", m(l.lit)),
        };
        out.extend(format!("{}{}\n", m(l.next), r).bytes());
    }
    for &b in g.bads.iter().chain(&g.constraints) {
        out.extend(format!("{}\n", m(b)).bytes());
    }
    for j in &g.justice {
        out.extend(format!("{}\n", j.len()).bytes());
    }
    for j in &g.justice {
        for &lit in j {
            out.extend(format!("{}\n", m(lit)).bytes());
        }
    }
    for &f in &g.fairness {
        out.extend(format!("{}\n", m(f)).bytes());
    }
    let varint = |out: &mut Vec<u8>, mut x: u32| {
        while x >= 0x80 {
            out.push((x as u8 & 0x7f) | 0x80);
            x >>= 7;
        }
        out.push(x as u8);
    };
    for (v, n) in g.nodes.iter().enumerate() {
        if let Node::And(a, b) = *n {
            let lhs = 2 * map[v];
            let (x, y) = (m(a), m(b));
            let (hi, lo) = if x > y { (x, y) } else { (y, x) };
            varint(&mut out, lhs - hi);
            varint(&mut out, hi - lo);
        }
    }
    let mut syms = String::new();
    append_prop_symbols(g, &mut syms);
    out.extend(syms.bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lit_val, neg};

    #[test]
    fn binary_round_trip_keeps_behaviour() {
        let mut g = Aig::new();
        let (a, b) = (g.input(), g.input());
        let l = g.latch(Init::One);
        let x = g.xor(a, l);
        let n = g.and(x, neg(b));
        g.set_next(l, n);
        let bad = g.and(l, b);
        g.bads.push(bad);
        g.constraints.push(neg(a));
        let r = read(&write_binary(&g)).unwrap();
        assert_eq!(
            (
                r.inputs.len(),
                r.latches.len(),
                r.bads.len(),
                r.constraints.len()
            ),
            (2, 1, 1, 1)
        );
        assert_eq!(r.latches[0].init, Init::One);
        for m in 0..8u32 {
            let val = |g: &Aig, l: Lit| {
                let vals = g.eval(|x| {
                    let k = g
                        .inputs
                        .iter()
                        .position(|&i| i == x)
                        .map(|p| m >> p & 1 == 1);
                    k.unwrap_or(m & 4 == 4)
                });
                lit_val(&vals, l)
            };
            assert_eq!(val(&g, g.latches[0].next), val(&r, r.latches[0].next));
            assert_eq!(val(&g, g.bads[0]), val(&r, r.bads[0]));
        }
    }

    #[test]
    fn aiger_1_9_justice_and_fairness() {
        // M=3 I=1 L=1 O=0 A=1 B=0 C=0 J=1 F=1
        // Input 2, Latch 4 (next=6, init=0), J=[2: 2, 4], F=[2], AND 6 = 2 & 5
        let aag = b"aag 3 1 1 0 1 0 0 1 1\n2\n4 6 0\n2\n2\n4\n2\n6 2 5\ni0 req\nl0 st\n";
        let raw = read_raw(aag).unwrap();
        assert_eq!(raw.bads.len(), 0);
        assert_eq!(raw.justice, vec![vec![2, 4]]);
        assert_eq!(raw.fairness, vec![2]);
        let l2s = read(aag).unwrap();
        assert!(l2s.justice.is_empty());
        assert_eq!(l2s.bads.len(), 1);

        // Round-trip justice + fairness through both ASCII and binary writers.
        let aag2 = write_ascii(&raw);
        let raw2 = read_raw(aag2.as_bytes()).unwrap();
        assert_eq!(raw2.justice, raw.justice);
        assert_eq!(raw2.fairness, raw.fairness);

        let aig_bin = write_binary(&raw);
        let raw3 = read_raw(&aig_bin).unwrap();
        assert_eq!(raw3.justice, raw.justice);
        assert_eq!(raw3.fairness, raw.fairness);
    }

    #[test]
    fn lower_expr_inits_removes_expr_resets() {
        let mut g = Aig::new();
        let a = g.input();
        let l = g.latch(Init::Expr(a));
        g.set_next(l, l);
        let bad = g.xor(l, a);
        g.bads.push(bad);
        let lowered = lower_expr_inits(&g);
        assert!(
            !lowered
                .latches
                .iter()
                .any(|q| matches!(q.init, Init::Expr(_))),
            "all Init::Expr latches must be lowered"
        );
        assert_eq!(lowered.latches.len(), 2);
        assert_eq!(lowered.constraints.len(), 1);
        let r = read(&write_binary(&lowered)).unwrap();
        assert_eq!(r.latches.len(), 2);
        assert_eq!(r.constraints.len(), 1);
    }

    #[test]
    fn malformed_aiger_inputs_return_err_instead_of_panicking() {
        // Overflowing header counts: M = I + L + A overflows u32.
        assert!(read(b"aig 1 4294967295 1 0 1\n").is_err());
        // Empty latch line in binary / truncated latch line in ASCII.
        assert!(read(b"aig 1 0 1 0 0\n\n").is_err());
        assert!(read(b"aag 1 0 1 0 0\n2\n").is_err());
        // Multi-byte UTF-8 symbol tag and out-of-range symbol index do not panic or insert bad var.
        let utf8_sym = "aag 1 1 0 0 0 1\n2\n2\n\u{00e9}0 bad_utf8\ni99 oob_input\nl0 oob_latch\n";
        let g = read(utf8_sym.as_bytes()).expect("non-fatal symbol lines parsed safely");
        assert!(g.names.is_empty());
        // 6-byte varint overflow in binary AND section.
        let mut bad_varint = b"aig 3 2 0 0 1\n".to_vec();
        bad_varint.extend_from_slice(&[0x81, 0x81, 0x81, 0x81, 0x81, 0x01]);
        assert!(read(&bad_varint).is_err());
    }
}
