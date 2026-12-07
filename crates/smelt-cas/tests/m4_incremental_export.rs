//! M4 incremental release export acceptance tests.
//!
//! These pin the plan's §2.5.6 "Release export" incremental form, quoted
//! verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "Release export: compact layout (content-hash order), `pwritev` cold (one
//! > kernel pass) or `clonefile(prev)` + `pwrite` changed pages + rehash only
//! > changed code-signature pages (~µs/page). Incremental link ~1–3 ms; full
//! > link only cold or layout-changing."
//!
//! The acceptance criterion this file pins: the incremental export reproduces
//! the cold image byte-for-byte while writing only the changed pages of the
//! previous release, through the §2.2.4 ladder's zero-copy clone rung
//! (`clonefile` on macOS, `FICLONE`/`FICLONERANGE` on Linux). §3.6 invariant
//! 3 binds the result ("Determinism: build twice → same bytes; cross-host
//! identical") and invariant 5 forbids serving a wrong image, so the export
//! verifies byte-identity against the cold image before the caller ever sees
//! `Ok` — the §3.7 planted control skips a changed page and must be caught.
//!
//! On Linux the release carries no code-signature section, so the rehash term
//! of §2.5.6 counts zero pages — the macOS-only term degrades to nothing on
//! this format, and the tests pin that count honestly.

use std::fs;
use std::path::PathBuf;

use smelt_cas::{
    Error, Ingot, IngotBuilder, Key, Release, incremental_export, planted_incremental_page_skip,
};

/// A fixture ingot whose bytes vary with `seed`, as in `m4_release.rs`.
fn ingot(seed: u8) -> (Key, Ingot) {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    let key = Key::domain("smelt release test", &[&raw]);
    let mut builder = IngotBuilder::new(key);
    let code: Vec<u8> = (0..64).map(|b| seed.wrapping_add(b)).collect();
    builder.code(&code);
    builder.rodata(&raw);
    let ingot = builder.finish().expect("the fixture ingot must build");
    (key, ingot)
}

/// A scratch directory for one test's files.
fn tempfile_dir(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-cas-m4-export-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("the temp dir must create");
    path
}

/// Write `release`'s cold image to `path`.
fn write_image(release: &Release, path: &PathBuf) {
    fs::write(path, release.to_bytes()).expect("the prev image must write");
}

