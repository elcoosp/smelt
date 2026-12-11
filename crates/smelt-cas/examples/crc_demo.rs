//! CRC32C demo: the integrity fold on every CAS lookup, head-slot open,
//! segment read, and index entry check — now hardware-accelerated where the
//! host carries the instruction.
//!
//! Run with `cargo run -p smelt-cas --example crc_demo`. It folds a buffer
//! through the real [`smelt_cas::crc32c`] path, prints the path the host
//! resolved (hardware or software) and the Castagnoli check vector, and
//! confirms the streaming `crc32c_parts` split matches the joined fold.

use smelt_cas::{crc32c, crc32c_hardware_enabled, crc32c_parts};

fn main() {
    // The Castagnoli check vector: CRC32C("123456789") = 0xE3069283.
    let vector = crc32c(b"123456789");
    println!("crc32c(b\"123456789\") = {vector:#010x} (want 0xe3069283)");
    assert_eq!(vector, 0xE306_9283);

    // The path this host folds with — hardware when the CPU carries the
    // CRC32C instruction (x86-64 SSE4.2 or AArch64 CRC), software otherwise.
    let path = if crc32c_hardware_enabled() {
        "hardware"
    } else {
        "software"
    };
    println!("fold path: {path}");

    // The streaming split must match the joined fold: the `pending`-buffer
    // carry is where a fold divergence would surface first.
    let body = b"the quick brown fox jumps over the lazy dog";
    let joined = crc32c(body);
    let split = crc32c_parts(&[&body[..9], &body[9..19], &body[19..]]);
    println!("joined = {joined:#010x}, split = {split:#010x}");
    assert_eq!(joined, split, "streaming split must match the joined fold");

    println!("crc32c demo green: vector + path + streaming all consistent");
}
