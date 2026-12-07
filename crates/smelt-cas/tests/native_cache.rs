//! Native object cache acceptance tests.
//!
//! These pin the plan's §3.3 "C/C++ `cc`-crate dependencies" spec, quoted
//! verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "Native object compilations are content-addressed in the same CAS
//! >  (kache-style native cache). Objects link into ingots via the linker
//! >  stage; keyed by compiler + flags + source content. Cross-filesystem
//! >  restores copy (no hardlink) for mutable objects."
//!
//! The first test pins the sentence the plan states as the keying rule —
//! the cache key covers compiler + flags + source content — so a flag or
//! source edit moves the key and forces the compile, and an unchanged
//! invocation reuses the cached object. The next tests pin the
//! content-addressed object record in the same CAS (the store's own
//! enforcement), the linker-stage input commitment, the restore ladder's
//! no-hardlink rule with a real `restore_record` call, and the §3.7
//! planted controls. Running `cc` itself is the driver's job; this pins
//! the keying and cache contract the native compile owes the store.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use smelt_cas::{
    Error, Key, MemoryStore, Method, NativeRecord, NativeViolation, Store, Tag, drive_native,
    native_key, native_schedule, planted_hardlinked_restore, planted_missing_link_input,
    planted_stale_object, restore_record,
};

