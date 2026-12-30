//! Value-change (VC) block and multi-block window decoding for FST streams.

use super::header::{read_sleb128, read_uleb128};
use super::MAX_FST_ALLOC;
use crate::lz4;
use anyhow::{bail, Result};
use std::collections::HashSet;

pub(super) fn decode_vc_block_window(
    body: &[u8],
    widths: &[usize],
    want_handles: &HashSet<usize>,
    block_start_frame: usize,
    first_frame: usize,
    last_frame: usize,
    handle_runs: &mut [(usize, Vec<(usize, String)>)],
) -> Result<()> {
    if body.len() < 24 + 24 + 8 {
        bail!("truncated FST VC block");
    }

    // 1. Parse trailer: time table sits at the tail of the block.
    let tail = body.len();
    let time_uncomp = u64::from_be_bytes(body[tail - 24..tail - 16].try_into().unwrap());
    let time_comp = u64::from_be_bytes(body[tail - 16..tail - 8].try_into().unwrap());
    let time_count = u64::from_be_bytes(body[tail - 8..tail].try_into().unwrap());
    let Some(time_comp_sz) = usize::try_from(time_comp).ok() else {
        bail!("corrupt FST time table length");
    };
    if time_comp_sz.checked_add(32).is_none_or(|n| n > tail) {
        bail!("corrupt FST time table length");
    }
    let time_start = tail - 24 - time_comp_sz;
    if time_comp != time_uncomp {
        bail!("zlib-compressed FST time table is not supported");
    }
    if time_count > time_comp {
        bail!("corrupt FST time table count");
    }
    let time_count = time_count as usize;
    let mut times = Vec::with_capacity(time_count);
    {
        let mut toff = 0usize;
        let tslice = &body[time_start..time_start + time_comp_sz];
        let mut acc = 0u64;
        for _ in 0..time_count {
            acc = acc
                .checked_add(read_uleb128(tslice, &mut toff)?)
                .ok_or_else(|| anyhow::anyhow!("FST timestamp overflow"))?;
            times.push(acc);
        }
    }

    // 2. Parse position table immediately preceding the time table.
    let pos_len_u64 = u64::from_be_bytes(body[time_start - 8..time_start].try_into().unwrap());
    let Some(pos_len) = usize::try_from(pos_len_u64).ok() else {
        bail!("corrupt FST position table length");
    };
    if pos_len.checked_add(8).is_none_or(|n| n > time_start) {
        bail!("corrupt FST position table length");
    }
    let pos_start = time_start - 8 - pos_len;
    let pos_slice = &body[pos_start..time_start - 8];

    // 3. Parse frame initial bits at head of block (after 24-byte header).
    let mut off = 24usize;
    let bits_uncomp = read_uleb128(body, &mut off)?;
    let bits_comp = read_uleb128(body, &mut off)?;
    let _bits_count = read_uleb128(body, &mut off)?;
    let Some(bits_comp_sz) = usize::try_from(bits_comp).ok() else {
        bail!("truncated FST frame bits");
    };
    if off.checked_add(bits_comp_sz).is_none_or(|n| n > pos_start) {
        bail!("truncated FST frame bits");
    }
    if bits_comp != bits_uncomp {
        bail!("compressed FST frame bits not supported");
    }
    let frame_bits = &body[off..off + bits_comp_sz];
    off += bits_comp_sz;

    // Precompute byte offsets of each handle's initial bits in `frame_bits`.
    let mut bit_offsets = Vec::with_capacity(widths.len());
    let mut boff = 0usize;
    for &w in widths {
        bit_offsets.push(boff);
        boff = boff
            .checked_add(w)
            .ok_or_else(|| anyhow::anyhow!("FST bit offset overflow"))?;
    }

    // 4. Parse wave section header.
    let waves_count_raw = read_uleb128(body, &mut off)?;
    let waves_count = usize::try_from(waves_count_raw)
        .ok()
        .filter(|&n| n <= widths.len())
        .ok_or_else(|| anyhow::anyhow!("FST wave count {waves_count_raw} > {}", widths.len()))?;
    if off >= pos_start {
        bail!("truncated FST wave header");
    }
    let pack_type = body[off];
    off += 1;
    let wave_base = off;
    let wave_blob = &body[wave_base..pos_start];

    // 5. Decode DYN_ALIAS2 position table -> (handle -> Option<byte_offset_0based>).
    let mut offsets: Vec<Option<usize>> = Vec::with_capacity(waves_count);
    let mut poff = 0usize;
    let mut prev_pos: i64 = 0;
    while poff < pos_slice.len() && offsets.len() < waves_count {
        let v = read_sleb128(pos_slice, &mut poff)?;
        if v == 0 {
            offsets.push(None);
        } else if (v & 1) == 1 {
            prev_pos = prev_pos
                .checked_add(v >> 1)
                .ok_or_else(|| anyhow::anyhow!("FST wave offset overflow"))?;
            if prev_pos <= 0 {
                bail!("invalid FST wave offset {prev_pos}");
            }
            let pos_u = usize::try_from(prev_pos - 1)
                .ok()
                .filter(|&p| p <= wave_blob.len())
                .ok_or_else(|| anyhow::anyhow!("FST wave offset {prev_pos} out of bounds"))?;
            offsets.push(Some(pos_u));
        } else if v > 0 {
            let zeros = ((v as u64) >> 1).min((waves_count - offsets.len()) as u64) as usize;
            offsets.resize(offsets.len() + zeros, None);
        } else {
            let alias_idx = (v.unsigned_abs() >> 1) as usize;
            let aliased = alias_idx
                .checked_sub(1)
                .and_then(|i| offsets.get(i).copied().flatten());
            offsets.push(aliased);
        }
    }
    // Map each distinct starting byte offset to its ending byte offset in `wave_blob`.
    let mut sorted_starts: Vec<usize> = offsets.iter().filter_map(|&o| o).collect();
    sorted_starts.sort_unstable();
    sorted_starts.dedup();

    let end_of = |start: usize| -> usize {
        match sorted_starts.binary_search(&start) {
            Ok(idx) => sorted_starts
                .get(idx + 1)
                .copied()
                .unwrap_or(wave_blob.len()),
            Err(_) => wave_blob.len(),
        }
    };

    let anchor_frame = block_start_frame.max(first_frame);
    let anchor_time = (anchor_frame as u64).saturating_mul(10);

    // 6. Decode ONLY requested handles!
    for (handle, runs) in handle_runs.iter_mut() {
        let h = *handle;
        if !want_handles.contains(&h) || h >= widths.len() {
            continue;
        }
        let w = widths[h];
        let mut cur_val = if bit_offsets[h] + w <= frame_bits.len() {
            String::from_utf8_lossy(&frame_bits[bit_offsets[h]..bit_offsets[h] + w]).into_owned()
        } else {
            "x".repeat(w)
        };

        // Track state carried up to `anchor_frame` and emit changes inside
        // `[anchor_frame..=last_frame]`, including transitions encoded only in
        // a subsequent block's `frame_bits`.
        let mut emitted_initial = false;
        let record_at = |runs: &mut Vec<(usize, String)>, f: usize, val: &str| match runs.last_mut()
        {
            Some((pf, pv)) if *pf == f => {
                pv.replace_range(.., val);
                if runs.len() >= 2 && runs[runs.len() - 2].1 == val {
                    runs.pop();
                }
            }
            Some((_, pv)) if pv == val => {}
            _ => runs.push((f, val.to_string())),
        };

        if let Some(Some(start)) = offsets.get(h) {
            let end = end_of(*start);
            let stream = &wave_blob[*start..end];
            if !stream.is_empty() {
                let mut soff = 0usize;
                let uncomp_u64 = read_uleb128(stream, &mut soff)?;
                let uncomp = usize::try_from(uncomp_u64)
                    .ok()
                    .filter(|&n| n <= MAX_FST_ALLOC)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "FST wave stream uncompressed length {uncomp_u64} exceeds limit ({MAX_FST_ALLOC} bytes)"
                        )
                    })?;
                let decoded_owned;
                let raw: &[u8] = if uncomp == 0 {
                    &stream[soff..]
                } else if pack_type == b'4' {
                    decoded_owned = lz4::decompress(&stream[soff..], uncomp)?;
                    &decoded_owned
                } else {
                    bail!("unsupported FST VC pack type '{}'", pack_type as char);
                };

                let mut roff = 0usize;
                let mut tidx = 0usize;
                while roff < raw.len() {
                    let (delta, next_val) = if w == 1 {
                        decode_1bit_change(raw, &mut roff)?
                    } else {
                        decode_vec_change(raw, &mut roff, w)?
                    };
                    tidx += delta as usize;
                    let Some(&t) = times.get(tidx) else {
                        break;
                    };
                    // Non-frame-aligned timestamps (e.g. half-cycle edges at 10*f + 5)
                    // take effect at the next frame boundary unless superseded at `next_f * 10`.
                    if t % 10 != 0 {
                        if t > anchor_time {
                            if !emitted_initial && anchor_frame <= last_frame {
                                record_at(runs, anchor_frame, &cur_val);
                                emitted_initial = true;
                            }
                            cur_val = next_val;
                            let next_f = t.div_ceil(10) as usize;
                            if next_f <= last_frame {
                                record_at(runs, next_f, &cur_val);
                            } else {
                                break;
                            }
                        } else {
                            cur_val = next_val;
                        }
                        continue;
                    }
                    let f = (t / 10) as usize;
                    if f < anchor_frame {
                        cur_val = next_val;
                    } else if f <= last_frame {
                        if !emitted_initial && f > anchor_frame {
                            record_at(runs, anchor_frame, &cur_val);
                        }
                        emitted_initial = true;
                        cur_val = next_val;
                        record_at(runs, f, &cur_val);
                    } else {
                        break;
                    }
                }
            }
        }
        if !emitted_initial && anchor_frame <= last_frame {
            record_at(runs, anchor_frame, &cur_val);
        }
    }
    Ok(())
}

