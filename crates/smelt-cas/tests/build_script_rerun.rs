//! M2 build-script rerun keying acceptance tests.
//!
//! These pin the plan's §3.2 "build.rs scripts" spec, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! > "Run sandboxed; the files/env they declare (`cargo:rerun-if-changed`,
//! >  `cargo:rerun-if-env-changed`) are keyed. Outputs cached by content.‌
//! >  The script's `OUT_DIR` contents join the key of the crate that reads
//! >  them.‌"
//!
//! The first test pins the sentence the plan underlines as the contract —
//! the declared files and env values are the rerun key — so a declared file
//! that changes moves the key and forces the rerun, and unchanged
//! declarations reuse the cached run. The next tests pin the `OUT_DIR` join
//! into the reading crate's key, content-cached outputs (the store's
//! content-addressing enforcement), and the §3.7 planted controls. The
//! sandbox execution of the script itself is the driver's job; this pins
//! the keying and cache contract the script run owes the store.

use smelt_cas::{
    Error, Group, Key, MemoryStore, ReadList, RerunOp, RerunViolation, Store, Tag, drive_rerun,
    explain, join_out_dir, planted_stale_reuse, planted_unjoined_out_dir, rerun_key,
    rerun_schedule,
};

/// A digest standing in for a declared input's content: file bytes or an
/// env value.
fn read(label: &[u8]) -> Key {
    Key::of(label)
}

/// The §3.2 fixture: a `config.rs`-emitting build script, the inputs it
/// declares (`cargo:rerun-if-changed` on a config file,
/// `cargo:rerun-if-env-changed` on a feature flag), and the `OUT_DIR` digest
/// its last run produced.
fn fixture() -> RerunOp {
    rerun_schedule()
}

/// The fixture's declarations with one declared file changed to new
/// content.
fn fixture_with_changed_file() -> RerunOp {
    let mut op = fixture();
    let mut declared = ReadList::new();
    declared.push(Group::Source, read(b"config/base.toml (changed)"));
    declared.push(Group::Env, read(b"SMELT_FEATURE=x"));
    op.declared = declared;
    op
}

#[test]
fn the_declared_files_and_env_are_keyed() {
    // §3.2: "the files/env they declare (cargo:rerun-if-changed,
    // cargo:rerun-if-env-changed) are keyed". The rerun key covers the
    // script and every declared input, so flipping one declared file moves
    // the key and forces the rerun; identical declarations reuse the cache.
    let op = fixture();
    let first = drive_rerun(&op);
    assert_eq!(first.violations, Vec::new(), "honest run must be clean");
    assert!(first.rerun, "no prior record — the script must run");

    // The coordinator stores the declarations after the run; feeding them
    // back as `prior`, a second run with the same declarations is a hit.
    let mut again = fixture();
    again.prior = Some(op.declared.clone());
    let hit = drive_rerun(&again);
    assert!(!hit.rerun, "unchanged declarations reuse the cached run");
    assert_eq!(hit.key, first.key, "same inputs, same run key");

    // One declared file changes: the key moves and the script reruns.
    let mut changed = fixture_with_changed_file();
    changed.prior = Some(op.declared.clone());
    let third = drive_rerun(&changed);
    assert!(third.rerun, "a changed declared file forces the rerun");
    assert_ne!(
        third.key, first.key,
        "the rerun key covers the declarations"
    );

    // The keying rule is available standalone for callers that hold the
    // pieces and need the key without driving the decision.
    assert_eq!(rerun_key(&op.script, &op.declared), first.key);
    assert_ne!(rerun_key(&op.script, &changed.declared), first.key);
}

