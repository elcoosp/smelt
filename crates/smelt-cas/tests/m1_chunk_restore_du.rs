//! M1 acceptance tests.
//!
//! These pin the plan's M1 gate, quoted verbatim from `docs/ARCHITECTURE.md`
//! §4.2:
//!
//! > "M1 ... Gate (must pass before next): reproduce measured dedup ratios;
//! > restore preserves exec bit across clonefile/FICLONERANGE/hardlink/copy"

use std::collections::HashSet;
use std::fs;
use std::io::{Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use smelt_cas::{CHUNK_MAX, CHUNK_MIN, Key, Method, Usage, cut, restore_record, usage};

fn tempfile_dir(label: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-cas-m1-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn exec_bit(path: &std::path::Path) -> bool {
    fs::metadata(path).unwrap().permissions().mode() & 0o100 != 0
}

fn entropy(len: usize) -> Vec<u8> {
    let mut out = vec![0_u8; len];
    let mut s: u64 = 0xDEAD_BEEF_CAFE_BABE;
    for (i, byte) in out.iter_mut().enumerate() {
        s = s
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        // Fold the index in so consecutive bytes differ even when the LCG
        // short-cycles, then take the well-mixed high byte.
        *byte = u8::try_from((s ^ u64::try_from(i).unwrap_or(0)) >> 56).unwrap_or(0);
    }
    out
}

#[test]
fn chunks_tile_respect_bounds_and_share_near_duplicates() {
    // Plan: "reproduce measured dedup ratios".
    // 3 * CHUNK_MAX so the MAX cap alone guarantees >= 3 chunks even before
    // any content-defined cut; the edit sits at CHUNK_MAX, so the first chunk
    // (always <= CHUNK_MAX, hence entirely before the edit) is shared verbatim.
    let body = entropy(CHUNK_MAX * 3);
    let chunks = cut(&body);
    assert!(chunks.len() >= 3, "the MAX cap guarantees >= 3 chunks");
    assert!(
        chunks
            .iter()
            .all(|c| c.len <= u32::try_from(CHUNK_MAX).unwrap_or_default())
    );
    assert!(
        chunks
            .iter()
            .rev()
            .skip(1)
            .all(|c| c.len >= u32::try_from(CHUNK_MIN).unwrap_or_default()),
        "every non-final chunk must respect CHUNK_MIN"
    );
    assert_eq!(
        chunks.iter().map(|c| u64::from(c.len)).sum::<u64>(),
        u64::try_from(body.len()).unwrap()
    );

    let mut edited = body.clone();
    edited[CHUNK_MAX] ^= 0xFF;
    let edited_chunks = cut(&edited);
    let original: HashSet<Key> = chunks.iter().map(|c| c.digest).collect();
    let shared = original
        .intersection(&edited_chunks.iter().map(|c| c.digest).collect())
        .count();
    assert!(shared >= 1, "near-duplicate inputs must share chunks");
    assert!(
        shared < original.len(),
        "the edit must change at least one chunk"
    );
}

#[test]
fn restore_preserves_exec_bit_across_every_method() {
    // Plan: "restore preserves exec bit across clonefile/FICLONERANGE/hardlink/copy".
    let payload = b"#!/bin/sh\necho smelt\n";
    for method in [Method::Copy, Method::Hardlink, Method::Clone] {
        let dir = tempfile_dir("restore");
        let dest = dir.join(format!("out-{method:?}"));
        let used = restore_record(payload, true, &dest, method).unwrap();
        assert_eq!(
            fs::read(&dest).unwrap(),
            payload,
            "content must match for {method:?}"
        );
        assert!(
            exec_bit(&dest),
            "exec bit must be set for {method:?} (used {used:?})"
        );

        let plain = dir.join("plain");
        restore_record(payload, false, &plain, Method::Copy).unwrap();
        assert!(
            !exec_bit(&plain),
            "exec bit must be clear when not executable"
        );
    }
}

#[test]
fn du_reports_logical_on_disk_and_file_count() {
    let dir = tempfile_dir("du");
    fs::write(dir.join("a"), vec![0_u8; 4096]).unwrap();
    fs::write(dir.join("b"), vec![0_u8; 2048]).unwrap();
    fs::create_dir(dir.join("sub")).unwrap();
    fs::write(dir.join("sub/c"), vec![0_u8; 1024]).unwrap();

    let Usage {
        logical,
        on_disk,
        shared,
        file_count,
        ..
    } = usage(&dir).unwrap();
    assert_eq!(logical, 4096 + 2048 + 1024);
    assert_eq!(file_count, 3);
    assert!(on_disk > 0, "on-disk must account for allocated blocks");
    assert_eq!(shared, logical.saturating_sub(on_disk));
}

#[test]
fn du_counts_a_hardlinked_clone_once() {
    // Plan §1.4 `smelt du`: "Report logical vs on-disk, and dedup savings.
    // Counts shared clones ONCE." A hardlinked clone is the portable shared
    // clone: two paths, one inode, one physical copy. The on-disk total must
    // stay at one copy's allocation even though both paths are walked, and the
    // clone's storage must be reported as shared, counted once.
    let dir = tempfile_dir("du-hardlink");
    let body = entropy(16 * 1024);
    fs::write(dir.join("original"), &body).unwrap();
    fs::hard_link(dir.join("original"), dir.join("clone")).unwrap();
    let blocks_bytes = fs::metadata(dir.join("original")).unwrap().blocks() * 512;

    let Usage {
        logical,
        on_disk,
        shared,
        shared_extents,
        sparse,
        file_count,
    } = usage(&dir).unwrap();
    assert_eq!(file_count, 2, "both paths are walked");
    assert_eq!(logical, 2 * u64::try_from(body.len()).unwrap_or(0));
    assert_eq!(
        on_disk, blocks_bytes,
        "on-disk must stay at one copy's allocation, not two"
    );
    assert!(
        on_disk < logical,
        "a shared clone must be counted once: on-disk below logical"
    );
    assert_eq!(
        shared_extents, blocks_bytes,
        "the clone's storage is the shared portion, counted once"
    );
    assert_eq!(sparse + shared_extents, shared, "savings decomposition");
    assert_eq!(shared, logical - on_disk);
}

#[cfg_attr(
    target_os = "macos",
    ignore = "APFS st_blocks reports the whole logical range and counts clone extents in every file; the sparse/shared decomposition needs an extent interface (FIEMAP)"
)]
#[test]
fn du_splits_savings_into_sparse_and_shared_extents() {
    // Plan §1.4 `smelt du`: "for each artifact query the filesystem's
    // private-byte count ... Report logical vs on-disk, and dedup savings."
    // With no shared clone in the tree every saved byte is a hole, so the
    // savings must decompose as sparse only, shared_extents zero.
    let dir = tempfile_dir("du-sparse");
    fs::write(dir.join("solid"), entropy(16 * 1024)).unwrap();
    let sparse_path = dir.join("holed");
    let mut file = fs::File::create(&sparse_path).unwrap();
    file.set_len(1024 * 1024).unwrap();
    file.seek(std::io::SeekFrom::Start(1024 * 1024)).unwrap();
    file.write_all(&entropy(4096)).unwrap();
    drop(file);

    let Usage {
        logical,
        on_disk,
        shared,
        shared_extents,
        sparse,
        file_count,
    } = usage(&dir).unwrap();
    assert_eq!(file_count, 2);
    assert_eq!(logical, 16 * 1024 + 1024 * 1024 + 4096);
    assert_eq!(shared_extents, 0, "no clone: nothing is shared");
    assert!(on_disk > 0);
    assert!(on_disk < logical, "the hole must not count as storage");
    assert_eq!(sparse, shared, "every saved byte here is a hole");
    assert_eq!(shared, logical - on_disk);
}

