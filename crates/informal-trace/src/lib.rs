//! Counterexample and cover traces as VCD and streamed FST (docs/ui/trace-format.md, D10).
//!
//! An engine's named witness (`informalw 1`: free initial latch values and
//! per-frame inputs by signal name) is replayed on the property's own,
//! unsimplified model, so every input and register gets a value even when
//! the engine solved a simplified copy. The bad (or cover) output must be
//! true at the reported depth, or no trace is written: a trace we cannot
//! replay is never shown. Bits group back into words by their `name[i]`
//! suffix and dotted names into scopes; FPV helpers (`informal_*`) go under an
//! `informal` scope with the property's own lane. Named `output` lines (the
//! slang lowering's combinational nets, in `prop_N.trace.btor2`) are
//! replayed and written too.

#![warn(missing_docs)]

pub mod fst_read;
pub mod fst_write;
mod lz4;
pub mod vcd;

use anyhow::{bail, Context, Result};
use informal_aig::{is_neg, var, Aig, Init, Lit, Node};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// A parsed `informalw 1` witness.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Witness {
    /// Zero-based cycle/step index where the bad or cover target is reached.
    pub depth: usize,
    /// Initial values assigned to free latches at frame 0, keyed by signal name.
    pub init: HashMap<String, bool>,
    /// Per-frame primary input assignments (`frames.len() == depth + 1`).
    pub frames: Vec<HashMap<String, bool>>,
}

/// Parse a named witness. `None` when the text is not one (an external
/// engine's raw output, for example).
pub fn parse_witness(text: &str) -> Option<Witness> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next()? != "informalw 1" {
        return None;
    }
    let mut w = Witness::default();
    let pairs = |rest: &str| -> Option<HashMap<String, bool>> {
        rest.split_whitespace()
            .map(|kv| {
                let (k, v) = kv.rsplit_once('=')?;
                Some((k.to_string(), v == "1"))
            })
            .collect()
    };
    for l in lines {
        let (head, rest) = l.split_once(' ').unwrap_or((l, ""));
        match head {
            "depth" => w.depth = rest.trim().parse().ok()?,
            "init" => w.init = pairs(rest)?,
            h if h.starts_with('@') => {
                let f: usize = h[1..].parse().ok()?;
                if f != w.frames.len() {
                    return None;
                }
                w.frames.push(pairs(rest)?);
            }
            _ => return None,
        }
    }
    (w.frames.len() == w.depth + 1).then_some(w)
}

/// One trace variable: its scope path, leaf name and per-frame value bits
/// (LSB first).
#[derive(Debug, Clone)]
pub struct TraceVar {
    /// Hierarchical scope path enclosing this signal (e.g. `["top", "u_sub"]`).
    pub scope: Vec<String>,
    /// Unqualified leaf signal name.
    pub name: String,
    /// Per-frame bit vectors (LSB first, `None` representing `x`).
    pub bits: Vec<Vec<Option<bool>>>,
}

/// Complete replayed trace ready to emit as VCD and/or chunked FST.
#[derive(Debug, Clone)]
pub struct TraceData {
    /// Name of the counterexample or cover property.
    pub prop: String,
    /// Total number of replayed frames.
    pub frames: usize,
    /// True when each frame represents a half-cycle model step.
    pub half_cycle: bool,
    /// Ordered trace variables (`vars[0]` is always the clock lane).
    pub vars: Vec<TraceVar>,
    /// Optional human-readable notes emitted as `$comment` records.
    pub notes: Vec<String>,
}

impl TraceData {
    /// Render as VCD text.
    pub fn to_vcd(&self) -> String {
        let mut vcd = write_vcd(&self.vars, self.frames, &self.prop, self.half_cycle);
        for note in self.notes.iter().rev() {
            vcd = format!("$comment {note} $end\n{vcd}");
        }
        vcd
    }

    /// Render as GTKWave-standard chunked FST bytes.
    pub fn to_fst(&self) -> Vec<u8> {
        fst_write::write_fst(self)
    }
}

