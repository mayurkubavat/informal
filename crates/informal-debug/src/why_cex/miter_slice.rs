//! VCD trace decoding and target resolution for FPV, SEC, X-propagation, and SPV
//! counterexample slicing.

use crate::session::{Session, Status};
use std::collections::{HashMap, HashSet};

pub(super) struct ParsedVcd {
    pub(super) frames: usize,
    /// Map from full VCD signal name -> per-frame LSB-first 4-state bits
    /// (`Some(true)` = 1, `Some(false)` = 0, `None` = x/z).
    pub(super) by_name: HashMap<String, Vec<Vec<Option<bool>>>>,
    pub(super) clocks: HashSet<String>,
}

pub(super) fn parse_vcd_bits(vcd_text: &str) -> Result<ParsedVcd, String> {
    let parsed = informal_trace::vcd::parse_vcd(vcd_text)?;
    let frames = parsed.frames;
    let mut by_name = HashMap::with_capacity(parsed.signals.len());
    let mut clocks = HashSet::new();
    for sig in &parsed.signals {
        if sig.clock {
            clocks.insert(sig.name.clone());
        }
        by_name.insert(sig.name.clone(), sig.expand_bits_4state(frames));
    }
    Ok(ParsedVcd {
        frames,
        by_name,
        clocks,
    })
}

pub(super) fn msb_str_to_lsb(msb: &str, width: usize) -> Vec<Option<bool>> {
    let mut out = vec![Some(false); width];
    let bytes = msb.as_bytes();
    for (bit_pos, slot) in out.iter_mut().enumerate() {
        if bit_pos < bytes.len() {
            *slot = match bytes[bytes.len() - 1 - bit_pos] {
                b'1' => Some(true),
                b'0' => Some(false),
                _ => None,
            };
        }
    }
    out
}

pub(super) fn is_helper_name(name: &str) -> bool {
    let leaf = name.rsplit('.').next().unwrap_or(name);
    name.starts_with("informal.")
        || leaf.starts_with("informal_")
        || leaf.starts_with("_sva_")
        || leaf.starts_with("miter_")
}

pub(super) fn lookup_vcd<'a>(
    vcd: &'a ParsedVcd,
    sym: &str,
    top_prefix: &str,
) -> Option<&'a Vec<Vec<Option<bool>>>> {
    let leaf = sym.rsplit('.').next().unwrap_or(sym);
    vcd.by_name
        .get(sym)
        .or_else(|| {
            if !sym.contains('.') {
                let prefix = if top_prefix.is_empty() {
                    "top"
                } else {
                    top_prefix
                };
                vcd.by_name.get(&format!("{prefix}.{sym}"))
            } else {
                None
            }
        })
        .or_else(|| vcd.by_name.get(&format!("informal.{leaf}")))
}

fn btor_paths_from_trace(
    workdir: &std::path::Path,
    trace_path: &str,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let tp = std::path::Path::new(trace_path);
    let mut trace_btor = tp.with_extension("trace.btor2");
    let mut plain_btor = tp.with_extension("btor2");
    if !trace_btor.is_file() && !plain_btor.is_file() {
        if let Some(tb_name) = trace_btor.file_name() {
            let alt = workdir.join(tb_name);
            if alt.is_file() {
                trace_btor = alt;
            }
        }
        if let Some(pb_name) = plain_btor.file_name() {
            let alt = workdir.join(pb_name);
            if alt.is_file() {
                plain_btor = alt;
            }
        }
    }
    (trace_btor, plain_btor)
}

pub(super) type ResolvedTarget = (
    String,
    Status,
    String,
    std::path::PathBuf,
    std::path::PathBuf,
);

