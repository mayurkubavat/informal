//! External certificate generation and `.cert.json` summary export.

mod circuit;

#[cfg(test)]
mod tests;

pub use circuit::{witness_circuit, witness_file, witness_file_ascii, Witness};

use crate::certify::{self, Trace};
use anyhow::{bail, Context};
use informal_aig::{aiger, Aig, Init};
use informal_engine::{Certificate, Verdict};
use std::path::{Path, PathBuf};

fn parse_bits(s: &str, n: usize, what: &str) -> Result<Vec<bool>, String> {
    if s.len() != n || !s.bytes().all(|c| c == b'0' || c == b'1') {
        return Err(format!("trace: {what} is not {n} characters of 0 and 1"));
    }
    Ok(s.bytes().map(|c| c == b'1').collect())
}

/// The trace of a certificate, by latch and input index of `g`.
fn trace_of(g: &Aig, init: &str, inputs: &[String]) -> Result<Trace, String> {
    if inputs.is_empty() {
        return Err("trace: no steps".into());
    }
    Ok(Trace {
        init: parse_bits(init, g.latches.len(), "the initial state")?,
        inputs: inputs
            .iter()
            .map(|f| parse_bits(f, g.inputs.len(), "a step"))
            .collect::<Result<_, _>>()?,
    })
}

/// An UNSAFE certificate as an AIGER witness: `1`, the bad output reached,
/// the initial latch values, the input values of every step, `.`. The
/// trace is replayed on `g` first: one that does not reach a bad state is
/// an error, not a file.
pub fn aiger_witness(g: &Aig, init: &str, inputs: &[String]) -> Result<String, String> {
    if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
        return Err(
            "an initial value given by an expression cannot be written as an AIGER witness".into(),
        );
    }
    let t = trace_of(g, init, inputs)?;
    let bad = certify::replay_unsafe_bad(g, inputs.len() - 1, &t)?;
    let mut s = format!("1\nb{bad}\n");
    for (l, &v) in g.latches.iter().zip(&t.init) {
        s.push(match l.init {
            Init::Zero => '0',
            Init::One => '1',
            _ if v => '1',
            _ => '0',
        });
    }
    s.push('\n');
    for f in inputs {
        s += f;
        s.push('\n');
    }
    s += ".\n";
    Ok(s)
}

fn msb_bits(bits: &[bool], offset: usize, width: usize) -> String {
    (offset..offset + width)
        .rev()
        .map(|i| if bits[i] { '1' } else { '0' })
        .collect()
}

fn push_btor_assignment(out: &mut String, idx: usize, val: &str, name: &str, suffix: &str) {
    use std::fmt::Write;
    if !name.is_empty() && name.bytes().all(|b| !b.is_ascii_whitespace()) {
        let _ = writeln!(out, "{idx} {val} {name}{suffix}");
    } else {
        let _ = writeln!(out, "{idx} {val}");
    }
}

