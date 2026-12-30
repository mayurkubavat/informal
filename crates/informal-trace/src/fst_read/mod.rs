//! Streamed, random-access GTKWave FST (`.fst`) waveform reader (decision D10).
//!
//! Opening an FST file reads ONLY the header, geometry, hierarchy, and block
//! offset directory — seeking past all value-change payloads in O(blocks).
//! Windowed queries (`read_window`, `encode_window_iftr`) read and decompress
//! ONLY the VC blocks overlapping `[first_frame..=last_frame]` and ONLY the
//! signal streams selected by the caller.

mod header;
mod hierarchy;
mod vc_decode;

#[cfg(test)]
mod tests;

use anyhow::{Context, Result};
use header::{scan_blocks, ScannedBlocks, VcBlockIndex};
use hierarchy::{parse_hierarchy, ParsedHierarchy};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use vc_decode::decode_vc_block_window;

/// Maximum single allocation permitted when decoding an FST block or
/// decompressed hierarchy/wave payload (256 MiB).
pub(super) const MAX_FST_ALLOC: usize = 256 * 1024 * 1024;

/// Signal metadata decoded from the FST hierarchy + geometry blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FstSignalMeta {
    /// Full hierarchical path (`top.u_sub.sig`).
    pub name: String,
    /// Bit width.
    pub width: usize,
    /// 0-based handle index into VC blocks.
    pub handle: usize,
    /// True for the trace's first variable (the clock lane).
    pub clock: bool,
}

/// Lightweight file metadata obtained without reading value-change payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FstMeta {
    /// Total number of frames (cycles or model steps) in the trace.
    pub frames: usize,
    /// True when each frame represents a half-cycle model step rather than a full cycle.
    pub steps: bool,
    /// FST timescale exponent (power of 10 seconds, e.g. `-9` for `1ns`).
    pub timescale: i8,
    /// First simulation timestamp recorded in the FST header.
    pub start_time: u64,
    /// Last simulation timestamp recorded in the FST header.
    pub end_time: u64,
    /// All signals declared in the FST hierarchy block.
    pub signals: Vec<FstSignalMeta>,
    /// Auxiliary trace comments (such as liveness lasso annotations).
    pub notes: Vec<String>,
    /// Number of value-change blocks indexed in the file.
    pub block_count: usize,
}

/// Decoded signal run-length values within a requested frame window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowSignal {
    /// Full hierarchical signal path.
    pub name: String,
    /// Bit width of the signal.
    pub width: usize,
    /// True for the trace's clock lane.
    pub clock: bool,
    /// `(frame, msb_first_bits)` transitions starting at `first_frame`.
    pub runs: Vec<(usize, String)>,
}

/// Result of a streamed windowed FST read (`[first_frame..=last_frame]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceWindow {
    /// Total number of frames in the complete trace.
    pub total_frames: usize,
    /// True when frames represent model steps rather than full clock cycles.
    pub steps: bool,
    /// Clamped first frame index included in this window.
    pub first_frame: usize,
    /// Clamped inclusive last frame index included in this window.
    pub last_frame: usize,
    /// Decoded run-length waveforms for each selected signal.
    pub signals: Vec<WindowSignal>,
    /// Auxiliary trace comments copied from the file metadata.
    pub notes: Vec<String>,
    /// Number of VC blocks actually read from disk/stream (for diagnostics/tests).
    pub blocks_read: usize,
}

/// Random-access FST reader over any seekable byte stream (`File`, `Cursor<Vec<u8>>`).
pub struct FstReader<R: Read + Seek> {
    reader: R,
    meta: FstMeta,
    widths: Vec<usize>,
    blocks: Vec<VcBlockIndex>,
}

impl FstReader<File> {
    /// Open an FST file and index its header, hierarchy, and VC block directory.
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        Self::new(file)
    }
}

impl FstReader<Cursor<Vec<u8>>> {
    /// Open an in-memory FST buffer.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self> {
        Self::new(Cursor::new(bytes))
    }
}

impl<R: Read + Seek> FstReader<R> {
    /// Parse header, geometry, hierarchy, and VC block offsets without reading
    /// any value-change stream payloads.
    pub fn new(mut reader: R) -> Result<Self> {
        let ScannedBlocks {
            start_time,
            end_time,
            timescale,
            mut widths,
            blocks,
            hier_bytes,
        } = scan_blocks(&mut reader)?;

        let ParsedHierarchy {
            mut signals,
            frames_comment,
            steps,
            notes,
        } = parse_hierarchy(&hier_bytes)?;
        for s in &mut signals {
            if let Some(&w) = widths.get(s.handle) {
                if w > 0 {
                    s.width = w;
                }
            }
        }
        if widths.is_empty() {
            widths = signals.iter().map(|s| s.width).collect();
        }
        let frames = frames_comment.unwrap_or_else(|| ((end_time / 10) as usize).max(1));
        let meta = FstMeta {
            frames,
            steps,
            timescale,
            start_time,
            end_time,
            signals,
            notes,
            block_count: blocks.len(),
        };
        Ok(FstReader {
            reader,
            meta,
            widths,
            blocks,
        })
    }

