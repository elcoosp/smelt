//! M4 release export acceptance tests.
//!
//! These pin the plan's §2.5.6 "Release export" spec and the §4.2 M4 gate,
//! quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "Release export: compact layout (content-hash order), `pwritev` cold (one
//! > kernel pass) or `clonefile(prev)` + `pwrite` changed pages + rehash only
//! > changed code-signature pages (~µs/page). Incremental link ~1–3 ms; full
//! > link only cold or layout-changing."
//!
//! and the M4 gate from §4.2, with §3.6 invariant 3:
//!
//! > "build twice → same bytes; cross-host identical." (§3.6 invariant 3)
//! > "build-twice byte-identity; cross-host (macOS/Linux) identical bytes." (§4.2 M4 gate)
//!
//! A [`Release`] is the deterministic compact-layout image: ingots sorted by
//! their compile key (content-hash order), concatenated, stamped with a
//! deterministic content UUID. [`Link::release`] fetches each ingot from the
//! CAS by key and builds the image, so the release path reads recorded outputs
//! and never host-relative state.

use smelt_cas::{
    CompileId, Error, Ingot, IngotBuilder, Key, Link, MemoryStore, Panic, Producer, Release, Store,
    Tag, Target, Tier, compile_key,
};

/// A synthetic ingot keyed under a distinct compile identity, for the release
/// path. The key is the §2.4.2 `compile_key` the CAS stores the ingot under.
fn ingot(seed: u8) -> (Key, Ingot) {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    let id = CompileId::from_bytes(raw);
    let key = compile_key(
        &id,
        Tier::Release,
        Target::LinuxX86_64,
        Panic::Abort,
        Producer::new(1),
    );
    let mut builder = IngotBuilder::new(key);
    builder.code(&[seed; 16]);
    builder.rodata(&[seed]);
    (key, builder.finish().expect("synthetic ingot must build"))
}

#[test]
fn build_twice_yields_byte_identical_images() {
    // Plan §3.6 invariant 3 + §4.2 M4 gate: "build twice → same bytes".
    let ingots = [ingot(1), ingot(2), ingot(3)];
    let first = Release::build(&ingots).expect("release must build");
    let second = Release::build(&ingots).expect("release must build");
    assert_eq!(first.to_bytes(), second.to_bytes());
    assert_eq!(first.uuid(), second.uuid());
}

#[test]
fn cross_host_layout_is_insertion_order_invariant() {
    // Plan §4.2 M4 gate: "cross-host (macOS/Linux) identical bytes". The image
    // is a pure function of the ingot set, so the insertion order fed to the
    // builder cannot change a byte — compact layout sorts by content-hash.
    let forward = [ingot(1), ingot(2), ingot(3)];
    let reverse = [ingot(3), ingot(2), ingot(1)];
    let a = Release::build(&forward).expect("release must build");
    let b = Release::build(&reverse).expect("release must build");
    assert_eq!(a.to_bytes(), b.to_bytes());
    assert_eq!(a.uuid(), b.uuid());
    assert_eq!(a.ingot_count(), 3);
}

#[test]
fn compact_layout_sorts_ingots_by_content_hash() {
    // Plan §2.5.6: "compact layout (content-hash order)". The body is the
    // concatenation of ingot records in increasing compile-key order.
    let ingots = [ingot(3), ingot(1), ingot(2)];
    let release = Release::build(&ingots).expect("release must build");
    let keys = release.ingot_keys().expect("keys must parse");
    assert_eq!(keys.len(), 3);
    assert!(
        keys.windows(2).all(|pair| pair[0] < pair[1]),
        "ingot records must appear in increasing compile-key order"
    );
}

#[test]
fn content_uuid_discriminates_ingot_sets() {
    let a = Release::build(&[ingot(1), ingot(2)]).expect("release must build");
    let b = Release::build(&[ingot(1), ingot(3)]).expect("release must build");
    assert_ne!(a.uuid(), b.uuid());
}

#[test]
fn release_round_trips_through_its_own_bytes() {
    let ingots = [ingot(1), ingot(2)];
    let release = Release::build(&ingots).expect("release must build");
    let bytes = release.to_bytes();
    let reopened = Release::from_bytes(&bytes).expect("release must reopen");
    assert_eq!(reopened.to_bytes(), bytes);
    assert_eq!(reopened.uuid(), release.uuid());
    assert_eq!(reopened.ingot_count(), release.ingot_count());
}

