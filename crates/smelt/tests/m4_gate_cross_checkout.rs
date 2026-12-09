//! M4 acceptance: the §5 W25 cross-checkout byte-identity gate's real
//! edge (`xtask gate g4`'s `cross-checkout` stage).
//!
//! The gate's deliverables, quoted from the order:
//!
//! > "target-normalization rules (endianness, path stripping, UUID
//! >  derivation) proven across macOS/Linux for identical inputs.
//! >  Acceptance: `cargo run -p xtask -- gate g4` — same CORPUS-2 inputs
//! >  ⇒ identical release bytes on both CI lanes."
//!
//! The rules' decision core lives in the harness (`xtask::gate`); this
//! test is the reality it audits: the CORPUS-2 fixture is copied to two
//! checkout paths of deliberately unequal shape, the real release
//! lifecycle (`smelt::release::release_at` — real workers, real plugin
//! emit at the release tier, real cold export) runs in each, and the two
//! artifacts are read back and compared byte for byte, UUID for UUID,
//! with the path-stripping rule scanned against each artifact's own
//! checkout. Identical bytes across hosts is the two CI lanes' job — this
//! test is the per-host half both lanes run.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this test
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt::release;

/// A checkout path of this test's own shape; the two calls use names of
/// deliberately unequal length, so a rule keyed on the path's shape would
/// break here, not on a neat pair.
fn scratch(label: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-w25-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Whether the artifact's bytes embed the checkout path (the §5 W25
/// path-stripping rule, scanned against the artifact's own checkout).
fn embeds_checkout(artifact: &[u8], checkout: &Path) -> bool {
    let path = checkout.as_os_str().as_encoded_bytes();
    !path.is_empty() && artifact.windows(path.len()).any(|window| window == path)
}

#[test]
fn the_same_inputs_export_identical_release_bytes_at_two_checkouts() {
    // Unequal checkout shapes: a short root and a long, deeper one.
    let checkout_a = scratch("a");
    let checkout_b = scratch("a-much-deeper-nest-for-the-beta-checkout-22");
    copy_fixture_into(&checkout_a);
    copy_fixture_into(&checkout_b);

    // The real lifecycle in each: build at the release profile, emit, export.
    let export_a = release::release_at(&checkout_a).expect("the first checkout exports");
    let export_b = release::release_at(&checkout_b).expect("the second checkout exports");

    let bytes_a = fs::read(&export_a.artifact).expect("the first artifact reads");
    let bytes_b = fs::read(&export_b.artifact).expect("the second artifact reads");

    // The byte-identity rule (INV-03): the same inputs, the same bytes.
    assert_eq!(
        bytes_a, bytes_b,
        "two checkouts of the same inputs must export identical release bytes"
    );

    // The UUID-derivation rule (D-09): the content UUID is a pure
    // function of the sorted ingot keys and the layout parameters — the
    // same inputs derive the same UUID.
    assert_eq!(
        export_a.uuid, export_b.uuid,
        "the D-09 content UUID must be checkout-free"
    );

    // The emit-coverage rule: the same sources emit the same coverage.
    assert_eq!(
        export_a.ingot_count, export_b.ingot_count,
        "the emit coverage must be checkout-free"
    );

    // The path-stripping rule: neither artifact embeds its own checkout.
    assert!(
        !embeds_checkout(&bytes_a, &checkout_a),
        "the first export leaked its checkout path (§2.3.3's checkout-free \
         spellings)"
    );
    assert!(
        !embeds_checkout(&bytes_b, &checkout_b),
        "the second export leaked its checkout path (§2.3.3's checkout-free \
         spellings)"
    );

    let _ = fs::remove_dir_all(&checkout_a);
    let _ = fs::remove_dir_all(&checkout_b);
}
