use super::*;
use crate::fst_write::{
    write_sleb128, write_uleb128, FST_AT_MISC, FST_BL_GEOM, FST_BL_HDR, FST_BL_HIER_LZ4,
    FST_BL_VCDATA_DYN_ALIAS2, FST_HT_ATTRBEGIN, FST_MT_COMMENT, FST_ST_VCD_MODULE,
    FST_ST_VCD_SCOPE, FST_ST_VCD_UPSCOPE, FST_VD_IMPLICIT, FST_VT_VCD_REG, FST_VT_VCD_WIRE,
};
use crate::lz4;

fn push_block(out: &mut Vec<u8>, btype: u8, body: &[u8]) {
    out.push(btype);
    out.extend_from_slice(&((body.len() as u64) + 8).to_be_bytes());
    out.extend_from_slice(body);
}

fn encode_1bit(out: &mut Vec<u8>, delta: u64, bit: u8) {
    match bit {
        b'0' => write_uleb128(out, delta << 2),
        b'1' => write_uleb128(out, (delta << 2) | 2),
        _ => write_uleb128(out, (delta << 4) | 1),
    }
}

fn encode_vec(out: &mut Vec<u8>, delta: u64, bits: &[u8]) {
    write_uleb128(out, (delta << 1) | 1);
    out.extend_from_slice(bits);
}