/// Replay `w` on the model at `model` (Btor2 or AIGER) and return structured
/// [`TraceData`] that can be written as both VCD and FST without re-simulating.
pub fn replay_witness(model: &Path, w: &Witness, prop: &str, clock: &str) -> Result<TraceData> {
    let g = informal_aig::load(model).with_context(|| format!("loading {}", model.display()))?;
    let frames = simulate(&g, w)?;
    let bad = |f: usize| g.bads.iter().any(|&b| lit(&frames[f], b));
    if !bad(w.depth) {
        bail!(
            "the witness does not reach the property at depth {}",
            w.depth
        );
    }

    // Named inputs and latches, grouped into words by `name[i]`.
    // A design on both clock edges: one frame is half a clock cycle, and
    // the model's clock phase register gives the clock's level in it.
    let half_cycle = g.latches.iter().any(|l| {
        g.names
            .get(&var(l.lit))
            .is_some_and(|n| split_index(n).0 == HALF_CYCLE)
    });
    let clock_leaf = clock.rsplit('.').next().unwrap_or(clock);
    let mut clock_input = None;
    let mut words: BTreeMap<String, Vec<(usize, u32)>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let named = g
        .inputs
        .iter()
        .map(|&i| var(i))
        .chain(g.latches.iter().map(|l| var(l.lit)));
    for v in named {
        let Some(n) = g.names.get(&v) else { continue };
        let (base, idx) = split_index(n);
        // The clock input itself: the clock lane shows it.
        if half_cycle
            && base
                .split_once('.')
                .is_some_and(|(_, leaf)| leaf == clock_leaf)
        {
            clock_input = Some(v);
            continue;
        }
        if !words.contains_key(base) {
            order.push(base.to_string());
        }
        words.entry(base.to_string()).or_default().push((idx, v));
    }
    let top = order
        .iter()
        .find_map(|n| n.split_once('.').map(|(t, _)| t.to_string()))
        .unwrap_or_else(|| "top".into());
    let mut vars = vec![TraceVar {
        scope: vec![top.clone()],
        name: clock_leaf.to_string(),
        // One step per clock cycle: the clock is drawn, rising with each
        // frame. Otherwise the model drives the clock input, and the lane
        // shows its level in each frame.
        bits: match clock_input {
            Some(v) => (0..frames.len())
                .map(|f| vec![Some(frames[f][v as usize])])
                .collect(),
            None => Vec::new(),
        },
    }];
    for base in &order {
        let bits_of = &words[base];
        let width = bits_of.iter().map(|&(i, _)| i + 1).max().unwrap_or(1);
        let mut parts: Vec<String> = base.split('.').map(str::to_string).collect();
        let leaf = parts.pop().unwrap_or_default();
        // FPV helpers: the harness's own, and svlang's tick counters for
        // properties written in the RTL.
        if leaf.starts_with("informal_") || leaf.starts_with("_sva_") {
            parts = vec!["informal".into()];
        } else if parts.is_empty() {
            parts.push(top.clone());
        }
        let bits = (0..frames.len())
            .map(|f| {
                let mut b = vec![None; width];
                for &(i, v) in bits_of {
                    b[i] = Some(frames[f][v as usize]);
                }
                b
            })
            .collect();
        vars.push(TraceVar {
            scope: parts,
            name: leaf,
            bits,
        });
    }
    // Combinational nets the model names with `output` lines (the slang
    // lowering's trace section), unless an input or register already has
    // the name. Their values come from the replay like everything else.
    for (n, bits_of) in &g.outputs {
        if words.contains_key(n.as_str()) || bits_of.is_empty() {
            continue;
        }
        let mut parts: Vec<String> = n.split('.').map(str::to_string).collect();
        let leaf = parts.pop().unwrap_or_default();
        if leaf.starts_with("informal_") {
            continue;
        }
        if parts.is_empty() {
            parts.push(top.clone());
        }
        let bits = (0..frames.len())
            .map(|f| bits_of.iter().map(|&b| Some(lit(&frames[f], b))).collect())
            .collect();
        vars.push(TraceVar {
            scope: parts,
            name: leaf,
            bits,
        });
    }
    vars.push(TraceVar {
        scope: vec!["informal".into()],
        name: prop.to_string(),
        bits: (0..frames.len()).map(|f| vec![Some(bad(f))]).collect(),
    });
    let mut notes = Vec::new();
    // A liveness counterexample: the frame the loop starts in. The last
    // frame has that frame's state again, and the trace goes round from
    // there for ever.
    let pick = g.inputs.iter().find(|&&i| {
        g.names
            .get(&var(i))
            .is_some_and(|n| n == informal_aig::l2s::SAVE)
    });
    if let Some(&pick) = pick {
        if let Some(start) = informal_aig::l2s::lasso(
            &(0..frames.len())
                .map(|f| frames[f][var(pick) as usize])
                .collect::<Vec<_>>(),
        ) {
            notes.push(format!(
                "liveness: frame {} has the state of frame {start} again; the frames from {start} on repeat for ever",
                frames.len() - 1
            ));
        }
    }
    Ok(TraceData {
        prop: prop.to_string(),
        frames: frames.len(),
        half_cycle,
        vars,
        notes,
    })
}