/// An UNSAFE certificate as a native Btor2 witness for `BtorSim` (`btorsim -c`):
/// `sat`, `b<bad>`, `#0` (uninitialized bit-vector states, MSB-first),
/// `@0 .. @d` (inputs, plus `#k` for any state without a `next` line), `.`.
///
/// The bit-level trace is replayed on `g` first so only a sound trace that
/// holds all constraints and fires `b<bad>` at the last step is emitted.
pub fn btor2_witness(
    model: &informal_ir::Model,
    g: &Aig,
    init: &str,
    inputs: &[String],
) -> Result<String, String> {
    if model.lines().any(|l| l.op == informal_ir::Op::Justice) {
        return Err("liveness (justice) Btor2 witnesses are not supported yet".into());
    }
    let layout = informal_aig::btor::bit_layout(model).map_err(|e| format!("{e:#}"))?;
    if g.latches.len() != layout.total_latches || g.inputs.len() != layout.total_inputs {
        return Err(format!(
            "Btor2 bit layout mismatch: AIG has {} latches/{} inputs, layout has {}/{}",
            g.latches.len(),
            g.inputs.len(),
            layout.total_latches,
            layout.total_inputs
        ));
    }
    let t = trace_of(g, init, inputs)?;
    let bad = certify::replay_unsafe_bad(g, inputs.len() - 1, &t)?;
    let has_free_next = layout
        .states
        .iter()
        .any(|s| s.free_next_input_offset.is_some());

    let mut out = format!("sat\nb{bad}\n#0\n");
    for st in &layout.states {
        if !st.has_init {
            let val = msb_bits(&t.init, st.latch_offset, st.width);
            push_btor_assignment(&mut out, st.state_idx, &val, &st.name, "#0");
        }
    }
    for (k, frame) in t.inputs.iter().enumerate() {
        if k > 0 && has_free_next {
            use std::fmt::Write;
            let _ = writeln!(out, "#{k}");
            let prev = &t.inputs[k - 1];
            let suffix = format!("#{k}");
            for st in &layout.states {
                if let Some(off) = st.free_next_input_offset {
                    let val = msb_bits(prev, off, st.width);
                    push_btor_assignment(&mut out, st.state_idx, &val, &st.name, &suffix);
                }
            }
        }
        {
            use std::fmt::Write;
            let _ = writeln!(out, "@{k}");
        }
        let suffix = format!("@{k}");
        for inp in &layout.inputs {
            let val = msb_bits(frame, inp.input_offset, inp.width);
            push_btor_assignment(&mut out, inp.input_idx, &val, &inp.name, &suffix);
        }
    }
    out += ".\n";
    Ok(out)
}

/// What [`write()`] wrote for one verdict: the summary it leaves in the
/// certificate directory as `<model>.cert.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Summary {
    /// Version of this summary's layout.
    pub informal_certificate: u32,
    /// The model the verdict is about, as it was given.
    pub model: String,
    /// Lowercase verdict string (`"safe"` or `"unsafe"`).
    pub verdict: String,
    /// Name of the engine that produced the verdict.
    pub engine: String,
    /// `invariant`, `k-induction`, `two-step`, `trace`, or `none`.
    pub evidence: String,
    /// The depth of a k-induction proof: `k` good states in a row are
    /// followed by a good one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub k: Option<u32>,
    /// The file to give the checker, in the same directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// `certifaiger` or `aigsim`; absent when there is nothing to check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checker: Option<String>,
    /// The AIGER model the checker reads when it is not `model` itself: a
    /// Btor2 model bit-blasted by InFormal, in the same directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_level_model: Option<String>,
    /// Why there is no file, or what the check does not cover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Summary {
    /// One line for the console.
    pub fn line(&self) -> String {
        match (&self.file, &self.checker) {
            (Some(f), Some(c)) => format!("certificate: {f} ({}, for {c})", self.evidence),
            _ => format!(
                "certificate: none ({})",
                self.note.as_deref().unwrap_or("no reason given")
            ),
        }
    }
}

