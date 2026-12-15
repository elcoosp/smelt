//! W10b acceptance (`docs/ARCHITECTURE.md` §5, Phase P2) — compile identity
//! from real MIR:
//!
//! > "Deliverables: `compile_key` derived from live `rustc_middle`
//! >  normalized MIR (binding-index locals, callee interfaces,
//! >  consts-by-value); `producer_id` = plugin version.
//! >  Acceptance: `cargo test -p smelt-codegen --test m2_identity` —
//! >  comment/whitespace/rename edits of CORPUS-2 produce identical keys
//! >  (INV-04); a body edit changes exactly the edited item's key."
//!
//! The plugin's `codegen_crate` derives each body's compile identity from
//! the live `rustc_middle` MIR before it records the §2.4.5 fallback, and
//! writes the per-crate identity record — the sorted set of per-item
//! compile keys, no item names — into the evidence store. §3.6 invariant
//! 4 is the gate: comment, whitespace, and rename edits compile
//! *nothing*, so the key sets are byte-identical; a behaviour edit
//! changes exactly the edited item's key. Item names stay out of the
//! record on purpose: a rename must not look like a rebuild.

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{FileStore, Store};

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// Build the driver binary and the plugin dylib (cargo is a no-op when
/// fresh): the tests drive the real coordinator edge through real worker
/// processes (INV-07), and only the loaded plugin's `codegen_crate` writes
/// identity records.
fn build_targets() {
    let root = target_dir()
        .parent()
        .expect("target has a parent")
        .to_path_buf();
    for args in [
        ["build", "-p", "smelt-driver", "--bin", "smelt-driver"].as_slice(),
        ["build", "-p", "smelt-codegen"].as_slice(),
    ] {
        let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(args)
            .current_dir(&root)
            .status()
            .expect("cargo runs");
        assert!(built.success(), "{args:?} builds");
    }
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w10b-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the copy root creates");
    for entry in fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}

/// Build a CORPUS-2 variant with the plugin attempted and return each
/// crate's identity record: the sorted per-item compile-key set the
/// plugin derived from live MIR.
fn identity_of(dir: &Path) -> BTreeMap<String, smelt_cas::IdentityRecord> {
    build_targets();
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(target_dir().join("smelt-driver")),
        plugin: None, // beside the driver binary: the plugin attempt runs
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the build succeeds");

    let fallbacks =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let mut records = BTreeMap::new();
    for name in ["liba", "libb"] {
        let (_, bytes) = fallbacks
            .get(&smelt_cas::crate_identity_key(name))
            .expect("the store probes")
            .unwrap_or_else(|| panic!("`{name}` carries an identity record (the plugin ran)"));
        let record =
            smelt_cas::IdentityRecord::decode(&bytes).expect("the identity record decodes");
        records.insert(name.to_owned(), record);
    }
    records
}

/// The fixture's liba, verbatim.
const LIBA: &str = "pub fn anchor() -> i32 {\n    17\n}\n";
/// The fixture's libb, verbatim.
const LIBB: &str = "pub fn doubled() -> i32 {\n    liba::anchor() * 2\n}\n";

fn write_sources(dir: &Path, anchor_src: &str, dependent_src: &str) {
    fs::write(dir.join("liba/src/lib.rs"), anchor_src).expect("liba's source writes");
    fs::write(dir.join("libb/src/lib.rs"), dependent_src).expect("libb's source writes");
}