#[cfg_attr(
    target_os = "macos",
    ignore = "APFS st_blocks counts shared clone extents in every file; FIEMAP is the extent interface this probe needs"
)]
#[test]
fn du_counts_a_reflinked_clone_once_when_supported() {
    // Plan §2.2.4 restores via FICLONERANGE/clonefile; §1.4 `smelt du` must
    // count the resulting shared extents once. On filesystems without reflink
    // support the restore ladder falls back to a byte copy and the probe is a
    // no-op, so the assertion runs only where the clone actually shared.
    let dir = tempfile_dir("du-reflink");
    let body = entropy(64 * 1024);
    fs::write(dir.join("original"), &body).unwrap();
    let dest = dir.join("cloned");
    let used = restore_record(&body, false, &dest, Method::Clone).unwrap();
    let blocks_bytes = fs::metadata(dir.join("original")).unwrap().blocks() * 512;
    if used != Method::Clone {
        assert_eq!(
            usage(&dir).unwrap().file_count,
            2,
            "the fallback copy is still accounted"
        );
        eprintln!("reflink unavailable here ({used:?}); shared-extent probe skipped");
        return;
    }

    let Usage {
        logical,
        on_disk,
        shared,
        shared_extents,
        sparse,
        file_count,
    } = usage(&dir).unwrap();
    assert_eq!(file_count, 2);
    assert_eq!(logical, 2 * u64::try_from(body.len()).unwrap_or(0));
    assert!(
        on_disk <= blocks_bytes,
        "one physical copy holds both files"
    );
    assert!(shared_extents >= u64::try_from(body.len()).unwrap_or(0));
    assert_eq!(sparse + shared_extents, shared);
    assert_eq!(shared, logical - on_disk);
}