#[test]
fn a_changed_env_declaration_reruns_and_explains_itself() {
    // cargo:rerun-if-env-changed is keyed exactly like a declared file, and
    // the declarations are a §1.4 read-list, so the why seam names the
    // group that changed: env, not source.
    let op = fixture();
    let first = drive_rerun(&op);
    assert!(first.rerun);

    let mut flipped = fixture();
    flipped.prior = Some(op.declared.clone());
    let mut declared = ReadList::new();
    declared.push(Group::Source, read(b"config/base.toml"));
    declared.push(Group::Env, read(b"SMELT_FEATURE=y"));
    flipped.declared = declared;
    let second = drive_rerun(&flipped);
    assert!(
        second.rerun,
        "a changed declared env value forces the rerun"
    );
    assert_ne!(second.key, first.key);

    let why = explain(&op.declared, &flipped.declared);
    assert_eq!(why.changed(), vec![Group::Env]);
}

#[test]
fn the_out_dir_joins_the_reading_crate_key() {
    // §3.2: "The script's OUT_DIR contents join the key of the crate that
    // reads them." The reading crate's unit key moves when the OUT_DIR
    // digest moves, and stays put when the OUT_DIR is byte-identical — the
    // script's outputs are invisible to its reader only through this join.
    let op = fixture();
    let joined = join_out_dir(&op.unit, &op.out_dir);
    let mut other = fixture();
    other.out_dir = read(b"OUT_DIR bytes (rebuilt)");
    let moved = join_out_dir(&other.unit, &other.out_dir);
    assert_ne!(joined, moved, "a rebuilt OUT_DIR moves the reader's key");

    let same = fixture();
    assert_eq!(
        join_out_dir(&same.unit, &same.out_dir),
        joined,
        "an identical OUT_DIR leaves the reader's key alone"
    );
    assert_ne!(joined, op.unit, "the join is not the bare unit key");
}

#[test]
fn outputs_are_cached_by_content() {
    // §3.2: "Outputs cached by content." The outputs are content-addressed
    // records — the store itself refuses a key that is not the BLAKE3 of
    // the bytes (§3.6 invariant 1), and serves the bytes back under it.
    let op = fixture();
    let report = drive_rerun(&op);
    let output = b"generated config.rs";
    let content_key = Key::of(output);

    let mut store = MemoryStore::new();
    store
        .insert(content_key, Tag::Blob.pack(false), output)
        .unwrap();
    store.commit().unwrap();
    let Some((tag, bytes)) = store.get(&content_key).unwrap() else {
        panic!("the cached output must be committed");
    };
    assert_eq!(Tag::unpack(tag).unwrap(), (Tag::Blob, false));
    assert_eq!(bytes, output);

    // A key that claims other bytes is refused — "cached by content" is the
    // store's invariant, not a convention.
    assert_eq!(
        store.insert(Key::of(b"not these bytes"), Tag::Blob.pack(false), output),
        Err(Error::WrongBytes)
    );
    let _ = report;
}

#[test]
fn a_stale_reuse_is_caught() {
    // §3.7 planted-bug control: the decision core reuses the cached run
    // though a declared input changed — the reader would compile against
    // the previous script's outputs. The oracle must report StaleReuse.
    let planted = planted_stale_reuse();
    assert_eq!(
        planted.violations,
        vec![RerunViolation::StaleReuse],
        "the planted bug must be caught, not served"
    );

    // The honest fixture the plant was built from is clean.
    let honest = drive_rerun(&fixture());
    assert_eq!(honest.violations, Vec::new());
}

#[test]
fn an_unjoined_out_dir_is_caught() {
    // §3.7 planted-bug control: the reader crate's key skips the OUT_DIR
    // join — the crate would be keyed as though the script never ran. The
    // oracle must report UnjoinedOutDir.
    let planted = planted_unjoined_out_dir();
    assert_eq!(
        planted.violations,
        vec![RerunViolation::UnjoinedOutDir],
        "the planted bug must be caught, not served"
    );

    // The honest fixture the plant was built from joins the OUT_DIR.
    let honest = drive_rerun(&fixture());
    assert_eq!(honest.violations, Vec::new());
    assert_eq!(
        honest.reader_key,
        Some(join_out_dir(&fixture().unit, &fixture().out_dir))
    );
}
