//! Low-level FST block directory scanning, geometry parsing, and LEB128/C-string decoders.

use super::MAX_FST_ALLOC;
use crate::fst_write::{FST_BL_GEOM, FST_BL_HDR, FST_BL_HIER_LZ4, FST_BL_VCDATA_DYN_ALIAS2};
use crate::lz4;
use anyhow::{bail, Result};
use std::io::{Read, Seek, SeekFrom};

#[derive(Debug, Clone, Copy)]
pub(super) struct VcBlockIndex {
    pub(super) body_offset: u64,
    pub(super) body_len: usize,
    pub(super) start_time: u64,
    pub(super) end_time: u64,
}

pub(super) struct ScannedBlocks {
    pub(super) start_time: u64,
    pub(super) end_time: u64,
    pub(super) timescale: i8,
    pub(super) widths: Vec<usize>,
    pub(super) blocks: Vec<VcBlockIndex>,
    pub(super) hier_bytes: Vec<u8>,
}

/// Scan an FST stream to index its header, geometry, LZ4 hierarchy payload, and
/// VC block byte ranges without reading any value-change payloads.
pub(super) fn scan_blocks<R: Read + Seek>(reader: &mut R) -> Result<ScannedBlocks> {
    let total_len = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;

    let mut start_time = 0u64;
    let mut end_time = 0u64;
    let mut timescale = -9i8;
    let mut widths: Vec<usize> = Vec::new();
    let mut blocks: Vec<VcBlockIndex> = Vec::new();
    let mut hier_raw: Option<Vec<u8>> = None;
    let mut saw_header = false;

    let mut pos = 0u64;
    while pos + 9 <= total_len {
        reader.seek(SeekFrom::Start(pos))?;
        let mut hdr = [0u8; 9];
        reader.read_exact(&mut hdr)?;
        let btype = hdr[0];
        let blen = u64::from_be_bytes(hdr[1..9].try_into().unwrap());
        if blen < 8 {
            bail!("corrupt FST block length {blen} at offset {pos}");
        }
        let body_len_u64 = blen - 8;
        let body_offset = pos
            .checked_add(9)
            .ok_or_else(|| anyhow::anyhow!("FST block offset overflow at {pos}"))?;
        let block_end = body_offset
            .checked_add(body_len_u64)
            .ok_or_else(|| anyhow::anyhow!("FST block length overflow at offset {pos}"))?;
        if block_end > total_len {
            bail!("truncated FST block type {btype} at offset {pos}");
        }
        let body_len = usize::try_from(body_len_u64)
            .ok()
            .filter(|&n| n <= MAX_FST_ALLOC)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "FST block length {body_len_u64} exceeds limit ({MAX_FST_ALLOC} bytes)"
                )
            })?;

        match btype {
            FST_BL_HDR => {
                if body_len < 65 {
                    bail!("truncated FST header block");
                }
                let mut hbuf = vec![0u8; body_len];
                reader.read_exact(&mut hbuf)?;
                start_time = u64::from_be_bytes(hbuf[0..8].try_into().unwrap());
                end_time = u64::from_be_bytes(hbuf[8..16].try_into().unwrap());
                timescale = hbuf[64] as i8;
                saw_header = true;
            }
            FST_BL_VCDATA_DYN_ALIAS2 => {
                if body_len < 24 {
                    bail!("truncated FST VC block");
                }
                let mut times_hdr = [0u8; 16];
                reader.read_exact(&mut times_hdr)?;
                let b_start = u64::from_be_bytes(times_hdr[0..8].try_into().unwrap());
                let b_end = u64::from_be_bytes(times_hdr[8..16].try_into().unwrap());
                blocks.push(VcBlockIndex {
                    body_offset,
                    body_len,
                    start_time: b_start,
                    end_time: b_end,
                });
            }
            FST_BL_GEOM => {
                let mut gbuf = vec![0u8; body_len];
                reader.read_exact(&mut gbuf)?;
                widths = parse_geometry(&gbuf)?;
            }
            FST_BL_HIER_LZ4 => {
                let mut hbuf = vec![0u8; body_len];
                reader.read_exact(&mut hbuf)?;
                if hbuf.len() < 8 {
                    bail!("truncated FST LZ4 hierarchy");
                }
                let uncomp_u64 = u64::from_be_bytes(hbuf[0..8].try_into().unwrap());
                let uncomp_len = usize::try_from(uncomp_u64)
                    .ok()
                    .filter(|&n| n <= MAX_FST_ALLOC)
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "FST hierarchy uncompressed length {uncomp_u64} exceeds limit ({MAX_FST_ALLOC} bytes)"
                        )
                    })?;
                hier_raw = Some(lz4::decompress(&hbuf[8..], uncomp_len)?);
            }
            _ => {
                // Skip blackout/auxiliary blocks cleanly.
            }
        }
        pos = block_end;
    }

    if !saw_header {
        bail!("missing FST header block");
    }
    let hier_bytes = hier_raw.ok_or_else(|| anyhow::anyhow!("missing FST hierarchy block"))?;
    Ok(ScannedBlocks {
        start_time,
        end_time,
        timescale,
        widths,
        blocks,
        hier_bytes,
    })
}

pub(super) fn read_uleb128(data: &[u8], off: &mut usize) -> Result<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    loop {
        if *off >= data.len() {
            bail!("truncated FST uleb128");
        }
        let b = data[*off];
        *off += 1;
        val |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 64 {
            bail!("FST uleb128 overflow");
        }
    }
}

pub(super) fn read_sleb128(data: &[u8], off: &mut usize) -> Result<i64> {
    let mut val = 0i64;
    let mut shift = 0u32;
    loop {
        if *off >= data.len() {
            bail!("truncated FST sleb128");
        }
        let b = data[*off];
        *off += 1;
        val |= i64::from(b & 0x7f) << shift;
        shift += 7;
        if (b & 0x80) == 0 {
            if shift < 64 && (b & 0x40) != 0 {
                val |= !0i64 << shift;
            }
            return Ok(val);
        }
        if shift >= 64 {
            bail!("FST sleb128 overflow");
        }
    }
}

pub(super) fn read_cstr<'a>(data: &'a [u8], off: &mut usize) -> Result<&'a str> {
    let start = *off;
    let rel = data[start..]
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| anyhow::anyhow!("unterminated FST string"))?;
    *off = start + rel + 1;
    std::str::from_utf8(&data[start..start + rel]).map_err(|e| anyhow::anyhow!("bad utf8: {e}"))
}

fn parse_geometry(body: &[u8]) -> Result<Vec<usize>> {
    if body.len() < 16 {
        bail!("truncated FST geometry block");
    }
    let uncomp_len = u64::from_be_bytes(body[0..8].try_into().unwrap());
    let count_u64 = u64::from_be_bytes(body[8..16].try_into().unwrap());
    let payload = &body[16..];
    if (payload.len() as u64) != uncomp_len {
        bail!(
            "compressed FST geometry ({} != {uncomp_len}) requires uncompressed geometry",
            payload.len()
        );
    }
    if count_u64 > payload.len() as u64 {
        bail!(
            "corrupt FST geometry count {count_u64} exceeds payload length {}",
            payload.len()
        );
    }
    let count = count_u64 as usize;
    let mut off = 0usize;
    let mut widths = Vec::with_capacity(count);
    for _ in 0..count {
        widths.push(read_uleb128(payload, &mut off)? as usize);
    }
    Ok(widths)
}
