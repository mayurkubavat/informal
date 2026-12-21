//! Shared IEEE 1364 Value Change Dump (VCD) parser for InFormal traces.
//!
//! Parses VCD headers (`$comment`, `$scope`, `$upscope`, `$var`,
//! `$enddefinitions`) and frame-aligned value-change dumps (`#<10*f>`) into
//! compact run-length encoded per-signal waveforms ([`ParsedVcd`]). Handles
//! IEEE 1364 four-state left-extension (`x`/`z`/`0`), unsorted or repeated
//! timestamps, and O(runs) window slicing without expanding every frame.

use std::collections::HashMap;

/// Run-length encoded waveform for one VCD signal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VcdSignalRuns {
    /// Full hierarchical signal path with scopes joined by `.` (e.g. `top.u_sub.q`).
    pub name: String,
    /// Declared bit width of the signal.
    pub width: usize,
    /// True for the trace's first declared variable (the clock lane).
    pub clock: bool,
    /// Minimal run-length `(frame, msb_first_bits)` transitions sorted by frame.
    pub runs: Vec<(usize, String)>,
}

/// Complete parsed VCD trace in compact run-length form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedVcd {
    /// Total number of cycles (or model steps when `steps` is true).
    pub frames: usize,
    /// True when each frame represents a half-cycle model step.
    pub steps: bool,
    /// All declared signals in VCD declaration order.
    pub signals: Vec<VcdSignalRuns>,
    /// Auxiliary `$comment` notes (excluding the `informal trace of ...` header).
    pub notes: Vec<String>,
}

/// IEEE 1364 left-extension for VCD bit strings.
///
/// Normalizes bit characters to lowercase, extends on the left with `'x'` when
/// the MSB is `'x'`, `'z'` when the MSB is `'z'`, or `'0'` otherwise, and
/// truncates to the rightmost `width` bits if `bits` is wider than `width`.
/// Returns an empty string when `width == 0`.
pub fn extend_bits(bits: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let norm = bits.to_ascii_lowercase();
    let len = norm.chars().count();
    if len >= width {
        return norm.chars().skip(len - width).collect();
    }
    let fill = match norm.chars().next() {
        Some('x') => 'x',
        Some('z') => 'z',
        _ => '0',
    };
    let mut out = String::with_capacity(width);
    for _ in 0..(width - len) {
        out.push(fill);
    }
    out.push_str(&norm);
    out
}

/// Parse an InFormal (or standard IEEE 1364) VCD trace into run-length encoded
/// per-signal waveforms.
///
/// Timestamps that are multiples of `10` map to frame `t / 10`; half-cycle
/// falling-edge timestamps (`10 * f + 5`) are skipped. Out-of-order or repeated
/// timestamps for a signal are stably sorted by frame (last change at the same
/// frame wins) and collapsed into minimal run-length transitions.
pub fn parse_vcd(text: &str) -> Result<ParsedVcd, String> {
    let mut scope: Vec<&str> = Vec::new();
    let mut signals: Vec<VcdSignalRuns> = Vec::new();
    let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut notes: Vec<String> = Vec::new();
    let mut declared_frames: Option<usize> = None;
    let mut steps = false;

    let mut lines = text.lines();
    for line in lines.by_ref() {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.first().copied() {
            Some("$comment") => {
                let end = if w.last() == Some(&"$end") {
                    w.len().saturating_sub(1)
                } else {
                    w.len()
                };
                let body = if end > 1 {
                    w[1..end].join(" ")
                } else {
                    String::new()
                };
                match body.strip_prefix("informal trace of ") {
                    Some(rest) => {
                        let count = rest.rsplit(": ").next().unwrap_or("");
                        declared_frames = count.split(' ').next().and_then(|n| n.parse().ok());
                        steps = count.ends_with("model steps");
                    }
                    None if !body.is_empty() => notes.push(body),
                    None => {}
                }
            }
            Some("$scope") => scope.push(w.get(2).copied().unwrap_or("")),
            Some("$upscope") => {
                scope.pop();
            }
            Some("$var") if w.len() >= 6 => {
                let width: usize = w[2].parse().map_err(|_| format!("bad $var: {line}"))?;
                let idx = signals.len();
                by_id.entry(w[3]).or_default().push(idx);
                let name = scope
                    .iter()
                    .chain([&w[4]])
                    .copied()
                    .collect::<Vec<_>>()
                    .join(".");
                signals.push(VcdSignalRuns {
                    name,
                    width,
                    clock: idx == 0,
                    runs: Vec::new(),
                });
            }
            Some("$enddefinitions") => break,
            _ => {}
        }
    }

    if signals.is_empty() {
        return Err("no signals in the trace".into());
    }

    let mut raw_changes: Vec<Vec<(usize, String)>> = vec![Vec::new(); signals.len()];
    let mut last_seen_frame: Vec<Option<usize>> = vec![None; signals.len()];
    let mut unsorted: Vec<bool> = vec![false; signals.len()];

    let mut cur_frame: Option<usize> = None;
    let mut saw_change = false;
    let mut max_frame = 0usize;

    for raw_line in lines {
        let l = raw_line.trim();
        if l.is_empty() || l.starts_with('$') {
            continue;
        }
        if let Some(t_str) = l.strip_prefix('#') {
            let t: usize = t_str
                .trim()
                .parse()
                .map_err(|_| format!("bad time: {raw_line}"))?;
            cur_frame = t.is_multiple_of(10).then_some(t / 10);
            continue;
        }
        let Some(f) = cur_frame else { continue };
        let (bits, id) = if let Some(rest) = l.strip_prefix(['b', 'B']) {
            let mut parts = rest.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some(bits), Some(id)) => (bits, id.trim()),
                _ => continue,
            }
        } else if l.starts_with(['0', '1', 'x', 'X', 'z', 'Z']) {
            let (bits, id) = l.split_at(1);
            (bits, id.trim())
        } else {
            continue;
        };

        if let Some(indices) = by_id.get(id) {
            for &i in indices {
                let val = extend_bits(bits, signals[i].width);
                if let Some(prev_f) = last_seen_frame[i] {
                    if f < prev_f {
                        unsorted[i] = true;
                    }
                }
                last_seen_frame[i] = Some(f);
                raw_changes[i].push((f, val));
            }
            saw_change = true;
            max_frame = max_frame.max(f);
        }
    }

    for (i, mut changes) in raw_changes.into_iter().enumerate() {
        if unsorted[i] {
            // Stable sort preserves file order for duplicate timestamps so the
            // last assignment at the same frame wins.
            changes.sort_by_key(|(f, _)| *f);
        }
        let mut runs: Vec<(usize, String)> = Vec::new();
        for (f, val) in changes {
            if let Some((pf, pv)) = runs.last_mut() {
                if *pf == f {
                    *pv = val;
                    if runs.len() >= 2 && runs[runs.len() - 2].1 == runs[runs.len() - 1].1 {
                        runs.pop();
                    }
                    continue;
                }
                if *pv == val {
                    continue;
                }
            }
            runs.push((f, val));
        }
        signals[i].runs = runs;
    }

    let frames = if saw_change {
        declared_frames.map_or(max_frame + 1, |d| d.max(max_frame + 1))
    } else {
        declared_frames.unwrap_or(1)
    };

    Ok(ParsedVcd {
        frames,
        steps,
        signals,
        notes,
    })
}

