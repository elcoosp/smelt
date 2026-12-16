//! `smelt-cas` chunk tier, `CoW` restore, and `du` demo.

use std::collections::HashSet;
use std::fs;

use smelt_cas::{CHUNK_MAX, Method, Usage, cut, restore_record, usage};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut body = vec![0_u8; CHUNK_MAX * 2];
    let mut state: u64 = 0xDEAD_BEEF_CAFE_BABE;
    for (i, byte) in body.iter_mut().enumerate() {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *byte = u8::try_from((state ^ u64::try_from(i).unwrap_or(0)) >> 56).unwrap_or(0);
    }
    let chunks = cut(&body);
    let mut edited = body.clone();
    edited[CHUNK_MAX] ^= 0xFF;
    let edited_chunks = cut(&edited);
    let original: HashSet<_> = chunks.iter().map(|c| c.digest).collect();
    let edited_set: HashSet<_> = edited_chunks.iter().map(|c| c.digest).collect();
    let shared = original.intersection(&edited_set).count();
    println!(
        "cut {} bytes into {} chunks; {} shared with a 1-byte edit",
        body.len(),
        chunks.len(),
        shared
    );

    let dir = std::env::temp_dir().join(format!("smelt-cas-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let dest = dir.join("record");
    let used = restore_record(b"#!/bin/sh\necho smelt\n", true, &dest, Method::Clone)?;
    println!("restored via {used:?}");
    let Usage {
        logical,
        on_disk,
        shared: saved,
        file_count,
        shared_extents,
        sparse,
    } = usage(&dir)?;
    println!(
        "du: {file_count} files, {logical} logical, {on_disk} on-disk, {saved} saved \
         ({sparse} sparse, {shared_extents} shared extents)"
    );
    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