#[test]
fn release_round_trips_through_the_store() {
    // Plan §2.5.6: the release path reads ingots the CAS stores under their
    // compile key. `Link::release` fetches each one and builds the image.
    let ingots = [ingot(1), ingot(2)];
    let mut store = MemoryStore::new();
    let mut keys = Vec::new();
    for (key, ingot) in &ingots {
        store
            .insert(*key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("ingot must insert");
        keys.push(*key);
    }
    store.commit().expect("commit must succeed");

    let via_store = store.release(&keys).expect("Link::release must build");
    let direct = Release::build(&ingots).expect("release must build");
    assert_eq!(via_store.uuid(), direct.uuid());
    assert_eq!(via_store.to_bytes(), direct.to_bytes());
}

#[test]
fn release_reports_a_missing_ingot_as_not_found() {
    let mut store = MemoryStore::new();
    store.commit().expect("commit must succeed");
    let bogus = Key::domain("smelt release test", &[b"missing"]);
    // A release over a key the CAS does not hold is reported, not guessed at.
    assert_eq!(store.release(&[bogus]).unwrap_err(), Error::NotFound);
}

#[test]
fn release_rejects_a_non_ingot_record() {
    let mut store = MemoryStore::new();
    let bytes = b"not an ingot";
    let key = Key::of(bytes);
    store
        .insert(key, Tag::Blob.pack(false), bytes)
        .expect("blob must insert");
    store.commit().expect("commit must succeed");
    // The release path reads only ingots; a blob under the requested key is an
    // integrity error, never silently treated as code.
    assert_eq!(store.release(&[key]).unwrap_err(), Error::Integrity);
}

/// §5 W22's cold half: [`export_cold`] writes the image in one `pwritev`
/// pass and the file's bytes are the image's own — read-back verified
/// before the export reports `Ok` (§3.6 invariant 5), so the reopened
/// artifact is byte-identical to the release that produced it.
#[test]
fn the_cold_export_writes_one_pwritev_pass_and_verifies() {
    let ingots = [ingot(1), ingot(2)];
    let release = Release::build(&ingots).expect("release must build");
    let dir = std::env::temp_dir().join(format!("smelt-m4-cold-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    let path = dir.join("release.smr");

    let cold = smelt_cas::export_cold(&release, &path).expect("the cold export");
    assert_eq!(cold.bytes, release.to_bytes().len());
    assert_eq!(cold.kernel_passes, 1, "one kernel pass: {cold:?}");
    let on_disk = std::fs::read(&path).expect("the artifact reads");
    assert_eq!(on_disk, release.to_bytes(), "the file is the image's bytes");
    let reopened = Release::from_bytes(&on_disk).expect("the artifact reopens");
    assert_eq!(reopened.uuid(), release.uuid());
    // A second export of the same image is byte-identical (§3.6 invariant 3).
    let again = smelt_cas::export_cold(&release, &dir.join("again.smr")).expect("re-export");
    assert_eq!(
        std::fs::read(&again.path).expect("the re-export reads"),
        on_disk,
        "two exports of one image are byte-identical"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The release body parses back into the ingots it was built from, each
/// still vouched for by the compile key its header carries (INV-01) — the
/// reader the artifact's execution edge loads the code from.
#[test]
fn the_release_body_parses_into_vouched_ingots() {
    let ingots = [ingot(1), ingot(2), ingot(3)];
    let release = Release::build(&ingots).expect("release must build");
    let pairs = smelt_cas::ingots_of(&release).expect("the body parses");
    let mut keys: Vec<Key> = pairs.iter().map(|(key, _)| *key).collect();
    keys.sort_unstable();
    let mut expected: Vec<Key> = ingots.iter().map(|(key, _)| *key).collect();
    expected.sort_unstable();
    assert_eq!(keys, expected, "the body carries exactly the built set");
    for (key, ingot) in &pairs {
        assert_eq!(
            Key::from_bytes(ingot.header().key),
            *key,
            "each record vouches for its key"
        );
    }
}

/// The record walk honors the record's full §2.5.6 tiling — including the
/// D-08 unwind section W21's emission fills on real records. This is the
/// regression control for the walk: a record whose unwind section is
/// non-empty must parse whole, not be cut short at the rodata boundary.
#[test]
fn the_record_walk_carries_the_unwind_section() {
    let mut builder = IngotBuilder::new(ingot(7).0);
    builder.code(&[0xB8, 0x2A, 0x00, 0x00, 0x00, 0xC3]);
    builder.rodata(&[7]);
    builder.unwind(&[0x1B, 0x0B, 0x00, 0x00]);
    let (key, ingot) = (ingot(7).0, builder.finish().expect("the ingot builds"));
    assert!(
        !ingot.unwind().is_empty(),
        "the fixture carries unwind bytes"
    );
    let release = Release::build(&[(key, ingot)]).expect("release must build");
    let pairs = smelt_cas::ingots_of(&release).expect("the body parses");
    assert_eq!(pairs.len(), 1);
    assert_eq!(
        pairs[0].1.unwind(),
        &[0x1B, 0x0B, 0x00, 0x00],
        "the record's unwind section survives the round trip"
    );
}