    /// Returns the decoded FST file metadata.
    pub fn meta(&self) -> &FstMeta {
        &self.meta
    }

    /// Stream only the VC blocks overlapping `[first_frame..=last_frame]` and
    /// decode ONLY the handles in `selected` (or all signals when `None`).
    pub fn read_window(
        &mut self,
        first_frame: usize,
        last_frame: usize,
        selected: Option<&[usize]>,
    ) -> Result<TraceWindow> {
        let max_frame = self.meta.frames.saturating_sub(1);
        let first = first_frame.min(max_frame);
        let last = last_frame.min(max_frame).max(first);

        let sig_indices: Vec<usize> = match selected {
            Some(sel) => sel
                .iter()
                .copied()
                .filter(|&i| i < self.meta.signals.len())
                .collect(),
            None => (0..self.meta.signals.len()).collect(),
        };
        let want_handles: HashSet<usize> = sig_indices
            .iter()
            .map(|&si| self.meta.signals[si].handle)
            .collect();

        let win_start_t = (first as u64) * 10;
        let win_end_t = (last as u64) * 10;

        // Per selected handle: collected `(frame, value)` runs across overlapping blocks.
        let mut handle_runs: Vec<(usize, Vec<(usize, String)>)> = sig_indices
            .iter()
            .map(|&si| (self.meta.signals[si].handle, Vec::new()))
            .collect();

        let mut blocks_read = 0usize;
        for blk in &self.blocks {
            // Skip blocks strictly before or strictly after the requested window.
            // Note: a block covering [0..=2560] holds frames 0..=255 (t = 0..2550).
            if blk.end_time < win_start_t || blk.start_time > win_end_t {
                continue;
            }
            // If `blk.end_time == win_start_t` and there is a later block starting at `win_start_t`,
            // prefer the later block (unless this is the last block).
            if blk.end_time == win_start_t
                && self.blocks.iter().any(|other| {
                    other.start_time == win_start_t && other.body_offset != blk.body_offset
                })
            {
                continue;
            }
            blocks_read += 1;
            self.reader.seek(SeekFrom::Start(blk.body_offset))?;
            let mut buf = vec![0u8; blk.body_len];
            self.reader.read_exact(&mut buf)?;
            let block_start_frame = blk.start_time.div_ceil(10) as usize;
            decode_vc_block_window(
                &buf,
                &self.widths,
                &want_handles,
                block_start_frame,
                first,
                last,
                &mut handle_runs,
            )?;
        }

        let mut out_signals = Vec::with_capacity(sig_indices.len());
        for (&si, (_, mut runs)) in sig_indices.iter().zip(handle_runs) {
            let sm = &self.meta.signals[si];
            if runs.first().is_none_or(|(f, _)| *f > first) {
                runs.insert(0, (first, "x".repeat(sm.width)));
            }
            out_signals.push(WindowSignal {
                name: sm.name.clone(),
                width: sm.width,
                clock: sm.clock,
                runs,
            });
        }

        Ok(TraceWindow {
            total_frames: self.meta.frames,
            steps: self.meta.steps,
            first_frame: first,
            last_frame: last,
            signals: out_signals,
            notes: self.meta.notes.clone(),
            blocks_read,
        })
    }

    /// Encode a requested frame window directly into compact `IFTR` v1 binary
    /// bytes (matching `informal_mcp::vcd::decode_iftr` and `ui/src/traceBin.ts`).
    pub fn encode_window_iftr(
        &mut self,
        first_frame: usize,
        last_frame: usize,
        selected: Option<&[usize]>,
    ) -> Result<Vec<u8>> {
        let win = self.read_window(first_frame, last_frame, selected)?;
        Ok(encode_trace_window_iftr(&win))
    }
}

/// Encode a [`TraceWindow`] into `IFTR` v1 binary format (runs carry absolute
/// frame numbers within `0..total_frames`, so `decodeIftr` renders any slice
/// or full trace seamlessly).
pub fn encode_trace_window_iftr(win: &TraceWindow) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64 + win.signals.len() * 32);
    buf.extend_from_slice(b"IFTR");
    buf.push(1u8);
    buf.push(u8::from(win.steps));
    buf.extend_from_slice(&(win.total_frames as u32).to_le_bytes());
    buf.extend_from_slice(&(win.signals.len() as u32).to_le_bytes());
    for s in &win.signals {
        let nb = s.name.as_bytes();
        buf.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        buf.extend_from_slice(nb);
        buf.extend_from_slice(&(s.width as u16).to_le_bytes());
        buf.push(u8::from(s.clock));
        buf.extend_from_slice(&(s.runs.len() as u32).to_le_bytes());
        for (start, val) in &s.runs {
            buf.extend_from_slice(&(*start as u32).to_le_bytes());
            let vb = val.as_bytes();
            buf.extend_from_slice(&(vb.len() as u16).to_le_bytes());
            buf.extend_from_slice(vb);
        }
    }
    buf
}