fn tempfile_dir(label: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-cas-native-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn exec_bit(path: &std::path::Path) -> bool {
    fs::metadata(path).unwrap().permissions().mode() & 0o100 != 0
}

#[test]
fn the_compiler_flags_and_source_are_keyed() {
    // §3.3: "keyed by compiler + flags + source content". The cache key
    // covers the toolchain identity, the exact flag list, and the source
    // digest, so any edit moves the key and forces the compile; an
    // unchanged invocation reuses the cached object.
    let op = native_schedule();
    let first = drive_native(&op);
    assert_eq!(first.violations, Vec::new(), "honest run must be clean");
    assert!(!first.hit, "no cache record — the object must compile");

    // The coordinator stores the ledger after the run; feeding it back as
    // `cached`, an identical invocation is a hit under the same key.
    let record = NativeRecord {
        key: first.key,
        object: op.object,
    };
    let mut again = op.clone();
    again.cached = Some(record.clone());
    let hit = drive_native(&again);
    assert!(hit.hit, "an unchanged invocation reuses the cached object");
    assert_eq!(hit.key, first.key, "same inputs, same cache key");
    assert_eq!(
        hit.object, record.object,
        "the link pulls the cached object"
    );

    // One flag changes: the key moves and the object recompiles.
    let mut flagged = op.clone();
    flagged.flags.push("-DZSTD_MULTITHREAD".into());
    flagged.cached = Some(record.clone());
    let moved = drive_native(&flagged);
    assert!(!moved.hit, "a changed flag forces the compile");
    assert_ne!(moved.key, first.key, "the cache key covers the flags");
    assert_eq!(
        moved.object, flagged.object,
        "a compile resolves this run's object"
    );

    // So do the source content and the compiler identity.
    let mut sourced = op.clone();
    sourced.source = Key::of(b"zstd decomposition source (edited)");
    sourced.cached = Some(record.clone());
    assert_ne!(
        native_key(&sourced.compiler, &sourced.flags, &sourced.source),
        first.key,
        "the cache key covers the source content"
    );
    let mut recompiled = op.clone();
    recompiled.compiler = Key::of(b"cc 14 x86_64-linux-gnu");
    recompiled.cached = Some(record);
    assert_ne!(
        native_key(&recompiled.compiler, &recompiled.flags, &recompiled.source),
        first.key,
        "the cache key covers the compiler identity"
    );

    // The keying rule is available standalone for callers that hold the
    // pieces and need the key without driving the decision — and it is not
    // the content key: the decision key covers the invocation, the record
    // key is the BLAKE3 of the object bytes.
    assert_eq!(native_key(&op.compiler, &op.flags, &op.source), first.key);
    assert_ne!(first.key, op.object);
}

#[test]
fn the_object_record_is_content_addressed_in_the_same_cas() {
    // §3.3: "Native object compilations are content-addressed in the same
    // CAS (kache-style native cache)". The object lands as a
    // `Tag::NativeObject` record keyed by the BLAKE3 of its own bytes —
    // the store refuses a key that is not (§3.6 invariant 1) — and serves
    // the bytes back for the link.
    let op = native_schedule();
    let report = drive_native(&op);
    assert!(!report.hit);

    let object = b"native object bytes";
    let content_key = Key::of(object);
    assert_eq!(
        report.object, content_key,
        "the resolved object is the record's content key"
    );

    let mut store = MemoryStore::new();
    store
        .insert(content_key, Tag::NativeObject.pack(false), object)
        .unwrap();
    store.commit().unwrap();
    let Some((tag, bytes)) = store.get(&content_key).unwrap() else {
        panic!("the native object must be committed");
    };
    assert_eq!(Tag::unpack(tag).unwrap(), (Tag::NativeObject, false));
    assert_eq!(bytes, object, "the served bytes are the object");

    // A key that claims other bytes is refused — "content-addressed" is
    // the store's invariant, not a convention.
    assert_eq!(
        store.insert(
            Key::of(b"not these bytes"),
            Tag::NativeObject.pack(false),
            object
        ),
        Err(Error::WrongBytes)
    );
}

#[test]
fn the_linker_stage_pulls_a_committed_record() {
    // §3.3: "Objects link into ingots via the linker stage". An invocation
    // that feeds an ingot resolves the object the link pulls — the fresh
    // run's on a compile, the cached record's on a hit — and the record
    // must be committed under that content key.
    let op = native_schedule();
    let fresh = drive_native(&op);
    assert_eq!(
        fresh.violations,
        Vec::new(),
        "the committed fixture feeds the link cleanly"
    );
    assert_eq!(
        fresh.object, op.object,
        "a compile resolves this run's object"
    );

    let mut cached_op = op.clone();
    cached_op.cached = Some(NativeRecord {
        key: fresh.key,
        object: op.object,
    });
    let hit = drive_native(&cached_op);
    assert!(hit.hit);
    assert_eq!(
        hit.object, op.object,
        "a hit resolves the cached record's object"
    );

    // Drop the record and the link loses its input: the linker stage would
    // pull nothing (§3.6 invariant 1 — a key that misses an input is a
    // bug).
    let mut uncommitted = op.clone();
    uncommitted.committed_record = None;
    let broken = drive_native(&uncommitted);
    assert_eq!(
        broken.violations,
        vec![NativeViolation::MissingLinkInput],
        "an uncommitted link input must be reported"
    );
}

#[test]
fn cross_filesystem_restores_copy_never_hardlink() {
    // §3.3: "Cross-filesystem restores copy (no hardlink) for mutable
    // objects". The ladder picks the CoW clone on the store's filesystem
    // and a plain copy across the boundary; hardlink is never a native
    // object's rung (§2.2.4 reserves it for immutable `.rlib` records).
    let op = native_schedule();
    assert_eq!(
        drive_native(&op).restore,
        Method::Clone,
        "same filesystem: the CoW clone rung"
    );
    let mut moved = op.clone();
    moved.cross_fs = true;
    let across = drive_native(&moved);
    assert_eq!(
        across.restore,
        Method::Copy,
        "cross filesystem: a plain copy, never a hardlink"
    );
    assert_eq!(across.violations, Vec::new());

    // The ladder actually restores the bytes, and the record's exec bit —
    // object files are data, never executable — rides the restore
    // (§2.2.4: "restored from the record at insert time").
    let object = b"native object bytes";
    let dir = tempfile_dir("restore");
    let dest = dir.join("libzstd.o");
    let used = restore_record(object, false, &dest, Method::Clone).unwrap();
    assert_eq!(
        fs::read(&dest).unwrap(),
        object,
        "content must survive the restore"
    );
    assert!(
        !exec_bit(&dest),
        "an object file is restored without the exec bit"
    );
    assert_ne!(
        used,
        Method::Hardlink,
        "the ladder never hardlinks a native object"
    );
}

#[test]
fn a_stale_reuse_is_caught() {
    // §3.7 planted-bug control: the cache reuses the record though a flag
    // changed — the link would pull an object compiled without it. The
    // oracle must report StaleReuse.
    let planted = planted_stale_object();
    assert_eq!(
        planted.violations,
        vec![NativeViolation::StaleReuse],
        "the planted bug must be caught, not served"
    );
    assert!(planted.hit, "the plant claims the cache hit");

    // The honest fixture the plant was built from is clean.
    let honest = drive_native(&native_schedule());
    assert_eq!(honest.violations, Vec::new());
}

#[test]
fn a_hardlinked_restore_is_caught() {
    // §3.7 planted-bug control: the restore forces the hardlink rung for a
    // mutable object across a filesystem boundary. The oracle must report
    // HardlinkedObject.
    let planted = planted_hardlinked_restore();
    assert_eq!(
        planted.violations,
        vec![NativeViolation::HardlinkedObject],
        "the planted bug must be caught, not served"
    );
    assert_eq!(
        planted.restore,
        Method::Hardlink,
        "the plant restores through the forbidden rung"
    );

    // The honest fixture the plant was built from is clean, and its
    // cross-filesystem rung is the plain copy.
    let honest = drive_native(&native_schedule());
    assert_eq!(honest.violations, Vec::new());
}

#[test]
fn a_missing_link_input_is_caught() {
    // §3.7 planted-bug control: the ingot's linker stage pulls the object
    // but the record never committed. The oracle must report
    // MissingLinkInput.
    let planted = planted_missing_link_input();
    assert_eq!(
        planted.violations,
        vec![NativeViolation::MissingLinkInput],
        "the planted bug must be caught, not served"
    );

    // The honest fixture the plant was built from is clean.
    let honest = drive_native(&native_schedule());
    assert_eq!(honest.violations, Vec::new());
}