/// Replay `w` on the model at `model` (Btor2 or AIGER) and write the trace
/// as VCD text. `prop` names the property lane, `clock` the clock signal.
pub fn vcd_from_witness(model: &Path, w: &Witness, prop: &str, clock: &str) -> Result<String> {
    Ok(replay_witness(model, w, prop, clock)?.to_vcd())
}

/// Replay `w` on the model at `model` and write the trace as chunked FST bytes.
pub fn fst_from_witness(model: &Path, w: &Witness, prop: &str, clock: &str) -> Result<Vec<u8>> {
    Ok(replay_witness(model, w, prop, clock)?.to_fst())
}

/// Sibling `.fst` path for a `.vcd` trace path (or itself if already `.fst`).
pub fn fst_sibling(path: &Path) -> PathBuf {
    if path.extension().is_some_and(|e| e == "fst") {
        path.to_path_buf()
    } else {
        path.with_extension("fst")
    }
}

/// `q[3]` -> ("q", 3); `en` -> ("en", 0).
fn split_index(n: &str) -> (&str, usize) {
    if let Some(open) = n.strip_suffix(']').and_then(|s| s.rfind('[')) {
        if let Ok(i) = n[open + 1..n.len() - 1].parse() {
            return (&n[..open], i);
        }
    }
    (n, 0)
}

fn lit(val: &[bool], l: Lit) -> bool {
    val[var(l) as usize] ^ is_neg(l)
}