/// Write the certificate of a definitive verdict on `model` into `dir`
/// (created when missing): the file for the outside checker when there is
/// one, and always `<model file name>.cert.json`, which says what was
/// written or why nothing could be. Returns the summary.
pub fn write(
    dir: &Path,
    model: &Path,
    engine: &str,
    verdict: &Verdict,
    cert: Option<&Certificate>,
) -> anyhow::Result<Summary> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = model
        .file_name()
        .and_then(|n| n.to_str())
        .context("the model path has no file name")?
        .to_string();
    let prefix = file_prefix(dir, &name, model);
    let mut s = Summary {
        informal_certificate: 1,
        model: model.display().to_string(),
        verdict: verdict.label().into(),
        engine: engine.into(),
        evidence: cert.map_or("none", |c| c.kind()).into(),
        k: match cert {
            Some(Certificate::KInduction { k, .. } | Certificate::TwoStepKInduction { k, .. }) => {
                Some(*k)
            }
            _ => None,
        },
        file: None,
        checker: None,
        bit_level_model: None,
        note: None,
    };
    let put = |file: &str, bytes: &[u8]| -> anyhow::Result<()> {
        let p = dir.join(file);
        std::fs::write(&p, bytes).with_context(|| format!("writing {}", p.display()))
    };
    let outcome: Result<(), String> = (|| {
        let cert = cert.ok_or_else(|| format!("{engine} gives no certificate"))?;
        let g = informal_aig::load(model).map_err(|e| format!("cannot reload the model: {e:#}"))?;
        let aiger = matches!(
            model.extension().and_then(|e| e.to_str()),
            Some("aig" | "aag")
        );
        let mut notes = Vec::new();
        if !aiger {
            if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
                return Err(
                    "the model has initial values given by expressions, which AIGER cannot hold"
                        .into(),
                );
            }
            notes.push("checked at bit level: the bit-blaster is trusted");
            if g.names
                .values()
                .any(|n| n.starts_with(informal_aig::l2s::HELPER))
            {
                notes.push("a liveness property, checked as safety: that step is trusted too");
            }
        }
        let (file, bytes, checker) = match (verdict, cert) {
            (Verdict::Unsafe { .. }, Certificate::Trace { init, inputs }) => (
                format!("{prefix}.trace"),
                aiger_witness(&g, init, inputs)?.into_bytes(),
                "aigsim",
            ),
            (Verdict::Safe, c) if !matches!(c, Certificate::Trace { .. }) => {
                let w = witness_circuit(&g, c)?;
                let model_name = if aiger {
                    name.clone()
                } else {
                    format!("{prefix}.model.aig")
                };
                (
                    format!("{prefix}.cert.aig"),
                    witness_file(&g, &w, &model_name),
                    "certifaiger",
                )
            }
            _ => return Err("the certificate does not fit the verdict".into()),
        };
        let io = |e: anyhow::Error| format!("{e:#}");
        if !aiger {
            let m = format!("{prefix}.model.aig");
            put(&m, &aiger::write_binary(&g)).map_err(io)?;
            s.bit_level_model = Some(m);
        }
        put(&file, &bytes).map_err(io)?;
        s.file = Some(file);
        s.checker = Some(checker.into());
        if !notes.is_empty() {
            s.note = Some(notes.join("; "));
        }
        Ok(())
    })();
    if let Err(e) = outcome {
        s.note = Some(e);
    }
    let json = serde_json::to_string_pretty(&s)?;
    put(&format!("{prefix}.cert.json"), (json + "\n").as_bytes())?;
    Ok(s)
}

/// The start of the file names a model's certificate gets in `dir`: its
/// file name, unless `dir` already holds the summary of another model with
/// that file name (two `analog.aig` from different directories, say); then
/// the file name and a hash of the model's path, so neither overwrites the
/// other.
fn file_prefix(dir: &Path, name: &str, model: &Path) -> String {
    let path = model.display().to_string();
    let taken_by_other = std::fs::read_to_string(dir.join(format!("{name}.cert.json")))
        .ok()
        .and_then(|t| serde_json::from_str::<Summary>(&t).ok())
        .is_some_and(|s| s.model != path);
    if !taken_by_other {
        return name.to_string();
    }
    let h = path.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    format!("{name}~{:08x}", h as u32)
}

/// The summaries in a certificate directory, by file name.
pub fn summaries(dir: &Path) -> anyhow::Result<Vec<(PathBuf, Summary)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let p = e?.path();
        if !p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".cert.json"))
        {
            continue;
        }
        let text = std::fs::read_to_string(&p)?;
        let Ok(s) = serde_json::from_str(&text) else {
            bail!("{} is not a certificate summary", p.display());
        };
        out.push((p, s));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}