fn decode_1bit_change(raw: &[u8], off: &mut usize) -> Result<(u64, String)> {
    let v = read_uleb128(raw, off)?;
    if (v & 1) == 0 {
        let bit = if ((v >> 1) & 1) == 1 { "1" } else { "0" };
        Ok((v >> 2, bit.to_string()))
    } else {
        let code = (v >> 1) & 0x7;
        let ch = match code {
            0 => "x",
            1 => "z",
            2 => "h",
            3 => "u",
            4 => "w",
            5 => "l",
            6 => "-",
            _ => "x",
        };
        Ok((v >> 4, ch.to_string()))
    }
}

fn decode_vec_change(raw: &[u8], off: &mut usize, width: usize) -> Result<(u64, String)> {
    let v = read_uleb128(raw, off)?;
    let delta = v >> 1;
    if (v & 1) == 0 {
        // 2-state MSB-first packed bytes
        let nbytes = width.div_ceil(8);
        if *off + nbytes > raw.len() {
            bail!("truncated FST 2-state vector value");
        }
        let bytes = &raw[*off..*off + nbytes];
        *off += nbytes;
        let mut s = String::with_capacity(width);
        for i in 0..width {
            let b = (bytes[i / 8] >> (7 - (i % 8))) & 1;
            s.push(if b == 1 { '1' } else { '0' });
        }
        Ok((delta, s))
    } else {
        // Raw ASCII bits
        if *off + width > raw.len() {
            bail!("truncated FST 4-state vector value");
        }
        let s = String::from_utf8_lossy(&raw[*off..*off + width]).into_owned();
        *off += width;
        Ok((delta, s))
    }
}