impl VcdSignalRuns {
    /// Expand run-length transitions into one MSB-first bit string per frame in
    /// `O(total_frames)` time. Frames before the first recorded transition are
    /// filled with `"x".repeat(self.width)`.
    pub fn expand_frames(&self, total_frames: usize) -> Vec<String> {
        let mut out = Vec::with_capacity(total_frames);
        let default_x = "x".repeat(self.width);
        let mut cur: &str = &default_x;
        let mut ri = 0usize;
        for f in 0..total_frames {
            while ri < self.runs.len() && self.runs[ri].0 <= f {
                cur = &self.runs[ri].1;
                ri += 1;
            }
            out.push(cur.to_string());
        }
        out
    }

    /// Slice transitions covering `[first_frame..=last_frame]` directly from
    /// `self.runs` in `O(log(runs) + window_runs)` without expanding all frames.
    ///
    /// Returns an empty vector if `first_frame > last_frame`. Otherwise emits
    /// `(first_frame, active_val)` followed by every subsequent transition in
    /// `(first_frame, last_frame]` where the value changes.
    pub fn slice_runs(&self, first_frame: usize, last_frame: usize) -> Vec<(usize, String)> {
        if first_frame > last_frame {
            return Vec::new();
        }
        let idx = self.runs.partition_point(|(f, _)| *f <= first_frame);
        let init_val = if idx > 0 {
            self.runs[idx - 1].1.clone()
        } else {
            "x".repeat(self.width)
        };
        let mut out = vec![(first_frame, init_val)];
        for (f, val) in &self.runs[idx..] {
            if *f > last_frame {
                break;
            }
            if out.last().map(|(_, pv)| pv.as_str()) != Some(val.as_str()) {
                out.push((*f, val.clone()));
            }
        }
        out
    }

    /// Expand run-length transitions into per-frame LSB-first 4-state bit
    /// vectors (`'1' => Some(true)`, `'0' => Some(false)`, `'x' | 'z' | _ => None`)
    /// with width `self.width.max(1)`.
    pub fn expand_bits_4state(&self, total_frames: usize) -> Vec<Vec<Option<bool>>> {
        let w = self.width.max(1);
        let mut out = Vec::with_capacity(total_frames);
        let mut cur = vec![None; w];
        let mut ri = 0usize;
        for f in 0..total_frames {
            let mut updated = false;
            while ri < self.runs.len() && self.runs[ri].0 <= f {
                ri += 1;
                updated = true;
            }
            if updated {
                cur = msb_to_lsb_4state(&self.runs[ri - 1].1, w);
            }
            out.push(cur.clone());
        }
        out
    }
}