/// The §5 W10b acceptance, first half: comment, whitespace, and rename
/// edits produce identical key sets (INV-04: edit invariance — no name
/// spelling, no spans, locals by binding index).
#[test]
fn comment_whitespace_and_rename_edits_produce_identical_keys() {
    let dir = scratch("invariance");
    copy_fixture_into(&dir);
    write_sources(&dir, LIBA, LIBB);
    let baseline = identity_of(&dir);

    // A comment edit: the MIR is untouched, so the keys are untouched.
    let commented = format!("// annotated for the edit-invariance gate\n{LIBA}");
    write_sources(&dir, &commented, LIBB);
    let after = identity_of(&dir);
    assert_eq!(
        baseline, after,
        "a comment edit compiles nothing: the key sets are identical"
    );

    // A whitespace edit: same body, reformatted — same keys.
    let spaced = "pub fn anchor() -> i32 {\n\n\n    17\n}\n";
    write_sources(&dir, spaced, LIBB);
    let after = identity_of(&dir);
    assert_eq!(
        baseline, after,
        "a whitespace edit compiles nothing: the key sets are identical"
    );

    // A rename edit: the function and its call site change spelling; the
    // normalized identity has no name spelling, and the callee interface
    // (signature shape) is unchanged — same keys, no item names in the
    // record.
    let renamed_anchor = "pub fn anchor2() -> i32 {\n    17\n}\n";
    let renamed_dependent = "pub fn doubled() -> i32 {\n    liba::anchor2() * 2\n}\n";
    write_sources(&dir, renamed_anchor, renamed_dependent);
    let after = identity_of(&dir);
    assert_eq!(
        baseline, after,
        "a rename edit compiles nothing: the key sets are identical"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The §5 W10b acceptance, second half: a body edit changes exactly the
/// edited item's key — liba's record differs by one key, libb's is
/// untouched (its callee interface did not change).
#[test]
fn a_body_edit_changes_exactly_the_edited_items_key() {
    let dir = scratch("body");
    copy_fixture_into(&dir);
    write_sources(&dir, LIBA, LIBB);
    let baseline = identity_of(&dir);

    // The behaviour edit: 17 → 42 in liba's body.
    write_sources(&dir, "pub fn anchor() -> i32 {\n    42\n}\n", LIBB);
    let after = identity_of(&dir);

    let liba_before = &baseline["liba"];
    let liba_after = &after["liba"];
    assert_ne!(liba_before, liba_after, "the edited item's key changes");
    let (added, removed) = liba_before.diff(liba_after);
    assert_eq!(
        (added.len(), removed.len()),
        (1, 1),
        "exactly one item's key changed: +{added:?} -{removed:?}"
    );

    // The dependent's identity is stable: its own MIR did not change, and
    // the callee interface it names by shape is unchanged.
    assert_eq!(
        baseline["libb"], after["libb"],
        "libb's key set is untouched by liba's body edit"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The record's own contract: the key set is sorted and duplicates fold
/// (INV-03 determinism), the frame round-trips, and a foreign or torn
/// record is an error, never silent bytes (§3.6 invariant 5).
#[test]
fn the_identity_record_frame_is_deterministic_and_checked() {
    let key_a = smelt_cas::Key::of(b"identity a");
    let key_b = smelt_cas::Key::of(b"identity b");
    let record = smelt_cas::IdentityRecord::new(vec![key_b, key_a, key_a]);
    assert_eq!(
        record.keys(),
        &[key_a, key_b],
        "the record is sorted and deduplicated (INV-03)"
    );

    let bytes = record.encode().expect("the record encodes");
    let decoded = smelt_cas::IdentityRecord::decode(&bytes).expect("the record decodes");
    assert_eq!(record, decoded, "the frame round-trips");

    let torn = &bytes[..bytes.len() - 1];
    assert!(
        smelt_cas::IdentityRecord::decode(torn).is_err(),
        "a torn record is an error, never silent bytes"
    );
    let mut foreign = bytes.clone();
    foreign[0] = b'X';
    assert!(
        smelt_cas::IdentityRecord::decode(&foreign).is_err(),
        "a foreign record is an error, never silent bytes"
    );

    // The record address is per-crate: two crates never alias their
    // identities.
    assert_ne!(
        smelt_cas::crate_identity_key("liba"),
        smelt_cas::crate_identity_key("libb")
    );

    // The tag the record packs is the one the format reserves for compile
    // identities (§2.4.2/W10b), and it unpacks — a record the store cannot
    // classify is never served (§3.6 invariant 5).
    let packed = smelt_cas::Tag::Identity.pack(false);
    assert_eq!(
        smelt_cas::Tag::unpack(packed),
        Some((smelt_cas::Tag::Identity, false))
    );
}