struct RawBlockSpec<'a> {
    start_time: u64,
    end_time: u64,
    times: &'a [u64],
    frame_bits: &'a [&'a str],
    /// Per-handle list of `(time_index, value_bits)` VC events in this block.
    events: &'a [&'a [(usize, &'a str)]],
}

fn build_raw_multiblock_fst(
    frames: usize,
    sigs: &[(&str, usize)],
    blocks: &[RawBlockSpec<'_>],
) -> Vec<u8> {
    let mut out = Vec::new();
    let widths: Vec<usize> = sigs.iter().map(|&(_, w)| w).collect();
    let num_vars = sigs.len() as u64;

    // 1. Header block
    let mut hdr = Vec::with_capacity(321);
    hdr.extend_from_slice(&0u64.to_be_bytes());
    hdr.extend_from_slice(&((frames as u64) * 10).to_be_bytes());
    hdr.extend_from_slice(&std::f64::consts::E.to_le_bytes());
    hdr.extend_from_slice(&(1024u64).to_be_bytes());
    hdr.extend_from_slice(&1u64.to_be_bytes());
    hdr.extend_from_slice(&num_vars.to_be_bytes());
    hdr.extend_from_slice(&num_vars.to_be_bytes());
    hdr.extend_from_slice(&(blocks.len() as u64).to_be_bytes());
    hdr.push((-9i8) as u8);
    hdr.extend_from_slice(&[0u8; 128 + 26 + 93]);
    hdr.push(0u8);
    hdr.extend_from_slice(&0i64.to_be_bytes());
    push_block(&mut out, FST_BL_HDR, &hdr);

    // 2. VC blocks
    for blk in blocks {
        let mut fbits = Vec::new();
        for &fb in blk.frame_bits {
            fbits.extend_from_slice(fb.as_bytes());
        }

        let mut wave_blob = Vec::new();
        let mut pos_table = Vec::new();
        let mut prev_pos: i64 = 0;
        let mut run_zeros: u64 = 0;
        let flush_zeros = |pt: &mut Vec<u8>, zeros: &mut u64| {
            if *zeros > 0 {
                write_sleb128(pt, (*zeros as i64) << 1);
                *zeros = 0;
            }
        };

        for (hi, &w) in widths.iter().enumerate() {
            let evs = blk.events[hi];
            if evs.is_empty() {
                run_zeros += 1;
                continue;
            }
            flush_zeros(&mut pos_table, &mut run_zeros);
            let mut raw = Vec::new();
            let mut prev_tidx = 0usize;
            for &(tidx, val) in evs {
                let delta = (tidx - prev_tidx) as u64;
                if w == 1 {
                    encode_1bit(&mut raw, delta, val.as_bytes()[0]);
                } else {
                    encode_vec(&mut raw, delta, val.as_bytes());
                }
                prev_tidx = tidx;
            }
            let cur_pos = (wave_blob.len() as i64) + 1;
            write_sleb128(&mut pos_table, ((cur_pos - prev_pos) << 1) | 1);
            prev_pos = cur_pos;
            wave_blob.push(0u8); // uncompressed
            wave_blob.extend_from_slice(&raw);
        }
        flush_zeros(&mut pos_table, &mut run_zeros);

        let mut time_raw = Vec::new();
        let mut prev_t = 0u64;
        for &t in blk.times {
            write_uleb128(&mut time_raw, t - prev_t);
            prev_t = t;
        }

        let mut body = Vec::new();
        body.extend_from_slice(&blk.start_time.to_be_bytes());
        body.extend_from_slice(&blk.end_time.to_be_bytes());
        body.extend_from_slice(&64u64.to_be_bytes());
        write_uleb128(&mut body, fbits.len() as u64);
        write_uleb128(&mut body, fbits.len() as u64);
        write_uleb128(&mut body, num_vars);
        body.extend_from_slice(&fbits);
        write_uleb128(&mut body, num_vars);
        body.push(b'4');
        body.extend_from_slice(&wave_blob);
        body.extend_from_slice(&pos_table);
        body.extend_from_slice(&(pos_table.len() as u64).to_be_bytes());
        body.extend_from_slice(&time_raw);
        let tlen = time_raw.len() as u64;
        body.extend_from_slice(&tlen.to_be_bytes());
        body.extend_from_slice(&tlen.to_be_bytes());
        body.extend_from_slice(&(blk.times.len() as u64).to_be_bytes());
        push_block(&mut out, FST_BL_VCDATA_DYN_ALIAS2, &body);
    }

    // 3. Geometry block
    let mut geom_raw = Vec::new();
    for &w in &widths {
        write_uleb128(&mut geom_raw, w as u64);
    }
    let mut geom = Vec::new();
    geom.extend_from_slice(&(geom_raw.len() as u64).to_be_bytes());
    geom.extend_from_slice(&num_vars.to_be_bytes());
    geom.extend_from_slice(&geom_raw);
    push_block(&mut out, FST_BL_GEOM, &geom);

    // 4. Hierarchy block (LZ4)
    let mut hier = Vec::new();
    let comment = format!("informal trace of multiblock_parity: {frames} cycles");
    hier.push(FST_HT_ATTRBEGIN);
    hier.push(FST_AT_MISC);
    hier.push(FST_MT_COMMENT);
    hier.extend_from_slice(comment.as_bytes());
    hier.push(0);
    write_uleb128(&mut hier, 0);

    hier.push(FST_ST_VCD_SCOPE);
    hier.push(FST_ST_VCD_MODULE);
    hier.extend_from_slice(b"top\0\0");
    for (i, &(name, w)) in sigs.iter().enumerate() {
        hier.push(if i == 0 {
            FST_VT_VCD_WIRE
        } else {
            FST_VT_VCD_REG
        });
        hier.push(FST_VD_IMPLICIT);
        if w > 1 {
            hier.extend_from_slice(format!("{name} [{}:0]", w - 1).as_bytes());
        } else {
            hier.extend_from_slice(name.as_bytes());
        }
        hier.push(0);
        write_uleb128(&mut hier, w as u64);
        write_uleb128(&mut hier, 0);
    }
    hier.push(FST_ST_VCD_UPSCOPE);
    let hcomp = lz4::compress(&hier);
    let mut hbody = Vec::new();
    hbody.extend_from_slice(&(hier.len() as u64).to_be_bytes());
    hbody.extend_from_slice(&hcomp);
    push_block(&mut out, FST_BL_HIER_LZ4, &hbody);
    out
}

#[test]
fn read_window_emits_block_boundary_frame_bits_transitions_with_full_trace_parity() {
    let sigs = [
        ("clk", 1),
        ("hold", 1),
        ("change_then_vc", 4),
        ("dip_and_revert", 4),
        ("vc_at_start", 4),
        ("vc_after_window", 4),
        ("unchanged", 1),
    ];

    // 3 VC blocks of 4 frames each: [0..4), [4..8), [8..12)
    // Times include half-cycle edges (10*f + 5) for clk.
    let b0_times = [0u64, 5, 10, 15, 20, 25, 30, 35];
    let b1_times = [40u64, 45, 50, 55, 60, 65, 70, 75];
    let b2_times = [80u64, 85, 90, 95, 100, 105, 110, 115, 120];

    let clk_evs: &[(usize, &str)] = &[
        (0, "1"),
        (1, "0"),
        (2, "1"),
        (3, "0"),
        (4, "1"),
        (5, "0"),
        (6, "1"),
        (7, "0"),
    ];

    let blocks = [
        RawBlockSpec {
            start_time: 0,
            end_time: 40,
            times: &b0_times,
            frame_bits: &["0", "0", "0001", "1111", "0011", "0000", "1"],
            events: &[clk_evs, &[], &[], &[], &[], &[], &[]],
        },
        RawBlockSpec {
            start_time: 40,
            end_time: 80,
            times: &b1_times,
            // Block 1 changes `hold`, `change_then_vc`, `dip_and_revert`, and `vc_after_window`
            // purely via `frame_bits` (NO redundant VC delta at t=40!).
            // `vc_at_start` has a different `frame_bits` ("1100") AND a VC delta right at t=40 ("1001").
            frame_bits: &["0", "1", "0101", "0000", "1100", "1001", "1"],
            events: &[
                clk_evs,
                &[],
                &[(4, "1010")], // t=60 (frame 6)
                &[(4, "1111")], // t=60 (frame 6), reverts to Block 0's value!
                &[(0, "1001")], // t=40 (frame 4), overrides frame_bits without double-emitting
                &[(6, "0110")], // t=70 (frame 7), after window [2..=5]
                &[],
            ],
        },
        RawBlockSpec {
            start_time: 80,
            end_time: 120,
            times: &b2_times,
            frame_bits: &["0", "0", "1010", "1111", "1001", "0110", "1"],
            events: &[clk_evs, &[], &[], &[], &[(0, "0110")], &[], &[]],
        },
    ];

    let fst = build_raw_multiblock_fst(12, &sigs, &blocks);
    let mut reader = FstReader::from_bytes(fst).unwrap();
    assert_eq!(reader.meta().frames, 12);
    assert_eq!(reader.meta().block_count, 3);

    let full = reader.read_window(0, 11, None).unwrap();
    assert_eq!(full.blocks_read, 3);

    // Verify exact canonical runs across all 3 blocks.
    let run_map: std::collections::HashMap<&str, Vec<(usize, &str)>> = full
        .signals
        .iter()
        .map(|s| {
            (
                s.name.as_str(),
                s.runs.iter().map(|(f, v)| (*f, v.as_str())).collect(),
            )
        })
        .collect();
    assert_eq!(run_map["top.clk"], vec![(0, "1")]);
    assert_eq!(run_map["top.hold"], vec![(0, "0"), (4, "1"), (8, "0")]);
    assert_eq!(
        run_map["top.change_then_vc"],
        vec![(0, "0001"), (4, "0101"), (6, "1010")]
    );
    assert_eq!(
        run_map["top.dip_and_revert"],
        vec![(0, "1111"), (4, "0000"), (6, "1111")]
    );
    assert_eq!(
        run_map["top.vc_at_start"],
        vec![(0, "0011"), (4, "1001"), (8, "0110")]
    );
    assert_eq!(
        run_map["top.vc_after_window"],
        vec![(0, "0000"), (4, "1001"), (7, "0110")]
    );
    assert_eq!(run_map["top.unchanged"], vec![(0, "1")]);

    let val_at = |runs: &[(usize, String)], f: usize| -> String {
        let idx = runs.partition_point(|(rf, _)| *rf <= f).saturating_sub(1);
        runs[idx].1.clone()
    };

    // Parity check: every single-frame window and every boundary-straddling window
    // must match the full trace at every frame and emit strictly deduplicated runs.
    let mut windows: Vec<(usize, usize)> = (0..12).map(|f| (f, f)).collect();
    windows.extend_from_slice(&[
        (0, 4),
        (2, 4),
        (2, 5),
        (3, 6),
        (3, 9),
        (4, 7),
        (4, 8),
        (5, 10),
    ]);
    for (first, last) in windows {
        let win = reader.read_window(first, last, None).unwrap();
        assert_eq!(win.signals.len(), full.signals.len());
        for (ws, fs) in win.signals.iter().zip(&full.signals) {
            assert_eq!(ws.name, fs.name);
            // Runs must have strictly increasing frames and non-duplicate adjacent values.
            for pair in ws.runs.windows(2) {
                assert!(
                    pair[0].0 < pair[1].0,
                    "non-increasing run frames in {} for [{first}..={last}]: {:?}",
                    ws.name,
                    ws.runs
                );
                assert_ne!(
                    pair[0].1, pair[1].1,
                    "duplicate adjacent run values in {} for [{first}..={last}]: {:?}",
                    ws.name, ws.runs
                );
            }
            for f in first..=last {
                assert_eq!(
                    val_at(&ws.runs, f),
                    val_at(&fs.runs, f),
                    "mismatch for {} at frame {f} in window [{first}..={last}]",
                    ws.name
                );
            }
        }
    }
}

#[test]
fn non_frame_aligned_vc_persisting_across_next_frame_preserves_window_parity() {
    use crate::{fst_write, TraceData, TraceVar};

    let val_at = |runs: &[(usize, String)], f: usize| -> String {
        let idx = runs.partition_point(|(rf, _)| *rf <= f).saturating_sub(1);
        runs[idx].1.clone()
    };

    // 1. Gated clock via `write_fst` and `write_fst_chunked` (`half_cycle: false`):
    //    `t=0 -> 1`, `t=5 -> 0`, no VC at `t=10` (stays 0 at frame 1), `t=20 -> 1`.
    let gated = TraceData {
        prop: "gated_clk".into(),
        frames: 3,
        half_cycle: false,
        vars: vec![
            TraceVar {
                scope: vec!["top".into()],
                name: "clk".into(),
                bits: vec![vec![Some(true)], vec![Some(false)], vec![Some(true)]],
            },
            TraceVar {
                scope: vec!["top".into()],
                name: "sig".into(),
                bits: vec![vec![Some(false)], vec![Some(true)], vec![Some(true)]],
            },
        ],
        notes: Vec::new(),
    };
    let single_bytes = fst_write::write_fst(&gated);
    let expected_clk = ["1", "0", "1"];
    for bytes in [
        single_bytes,
        fst_write::write_fst_chunked(&gated, 1),
        fst_write::write_fst_chunked(&gated, 2),
    ] {
        let mut reader = FstReader::from_bytes(bytes).unwrap();
        let full = reader.read_window(0, 2, None).unwrap();
        let tail = reader.read_window(1, 2, None).unwrap();
        assert_eq!(
            full.signals[0].runs,
            vec![
                (0, "1".to_string()),
                (1, "0".to_string()),
                (2, "1".to_string())
            ]
        );
        assert_eq!(
            tail.signals[0].runs,
            vec![(1, "0".to_string()), (2, "1".to_string())]
        );
        assert_eq!(
            val_at(&full.signals[0].runs, 1),
            val_at(&tail.signals[0].runs, 1)
        );
        for (f, want) in expected_clk.iter().enumerate() {
            assert_eq!(val_at(&full.signals[0].runs, f), *want, "full clk@{f}");
            let single = reader.read_window(f, f, None).unwrap();
            assert_eq!(val_at(&single.signals[0].runs, f), *want, "single clk@{f}");
        }
    }

    // 2. Multi-block FST where a signal changes at `t=5` ("0" -> "1") with no VC at
    //    t=10..35, persisting across frames 1..=3 and into Block 1 [40..80] (`frame_bits="1"`).
    let sigs = [("clk", 1), ("half_persist", 1)];
    let b0_times = [0u64, 5, 10, 15, 20, 25, 30, 35];
    let b1_times = [40u64, 45, 50, 55, 60, 65, 70, 75, 80];
    let clk_evs: &[(usize, &str)] = &[
        (0, "1"),
        (1, "0"),
        (2, "1"),
        (3, "0"),
        (4, "1"),
        (5, "0"),
        (6, "1"),
        (7, "0"),
    ];
    let blocks = [
        RawBlockSpec {
            start_time: 0,
            end_time: 40,
            times: &b0_times,
            frame_bits: &["0", "0"],
            events: &[clk_evs, &[(1, "1")]], // t=5 -> "1", persists through frames 1..=3
        },
        RawBlockSpec {
            start_time: 40,
            end_time: 80,
            times: &b1_times,
            frame_bits: &["0", "1"],
            events: &[clk_evs, &[]],
        },
    ];
    let fst = build_raw_multiblock_fst(8, &sigs, &blocks);
    let mut reader = FstReader::from_bytes(fst).unwrap();
    let full = reader.read_window(0, 7, None).unwrap();
    assert_eq!(full.signals[0].runs, vec![(0, "1".to_string())]);
    assert_eq!(
        full.signals[1].runs,
        vec![(0, "0".to_string()), (1, "1".to_string())]
    );

    let mut windows: Vec<(usize, usize)> = (0..8).map(|f| (f, f)).collect();
    windows.extend_from_slice(&[(0, 1), (0, 3), (0, 4), (1, 3), (1, 7), (2, 5), (3, 6)]);
    for (first, last) in windows {
        let win = reader.read_window(first, last, None).unwrap();
        for (ws, fs) in win.signals.iter().zip(&full.signals) {
            for pair in ws.runs.windows(2) {
                assert!(pair[0].0 < pair[1].0);
                assert_ne!(pair[0].1, pair[1].1);
            }
            for f in first..=last {
                assert_eq!(
                    val_at(&ws.runs, f),
                    val_at(&fs.runs, f),
                    "mismatch for {} at frame {f} in [{first}..={last}]",
                    ws.name
                );
            }
        }
    }
}