#[test]
fn the_incremental_export_reproduces_the_cold_image() {
    // §2.5.6: "`clonefile(prev)` + `pwrite` changed pages". The export clones
    // the previous image, patches the pages the new release changed, and the
    // result must be byte-identical to the cold image — §3.6 invariant 3.
    let dir = tempfile_dir("reproduces");
    let prev_path = dir.join("app.prev");
    let out_path = dir.join("app.next");

    let prev = Release::build(&[ingot(1), ingot(2)]).expect("the prev must build");
    let next = Release::build(&[ingot(1), ingot(3)]).expect("the next must build");
    write_image(&prev, &prev_path);

    let link = incremental_export(&prev_path, &next, &out_path).expect("the export must succeed");
    let served = fs::read(&out_path).expect("the export must leave the image");
    assert_eq!(
        served,
        next.to_bytes(),
        "the incremental image is the cold image"
    );
    assert!(
        link.pages_patched >= 1,
        "a changed release patches at least one page"
    );
    assert_eq!(
        link.signature_pages_rehashed, 0,
        "the release format carries no code-signature section on Linux"
    );
    assert_eq!(link.prev, prev_path);
    assert_eq!(link.out, out_path);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn an_unchanged_next_patches_zero_pages() {
    // The no-op relink: the same ingot set rebuilds the same image, the page
    // diff is empty, and the clone alone reproduces the release — the export
    // analogue of the §2.1 no-op build path.
    let dir = tempfile_dir("no-change");
    let prev_path = dir.join("app.prev");
    let out_path = dir.join("app.next");

    let prev = Release::build(&[ingot(1), ingot(2)]).expect("the release must build");
    write_image(&prev, &prev_path);

    let link = incremental_export(&prev_path, &prev, &out_path).expect("the export must succeed");
    assert_eq!(link.pages_patched, 0, "an identical image changes no pages");
    assert_eq!(link.bytes_patched, 0);
    let served = fs::read(&out_path).expect("the export must leave the image");
    assert_eq!(served, prev.to_bytes());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn grown_and_shrunk_nexts_hold_byte_identity() {
    // A layout-changing next: more ingots grow the image, fewer shrink it —
    // `ftruncate` moves the cloned file to the cold length either way, and
    // the result still matches the cold image byte for byte.
    let dir = tempfile_dir("resize");
    let prev_path = dir.join("app.prev");

    let prev = Release::build(&[ingot(1)]).expect("the release must build");
    write_image(&prev, &prev_path);

    let bigger = Release::build(&[ingot(1), ingot(2), ingot(3)]).expect("the next must build");
    let grown_path = dir.join("app.grown");
    let grown = incremental_export(&prev_path, &bigger, &grown_path)
        .expect("the grown export must succeed");
    let served = fs::read(&grown_path).expect("the grown image must be on disk");
    assert_eq!(
        served.len(),
        bigger.to_bytes().len(),
        "the clone grew to the cold length"
    );
    assert_eq!(served, bigger.to_bytes());
    assert!(grown.pages_patched >= 1);

    let smaller = Release::build(&[ingot(4)]).expect("the next must build");
    let shrunk_path = dir.join("app.shrunk");
    let shrunk = incremental_export(&prev_path, &smaller, &shrunk_path)
        .expect("the shrunk export must succeed");
    let served = fs::read(&shrunk_path).expect("the shrunk image must be on disk");
    assert_eq!(
        served.len(),
        smaller.to_bytes().len(),
        "the clone shrank to the cold length"
    );
    assert_eq!(served, smaller.to_bytes());
    assert!(shrunk.pages_patched >= 1);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_exported_image_reopens_through_the_format() {
    // The incremental image is a §2.5.6 release: it reopens through
    // [`Release::from_bytes`] and carries the next release's content UUID.
    let dir = tempfile_dir("reopens");
    let prev_path = dir.join("app.prev");
    let out_path = dir.join("app.next");

    let prev = Release::build(&[ingot(1)]).expect("the release must build");
    write_image(&prev, &prev_path);
    let next = Release::build(&[ingot(1), ingot(2)]).expect("the next must build");
    incremental_export(&prev_path, &next, &out_path).expect("the export must succeed");

    let served = fs::read(&out_path).expect("the export must leave the image");
    let reopened = Release::from_bytes(&served).expect("the image must reopen");
    assert_eq!(
        reopened.uuid(),
        next.uuid(),
        "the exported image is the next release"
    );
    assert_eq!(reopened.ingot_count(), next.ingot_count());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_skipped_page_is_caught_before_the_image_is_served() {
    // §3.7 planted control: the export runs with the first changed page
    // skipped. The byte-identity verification must reject the image —
    // [`Error::Integrity`] — so a wrong page set is never reported as a
    // release (§3.6 invariant 5: "never wrong bytes").
    let dir = tempfile_dir("planted");
    let prev_path = dir.join("app.prev");
    let out_path = dir.join("app.next");

    let prev = Release::build(&[ingot(1), ingot(2)]).expect("the prev must build");
    write_image(&prev, &prev_path);
    let next = Release::build(&[ingot(1), ingot(3)]).expect("the next must build");

    let planted = planted_incremental_page_skip(&prev_path, &next, &out_path);
    assert_eq!(
        planted.expect_err("the planted skip must fail verification"),
        Error::Integrity,
        "the skipped page must be caught as an integrity failure"
    );
    let served = fs::read(&out_path).expect("the planted image must be on disk");
    assert_ne!(
        served,
        next.to_bytes(),
        "the planted export must not have produced the cold image"
    );
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_missing_prev_reports_the_filesystem_error() {
    // The clone rung needs the previous image; a missing `prev` is an `Io`
    // error, never a silently full write.
    let dir = tempfile_dir("missing");
    let out_path = dir.join("app.next");
    let next = Release::build(&[ingot(1)]).expect("the release must build");
    let exported = incremental_export(&dir.join("absent"), &next, &out_path);
    assert!(
        matches!(exported, Err(Error::Io(_))),
        "a missing prev must surface as a filesystem error, got {exported:?}"
    );
    fs::remove_dir_all(&dir).ok();
}