pub(super) fn resolve_sec_target(s: &Session, key: &str) -> Option<Result<ResolvedTarget, String>> {
    let sec_chk = s
        .sec
        .checks
        .iter()
        .find(|c| c.name == key || c.imp_sig == key)?;
    let Some(tp) = &sec_chk.trace else {
        return Some(Err(format!(
            "why_cex: SEC check '{}' has no counterexample trace (status is {})",
            sec_chk.name,
            sec_chk.status.word()
        )));
    };
    let st = match sec_chk.status {
        crate::sec::SecStatus::Cex { depth } => Status::Cex {
            engine: sec_chk.engine.clone().unwrap_or_default(),
            depth,
            ms: sec_chk.ms,
        },
        _ => Status::Undetermined {
            reason: sec_chk.status.word().to_string(),
        },
    };
    let (tb, pb) = btor_paths_from_trace(&s.workdir, tp);
    let (trace_btor, plain_btor) = if tb.is_file() || pb.is_file() {
        (tb, pb)
    } else {
        (
            s.workdir.join(format!("{}.trace.btor2", sec_chk.name)),
            s.workdir.join(format!("{}.btor2", sec_chk.name)),
        )
    };
    Some(Ok((
        sec_chk.name.clone(),
        st,
        tp.clone(),
        trace_btor,
        plain_btor,
    )))
}

pub(super) fn resolve_xprop_target(
    s: &Session,
    key: &str,
) -> Option<Result<ResolvedTarget, String>> {
    let top = s.design.top.as_deref();
    let it = s.xprop.items.iter().find(|it| {
        it.name == key
            || top.is_some_and(|t| it.name == format!("{t}.{key}"))
            || format!("xprop_{}", it.name) == key
    })?;
    let (crate::xprop::XpropStatus::Cex { depth }, Some(tp)) = (it.status, it.trace.as_ref())
    else {
        return Some(Err(format!(
            "why_cex: X-prop item '{}' has no counterexample trace (status is {})",
            it.name,
            it.status.word()
        )));
    };
    let st = Status::Cex {
        engine: it.engine.clone().unwrap_or_default(),
        depth,
        ms: it.ms,
    };
    let (trace_btor, plain_btor) = btor_paths_from_trace(&s.workdir, tp);
    Some(Ok((
        it.name.clone(),
        st,
        tp.clone(),
        trace_btor,
        plain_btor,
    )))
}