fn msb_to_lsb_4state(bits: &str, width: usize) -> Vec<Option<bool>> {
    let mut out = vec![None; width];
    let bytes = bits.as_bytes();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extend_bits_follows_ieee_1364() {
        assert_eq!(extend_bits("10", 4), "0010");
        assert_eq!(extend_bits("0", 4), "0000");
        assert_eq!(extend_bits("x", 4), "xxxx");
        assert_eq!(extend_bits("X1", 4), "xxx1");
        assert_eq!(extend_bits("z", 4), "zzzz");
        assert_eq!(extend_bits("Z0", 4), "zzz0");
        assert_eq!(extend_bits("10110", 3), "110");
        assert_eq!(extend_bits("B1", 0), "");
    }

    #[test]
    fn parses_ieee_vectors_uppercase_and_trailing_whitespace() {
        let vcd = "\
$comment informal trace of p_demo: 3 cycles $end
$comment liveness: loop at 1 $end
$scope module top $end
$var wire 1 ! clk $end
$var reg 4 \" bus [3:0] $end
$var reg 1 # flag $end
$upscope $end
$enddefinitions $end
#0
$dumpvars
1!   
bx \"  
X#  
$end
#5
0!
#10
1!
B10 \"
Z#  
#20
1!
bz1 \"
1#   
#30
";
        let parsed = parse_vcd(vcd).expect("parse vcd");
        assert_eq!(parsed.frames, 3);
        assert!(!parsed.steps);
        assert_eq!(parsed.notes, vec!["liveness: loop at 1"]);
        assert_eq!(parsed.signals.len(), 3);
        assert!(parsed.signals[0].clock);
        assert!(!parsed.signals[1].clock);

        let bus = &parsed.signals[1];
        assert_eq!(bus.name, "top.bus");
        assert_eq!(bus.width, 4);
        assert_eq!(
            bus.runs,
            vec![
                (0, "xxxx".to_string()),
                (1, "0010".to_string()),
                (2, "zzz1".to_string()),
            ]
        );
        assert_eq!(bus.expand_frames(3), vec!["xxxx", "0010", "zzz1"]);

        let flag = &parsed.signals[2];
        assert_eq!(flag.name, "top.flag");
        assert_eq!(
            flag.runs,
            vec![
                (0, "x".to_string()),
                (1, "z".to_string()),
                (2, "1".to_string()),
            ]
        );
        assert_eq!(
            bus.expand_bits_4state(3),
            vec![
                vec![None, None, None, None],
                vec![Some(false), Some(true), Some(false), Some(false)],
                vec![Some(true), None, None, None],
            ]
        );
    }

    #[test]
    fn handles_unsorted_and_repeated_timestamps_with_rle_collapse() {
        let vcd = "\
$comment informal trace of p_order: 6 model steps $end
$scope module top $end
$var wire 1 ! clk $end
$var reg 2 \" q [1:0] $end
$upscope $end
$enddefinitions $end
#30
b11 \"
#10
b01 \"
b10 \"
#20
b10 \"
#0
b00 \"
#40
b01 \"
b11 \"
#50
b11 \"
";
        let parsed = parse_vcd(vcd).expect("parse unsorted vcd");
        assert_eq!(parsed.frames, 6);
        assert!(parsed.steps);
        let q = &parsed.signals[1];
        // Frame 0: 00
        // Frame 1: 01 overwritten by 10 -> 10
        // Frame 2: 10 (collapsed)
        // Frame 3: 11
        // Frame 4: 01 overwritten by 11 -> matches frame 3 (collapsed!)
        // Frame 5: 11 (collapsed)
        assert_eq!(
            q.runs,
            vec![
                (0, "00".to_string()),
                (1, "10".to_string()),
                (3, "11".to_string()),
            ]
        );
        assert_eq!(q.expand_frames(6), vec!["00", "10", "10", "11", "11", "11"]);
        assert_eq!(
            q.slice_runs(2, 5),
            vec![(2, "10".to_string()), (3, "11".to_string())]
        );
        assert_eq!(q.slice_runs(4, 5), vec![(4, "11".to_string())]);
        assert!(q.slice_runs(5, 2).is_empty());
    }

    #[test]
    fn empty_changes_respect_declared_frames_and_errors_on_bad_input() {
        let vcd_zero = "\
$comment informal trace of p_empty: 5 cycles $end
$var wire 1 ! clk $end
$enddefinitions $end
";
        let parsed = parse_vcd(vcd_zero).expect("parse empty changes");
        assert_eq!(parsed.frames, 5);
        assert_eq!(parsed.signals[0].expand_frames(3), vec!["x", "x", "x"]);
        assert_eq!(
            parsed.signals[0].slice_runs(1, 3),
            vec![(1, "x".to_string())]
        );

        let no_sigs = "$enddefinitions $end\n#0\n";
        assert_eq!(parse_vcd(no_sigs).unwrap_err(), "no signals in the trace");

        let bad_time = "$var wire 1 ! clk $end\n$enddefinitions $end\n#notanumber\n";
        assert!(parse_vcd(bad_time).unwrap_err().contains("bad time"));
    }
}
