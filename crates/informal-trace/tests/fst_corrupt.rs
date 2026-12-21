//! Tests that corrupt or adversarial FST headers return `Err` cleanly rather
//! than panicking on integer overflow or aborting on huge allocations.

use informal_trace::fst_read::FstReader;

#[test]
fn rejects_overflowing_block_length() {
    // Block header: type=0 (HDR), blen = u64::MAX (body_len = u64::MAX - 8),
    // which would wrap `body_offset + body_len` past u64::MAX without checked_add.
    let mut bytes = Vec::new();
    bytes.push(0u8);
    bytes.extend_from_slice(&u64::MAX.to_be_bytes());
    bytes.extend_from_slice(&[0u8; 64]);
    let err = FstReader::from_bytes(bytes).err().expect("must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("overflow") || msg.contains("truncated") || msg.contains("exceeds limit"),
        "unexpected error: {msg}"
    );
}

#[test]
fn rejects_block_length_smaller_than_header() {
    let mut bytes = vec![0u8];
    bytes.extend_from_slice(&4u64.to_be_bytes());
    let err = FstReader::from_bytes(bytes).err().expect("must fail");
    assert!(
        err.to_string().contains("corrupt FST block length"),
        "unexpected error: {err}"
    );
}

#[test]
fn rejects_excessive_lz4_hierarchy_uncomp_len() {
    // Minimal valid header block (type 0, body 65 bytes) + HIER_LZ4 block (type 6)
    // claiming a 100 GiB uncompressed hierarchy length.
    let mut bytes = Vec::new();
    // HDR block: body_len = 65 => blen = 73
    bytes.push(0u8);
    bytes.extend_from_slice(&(65u64 + 8).to_be_bytes());
    bytes.extend_from_slice(&[0u8; 65]);
    // HIER_LZ4 block: type 6, body = [uncomp_len: u64 = 100 GiB] + 4 dummy bytes
    bytes.push(6u8);
    bytes.extend_from_slice(&(12u64 + 8).to_be_bytes());
    let huge: u64 = 100 * 1024 * 1024 * 1024;
    bytes.extend_from_slice(&huge.to_be_bytes());
    bytes.extend_from_slice(&[0u8; 4]);

    let err = FstReader::from_bytes(bytes).err().expect("must fail");
    assert!(
        err.to_string().contains("exceeds limit"),
        "unexpected error: {err}"
    );
}

#[test]
fn rejects_corrupt_geometry_count() {
    // Valid HDR block + GEOM block (type 3) whose `count` exceeds payload length.
    let mut bytes = Vec::new();
    bytes.push(0u8);
    bytes.extend_from_slice(&(65u64 + 8).to_be_bytes());
    bytes.extend_from_slice(&[0u8; 65]);

    bytes.push(3u8);
    bytes.extend_from_slice(&(18u64 + 8).to_be_bytes());
    bytes.extend_from_slice(&2u64.to_be_bytes()); // uncomp_len = 2
    bytes.extend_from_slice(&999_999_999u64.to_be_bytes()); // bogus count
    bytes.extend_from_slice(&[1u8, 1u8]);

    let err = FstReader::from_bytes(bytes).err().expect("must fail");
    assert!(
        err.to_string().contains("corrupt FST geometry count"),
        "unexpected error: {err}"
    );
}