pub(super) fn resolve_spv_target(s: &Session, key: &str) -> Option<Result<ResolvedTarget, String>> {
    let r = s
        .spv
        .iter()
        .find(|r| r.name == key || format!("spv_{}", r.name) == key)?;
    let (crate::spv::SpvStatus::Cex { depth }, Some(tp)) = (&r.status, &r.trace) else {
        return Some(Err(format!(
            "why_cex: SPV rule '{}' has no counterexample trace (status is {})",
            r.name,
            r.status.word()
        )));
    };
    let st = Status::Cex {
        engine: r.engine.clone().unwrap_or_default(),
        depth: *depth,
        ms: r.ms,
    };
    let (trace_btor, plain_btor) = btor_paths_from_trace(&s.workdir, tp);
    Some(Ok((r.name.clone(), st, tp.clone(), trace_btor, plain_btor)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::why_cex::slice::analyze_model_and_vcd;

    #[test]
    fn parse_vcd_bits_preserves_xz_as_none_and_sorts_unsorted_frames() {
        let vcd = "\
$comment informal trace of p_xz: 4 cycles $end
$scope module top $end
$var wire 1 ! clk $end
$var reg 1 \" flag $end
$var reg 4 # bus [3:0] $end
$upscope $end
$enddefinitions $end
#30
1\"
b1010 #
#10
Z\"
bz1 #
#0
x\"
bx #
#20
0\"
b1x0z #
";
        let parsed = parse_vcd_bits(vcd).expect("parse vcd");
        assert_eq!(parsed.frames, 4);
        assert!(parsed.clocks.contains("top.clk"));

        let flag = parsed.by_name.get("top.flag").expect("top.flag");
        assert_eq!(
            flag,
            &vec![
                vec![None],        // frame 0: x
                vec![None],        // frame 1: Z
                vec![Some(false)], // frame 2: 0
                vec![Some(true)],  // frame 3: 1
            ]
        );

        // LSB-first bit vectors with IEEE 1364 left-extension for x/z.
        let bus = parsed.by_name.get("top.bus").expect("top.bus");
        assert_eq!(
            bus,
            &vec![
                vec![None, None, None, None],                           // frame 0: xxxx
                vec![Some(true), None, None, None],                     // frame 1: zzz1
                vec![None, Some(false), None, Some(true)],              // frame 2: 1x0z
                vec![Some(false), Some(true), Some(false), Some(true)], // frame 3: 1010
            ]
        );
    }

    #[test]
    fn slice_preserves_unknown_mux_select_and_handles_unsorted_vcd() {
        // Ite mux: `sel ? arm_t : arm_f`, combined with `redor(data_x)` into `bad`.
        // When `sel` is `x` (None), it must NOT be treated as `false` (which would prune `arm_t`),
        // and multi-bit `data_x` (`1x0z`) must format with `x` bits preserved.
        let btor = "\
1 sort bitvec 1
2 sort bitvec 4
3 input 1 clk
4 input 1 sel
5 input 1 arm_t
6 input 1 arm_f
7 input 2 data_x
8 ite 1 4 5 6
9 redor 1 7
10 and 1 8 9
11 bad 10 p_mux
";
        let vcd_unsorted = "\
$comment informal trace of p_mux: 2 cycles $end
$scope module top $end
$var wire 1 ! clk $end
$var wire 1 \" sel $end
$var wire 1 # arm_t $end
$var wire 1 $ arm_f $end
$var wire 4 % data_x [3:0] $end
$upscope $end
$enddefinitions $end
#10
1!
x\"
1#
1$
b1x0z %
#0
1!
0\"
0#
0$
b0000 %
";
        let parsed = parse_vcd_bits(vcd_unsorted).expect("parse unsorted vcd");
        let model = informal_ir::parse(btor).expect("parse btor");
        let status = Status::Cex {
            engine: "bmc".into(),
            depth: Some(1),
            ms: 1,
        };
        let rep = analyze_model_and_vcd(
            "p_mux",
            &status,
            &model,
            &parsed,
            &HashMap::new(),
            "top",
            64,
        )
        .expect("analyze model");

        // Because frame 1 has sel=x, arm_t=1, arm_f=1 and data_x=1x0z (redor=1),
        // 4-state evaluation triggers `bad` at frame 1 (not frame 0, even though #10 appeared first).
        assert_eq!(rep.failure_frame, 1);
        // Both arms must stay in the active slice when `sel` is unknown (`x`),
        // proving `x` was not silently coerced to `false`.
        assert!(rep.active_signals.contains(&"sel".to_string()));
        assert!(rep.active_signals.contains(&"arm_t".to_string()));
        assert!(rep.active_signals.contains(&"arm_f".to_string()));
        assert!(rep.active_signals.contains(&"data_x".to_string()));
        let sel_ev = rep
            .events
            .iter()
            .find(|e| e.signal == "sel" && e.frame == 1)
            .expect("sel event at failure frame");
        assert_eq!(sel_ev.value, "1'bx");
        let data_ev = rep
            .events
            .iter()
            .find(|e| e.signal == "data_x" && e.frame == 1)
            .expect("data_x event at failure frame");
        assert_eq!(data_ev.value, "4'b1x0x");
    }

    #[test]
    fn slice_prunes_inactive_mux_arm_when_select_is_known_false() {
        let btor = "\
1 sort bitvec 1
2 input 1 clk
3 input 1 sel
4 input 1 arm_t
5 input 1 arm_f
6 ite 1 3 4 5
7 bad 6 p_mux_known
";
        let vcd = "\
$comment informal trace of p_mux_known: 1 cycles $end
$scope module top $end
$var wire 1 ! clk $end
$var wire 1 \" sel $end
$var wire 1 # arm_t $end
$var wire 1 $ arm_f $end
$upscope $end
$enddefinitions $end
#0
1!
0\"
1#
1$
";
        let parsed = parse_vcd_bits(vcd).expect("parse vcd");
        let model = informal_ir::parse(btor).expect("parse btor");
        let status = Status::Cex {
            engine: "bmc".into(),
            depth: Some(0),
            ms: 1,
        };
        let rep = analyze_model_and_vcd(
            "p_mux_known",
            &status,
            &model,
            &parsed,
            &HashMap::new(),
            "top",
            64,
        )
        .expect("analyze model");

        assert_eq!(rep.failure_frame, 0);
        assert!(rep.active_signals.contains(&"sel".to_string()));
        assert!(rep.active_signals.contains(&"arm_f".to_string()));
        assert!(!rep.active_signals.contains(&"arm_t".to_string()));
    }
}