/// Node values per frame, 0..=depth. Inputs and free initial latches the
/// witness does not name are 0 (they are don't-cares for the property:
/// the engine's simplified model did not need them). Constraints must hold.
fn simulate(g: &Aig, w: &Witness) -> Result<Vec<Vec<bool>>> {
    let named = |m: &HashMap<String, bool>, v: u32| {
        g.names
            .get(&v)
            .and_then(|n| m.get(n))
            .copied()
            .unwrap_or(false)
    };
    let mut state: Vec<bool> = g
        .latches
        .iter()
        .map(|l| match l.init {
            Init::Zero => false,
            Init::One => true,
            _ => named(&w.init, var(l.lit)),
        })
        .collect();
    let has_expr_init = g.latches.iter().any(|l| matches!(l.init, Init::Expr(_)));
    let mut out = Vec::with_capacity(w.depth + 1);
    for (f, frame) in w.frames[..=w.depth].iter().enumerate() {
        let mut val = vec![false; g.nodes.len()];
        if f == 0 && has_expr_init {
            // Evaluate frame 0 in topological order over latch `Init::Expr`
            // dependencies so chained initializers (even forward references)
            // resolve to their exact cycle-0 values in O(|nodes|).
            let mut latch_of = vec![None; g.nodes.len()];
            for (i, l) in g.latches.iter().enumerate() {
                let v = var(l.lit) as usize;
                latch_of[v] = Some(i);
                val[v] = state[i];
            }
            let mut visit = vec![0u8; g.nodes.len()]; // 0=unvisited, 1=visiting, 2=done
            let mut stack: Vec<(usize, bool)> = Vec::new();
            for root in 0..g.nodes.len() {
                if visit[root] == 2 {
                    continue;
                }
                stack.push((root, false));
                while let Some((u, post)) = stack.pop() {
                    if visit[u] == 2 {
                        continue;
                    }
                    if post {
                        match g.nodes[u] {
                            Node::Latch => {
                                if let Some(i) = latch_of[u] {
                                    if let Init::Expr(e) = g.latches[i].init {
                                        let b = lit(&val, e);
                                        val[u] = b;
                                        state[i] = b;
                                    }
                                }
                            }
                            Node::And(a, b) => {
                                val[u] = lit(&val, a) && lit(&val, b);
                            }
                            _ => {}
                        }
                        visit[u] = 2;
                        continue;
                    }
                    if visit[u] == 1 {
                        // Cyclic `Init::Expr` guard: keep witness/default seed.
                        continue;
                    }
                    match g.nodes[u] {
                        Node::Const => {
                            val[u] = false;
                            visit[u] = 2;
                        }
                        Node::Input => {
                            val[u] = named(frame, u as u32);
                            visit[u] = 2;
                        }
                        Node::Latch => {
                            if let Some(i) = latch_of[u] {
                                match g.latches[i].init {
                                    Init::Expr(e) => {
                                        visit[u] = 1;
                                        stack.push((u, true));
                                        let dep = var(e) as usize;
                                        if visit[dep] == 0 {
                                            stack.push((dep, false));
                                        }
                                    }
                                    _ => {
                                        val[u] = state[i];
                                        visit[u] = 2;
                                    }
                                }
                            } else {
                                visit[u] = 2;
                            }
                        }
                        Node::And(a, b) => {
                            visit[u] = 1;
                            stack.push((u, true));
                            for dep in [var(a) as usize, var(b) as usize] {
                                if visit[dep] == 0 {
                                    stack.push((dep, false));
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let mut li = 0;
            for v in 0..g.nodes.len() {
                val[v] = match g.nodes[v] {
                    Node::Const => false,
                    Node::Input => named(frame, v as u32),
                    Node::Latch => {
                        li += 1;
                        state[li - 1]
                    }
                    Node::And(a, b) => lit(&val, a) && lit(&val, b),
                };
            }
        }
        if let Some(c) = g.constraints.iter().position(|&c| !lit(&val, c)) {
            bail!("the witness breaks constraint {c} at frame {f}");
        }
        for (i, l) in g.latches.iter().enumerate() {
            state[i] = lit(&val, l.next);
        }
        out.push(val);
    }
    Ok(out)
}

/// VCD identifier for variable `i`: printable ASCII from `!`, base 94.
fn ident(mut i: usize) -> String {
    let mut s = String::new();
    loop {
        s.push((b'!' + (i % 94) as u8) as char);
        i /= 94;
        if i == 0 {
            return s;
        }
        i -= 1;
    }
}

pub(crate) fn bits_text(b: &[Option<bool>]) -> String {
    b.iter()
        .rev()
        .map(|x| match x {
            Some(true) => '1',
            Some(false) => '0',
            None => 'x',
        })
        .collect()
}

/// The name of the clock phase register in the model of a design on both
/// clock edges (`informal-svlang` names it through `svlang::btor2`).
pub const HALF_CYCLE: &str = "informal_clock_phase";

/// One cycle is 10 time units: values change at 10f with the clock rising,
/// the clock falls at 10f + 5. `vars[0]` is the clock. With `half_cycle`
/// (a design on both clock edges or several clocks) one frame is one model
/// step of a clock the model drives: the clock lane shows the clock input's
/// level in each frame (low in even frames and high in odd ones when the
/// model does not name it), and changes at 10f with the values.
fn write_vcd(vars: &[TraceVar], frames: usize, prop: &str, half_cycle: bool) -> String {
    let mut s = String::new();
    let unit = if half_cycle { "model steps" } else { "cycles" };
    let _ = writeln!(s, "$comment informal trace of {prop}: {frames} {unit} $end");
    s += "$timescale 1ns $end\n";
    // Scopes in first-seen order; variables grouped under them.
    let mut scopes: Vec<&[String]> = Vec::new();
    for v in vars {
        if !scopes.contains(&v.scope.as_slice()) {
            scopes.push(&v.scope);
        }
    }
    for sc in &scopes {
        for part in sc.iter() {
            let _ = writeln!(s, "$scope module {part} $end");
        }
        for (i, v) in vars
            .iter()
            .enumerate()
            .filter(|(_, v)| v.scope.as_slice() == *sc)
        {
            let width = if i == 0 {
                1
            } else {
                v.bits.first().map_or(1, Vec::len)
            };
            let kind = if i == 0 { "wire" } else { "reg" };
            let range = if width > 1 {
                format!(" [{}:0]", width - 1)
            } else {
                String::new()
            };
            let _ = writeln!(s, "$var {kind} {width} {} {}{range} $end", ident(i), v.name);
        }
        for _ in sc.iter() {
            s += "$upscope $end\n";
        }
    }
    s += "$enddefinitions $end\n";
    let mut last: Vec<Option<String>> = vec![None; vars.len()];
    for f in 0..frames {
        let _ = writeln!(s, "#{}", 10 * f);
        if f == 0 {
            s += "$dumpvars\n";
        }
        let level = match vars[0]
            .bits
            .get(f)
            .and_then(|b| b.first().copied().flatten())
        {
            Some(l) => u8::from(l),
            None if half_cycle => (f % 2) as u8,
            None => 1,
        };
        let _ = writeln!(s, "{level}{}", ident(0));
        for (i, v) in vars.iter().enumerate().skip(1) {
            let b = &v.bits[f];
            let text = bits_text(b);
            if last[i].as_deref() == Some(text.as_str()) {
                continue;
            }
            if b.len() == 1 {
                let _ = writeln!(s, "{text}{}", ident(i));
            } else {
                let _ = writeln!(s, "b{text} {}", ident(i));
            }
            last[i] = Some(text);
        }
        if f == 0 {
            s += "$end\n";
        }
        if !half_cycle {
            let _ = writeln!(s, "#{}\n0{}", 10 * f + 5, ident(0));
        }
    }
    let _ = writeln!(s, "#{}", 10 * frames);
    s
}

/// A file name for a property's trace: `<prop>.vcd`, with characters that
/// do not belong in a file name replaced.
pub fn file_name(prop: &str) -> String {
    let safe: String = prop
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_-.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{}.vcd", safe.trim_start_matches('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    // A 2-bit counter with an enable input; bad when it reaches 3.
    const MODEL: &str = "\
1 sort bitvec 1
2 sort bitvec 2
3 input 1 top.en
4 state 2 top.q
5 zero 2
6 init 2 4 5
7 one 2
8 add 2 4 7
9 ite 2 3 8 4
10 next 2 4 9
11 constd 2 3
12 eq 1 4 11
13 bad 12
";

    fn model() -> std::path::PathBuf {
        let p =
            std::env::temp_dir().join(format!("informal-trace-test-{}.btor2", std::process::id()));
        std::fs::write(&p, MODEL).unwrap();
        p
    }

    #[test]
    fn parses_witness() {
        let w =
            parse_witness("informalw 1\ndepth 1\ninit a=1\n@0 top.en=1 top.q[0]=0\n@1\n").unwrap();
        assert_eq!(w.depth, 1);
        assert!(w.init["a"]);
        assert!(!w.frames[0]["top.q[0]"]);
        assert!(w.frames[1].is_empty());
        assert!(parse_witness("sat\nb0\n").is_none());
        assert!(parse_witness("informalw 1\ndepth 2\ninit\n@0\n").is_none());
    }

    #[test]
    fn replays_and_writes_vcd() {
        let p = model();
        // en low in frame 1: q = 0,1,1,2,3
        let mut w = Witness {
            depth: 4,
            ..Default::default()
        };
        for f in 0..5 {
            w.frames.push([("top.en".to_string(), f != 1)].into());
        }
        let vcd = vcd_from_witness(&p, &w, "a_never3", "clk").unwrap();
        assert!(vcd.contains("$scope module top $end"), "{vcd}");
        assert!(vcd.contains("$var wire 1 ! clk $end"));
        assert!(vcd.contains("$var reg 2 # q [1:0] $end"), "{vcd}");
        assert!(
            vcd.contains("$scope module informal $end\n$var reg 1 $ a_never3 $end"),
            "{vcd}"
        );
        // q at frame 4 (#40) is 3; the property lane rises there.
        let at40 = vcd
            .split("#40\n")
            .nth(1)
            .unwrap()
            .split("#45")
            .next()
            .unwrap();
        assert!(at40.contains("b11 #") && at40.contains("1$"), "{at40}");
        assert!(vcd.trim_end().ends_with("#50"));

        // Stopping one frame short does not reach the bad state.
        w.depth = 3;
        w.frames.pop();
        assert!(vcd_from_witness(&p, &w, "a_never3", "clk").is_err());
        let _ = std::fs::remove_file(p);
    }

    #[test]
    fn names() {
        assert_eq!(split_index("counter.q[12]"), ("counter.q", 12));
        assert_eq!(split_index("en"), ("en", 0));
        assert_eq!(split_index("a[b]"), ("a[b]", 0));
        assert_eq!(file_name("a_never9"), "a_never9.vcd");
        assert_eq!(file_name("../x/y z"), "_x_y_z.vcd");
        assert_eq!(ident(0), "!");
        assert_eq!(ident(93), "~");
        assert_eq!(ident(94), "!!");
    }

    #[test]
    fn fst_roundtrip_and_windowed_streaming_across_blocks() {
        // Synthetic 1,000-cycle multi-signal trace split across 64-frame FST VC blocks (16 blocks).
        let frames = 1000usize;
        let mut vars = vec![TraceVar {
            scope: vec!["dut".into()],
            name: "clk".into(),
            bits: Vec::new(),
        }];
        vars.push(TraceVar {
            scope: vec!["dut".into()],
            name: "cnt".into(),
            bits: (0..frames)
                .map(|f| {
                    let v = (f * 3 + 1) & 0xff;
                    (0..8).map(|b| Some(((v >> b) & 1) == 1)).collect()
                })
                .collect(),
        });
        vars.push(TraceVar {
            scope: vec!["dut".into(), "sub".into()],
            name: "flag".into(),
            bits: (0..frames).map(|f| vec![Some((f / 17) % 2 == 1)]).collect(),
        });
        vars.push(TraceVar {
            scope: vec!["dut".into()],
            name: "maybe_x".into(),
            bits: (0..frames)
                .map(|f| {
                    if f % 100 == 0 {
                        vec![None, Some(true)]
                    } else {
                        vec![Some(false), Some(true)]
                    }
                })
                .collect(),
        });
        let data = TraceData {
            prop: "a_deep".into(),
            frames,
            half_cycle: false,
            vars,
            notes: vec!["liveness: loop at 42".into()],
        };
        let bytes = fst_write::write_fst_chunked(&data, 64);
        let mut reader = fst_read::FstReader::from_bytes(bytes.clone()).unwrap();
        let meta = reader.meta();
        assert_eq!(meta.frames, 1000);
        assert!(!meta.steps);
        assert_eq!(meta.block_count, 16);
        assert_eq!(meta.signals.len(), 4);
        let cnt_idx = meta
            .signals
            .iter()
            .position(|s| s.name == "dut.cnt")
            .unwrap();
        let flag_idx = meta
            .signals
            .iter()
            .position(|s| s.name == "dut.sub.flag")
            .unwrap();
        assert_eq!(meta.signals[cnt_idx].width, 8);
        assert_eq!(meta.notes, ["liveness: loop at 42"]);

        // Windowed read in the middle ([520..=560]) must touch at most 2 blocks (not all 16!)
        // and only decode the 2 selected signals (`dut.cnt` and `dut.sub.flag`).
        let win = reader
            .read_window(520, 560, Some(&[cnt_idx, flag_idx]))
            .unwrap();
        assert!(
            win.blocks_read <= 2,
            "expected windowed read to skip other blocks, read {}",
            win.blocks_read
        );
        assert_eq!(win.signals.len(), 2);
        // Verify exact value at every frame in [520..=560].
        let val_at = |runs: &[(usize, String)], f: usize| -> String {
            let idx = runs.partition_point(|(rf, _)| *rf <= f).saturating_sub(1);
            runs[idx].1.clone()
        };
        for f in 520..=560 {
            let want_cnt = format!("{:08b}", (f * 3 + 1) & 0xff);
            assert_eq!(val_at(&win.signals[0].runs, f), want_cnt, "cnt@{f}");
            let want_flag = if (f / 17) % 2 == 1 { "1" } else { "0" };
            assert_eq!(val_at(&win.signals[1].runs, f), want_flag, "flag@{f}");
        }

        // Cross-check with real GTKWave `fst2vcd` when installed on PATH.
        if let Ok(status) = std::process::Command::new("fst2vcd").arg("--help").output() {
            if status.status.success() || !status.stderr.is_empty() || !status.stdout.is_empty() {
                let p = std::env::temp_dir()
                    .join(format!("informal-fst-interop-{}.fst", std::process::id()));
                std::fs::write(&p, &bytes).unwrap();
                let out = std::process::Command::new("fst2vcd")
                    .arg(&p)
                    .output()
                    .unwrap();
                let _ = std::fs::remove_file(&p);
                assert!(
                    out.status.success(),
                    "fst2vcd rejected InFormal FST: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                let vcd_out = String::from_utf8_lossy(&out.stdout);
                assert!(vcd_out.contains("$scope module dut $end"), "{vcd_out}");
                assert!(vcd_out.contains("cnt [7:0]"), "{vcd_out}");
                assert!(vcd_out.contains("#5200"), "missing #5200 in fst2vcd output");
                assert!(vcd_out.contains("#9990"), "missing #9990 in fst2vcd output");
            }
        }
    }

    #[test]
    fn chained_init_expr_latches_resolve_in_topological_order() {
        // Latch A (defined first) initializes from Latch B, which initializes
        // from Latch C (Init::One), negated through an inverted literal:
        //   C = 1, B = !C = 0, A = !B = 1.
        // Without topological/fixpoint evaluation, A would see stale B=0 or
        // inverted chains would fail to propagate.
        let mut g = Aig::new();
        let l_a = g.latch(Init::Zero);
        let l_b = g.latch(Init::Zero);
        let l_c = g.latch(Init::One);
        // Also chain through an AND gate: D = A & C (defined before A's init!).
        let a_and_c = g.and(l_a, l_c);
        let l_d = g.latch(Init::Expr(a_and_c));
        // Wire forward-referencing chained Init::Expr:
        // A depends on !B, B depends on !C, C = 1 => C=1, B=0, A=1, D=1.
        g.latches[0].init = Init::Expr(informal_aig::neg(l_b));
        g.latches[1].init = Init::Expr(informal_aig::neg(l_c));
        // Also test a 3-hop positive chain: E -> F -> G -> One (all defined in reverse order).
        let l_e = g.latch(Init::Zero);
        let l_f = g.latch(Init::Zero);
        let l_g = g.latch(Init::One);
        g.latches[4].init = Init::Expr(l_f);
        g.latches[5].init = Init::Expr(l_g);
        g.bads.push(l_e);

        let w = Witness {
            depth: 0,
            init: HashMap::new(),
            frames: vec![HashMap::new()],
        };
        let frames = simulate(&g, &w).expect("simulate");
        assert!(lit(&frames[0], l_c), "C should be 1");
        assert!(!lit(&frames[0], l_b), "B = !C should be 0");
        assert!(lit(&frames[0], l_a), "A = !B should be 1");
        assert!(lit(&frames[0], l_d), "D = A & C should be 1");
        assert!(lit(&frames[0], l_g), "G should be 1");
        assert!(lit(&frames[0], l_f), "F = G should be 1");
        assert!(lit(&frames[0], l_e), "E = F should be 1");
    }
}
