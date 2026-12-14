//! W43 acceptance, engine half (`docs/ARCHITECTURE.md` §5, Phase P9 —
//! authored this delivery from the measured 29.5 s row): the warm-path
//! reuse at corpus scale. The plan line the file pins:
//!
//! > "W43 · Warm-path reuse at corpus scale · L · crates: smelt-driver +
//! >  smelt-cas + xtask — instrument the warm cycle's phases (reuse-
//! >  decision time, FE sessions dispatched, CG stock re-invocations,
//! >  rlib restores, metadata decodes, incremental reopens, flock waits)
//! >  and record an INV-12 breakdown row showing where the wall goes;
//! >  fix the dominant cost with a real engine change; before/after
//! >  CORPUS-50 warm-edit rows."
//!
//! The measured BEFORE row (this host, this delivery's §5 evidence): a
//! CORPUS-50 warm cycle rebuilding ONE unit cost ~29.6 s, and the
//! breakdown's dominant phases were the store edges — every
//! `get`/`contains` lookup re-parsed and re-verified the WHOLE committed
//! segment (a full-segment BLAKE3 + CRC per call), the flush re-read the
//! whole file twice after the commit had just written it, and a commit
//! with zero staged records still built a full cumulative segment. The
//! tests in this file pin the three engine fixes red→green and the
//! honesty controls that must not regress with them.

use smelt_cas::stats;
use smelt_cas::{FileStore, Key, MappedStore, MemoryStore, Store, Tag};

/// The scratch path for one writer's store file.
fn scratch(name: &str) -> std::path::PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "smelt-cas-m9-warm-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let _ = std::fs::remove_file(&dir);
    dir
}

/// A committed store with `count` records of ~2 KB each — the shape the
/// CORPUS-50 records store carries (fifty rlibs of generated crates).
fn committed_store(store: &mut impl Store, count: usize, payload_len: usize) -> Vec<Key> {
    let mut keys = Vec::with_capacity(count);
    for index in 0..count {
        let bytes = vec![u8::try_from(index % 251).expect("a byte"); payload_len];
        let key = Key::of(&bytes);
        store
            .insert(key, Tag::Blob.pack(false), &bytes)
            .expect("the record inserts");
        keys.push(key);
    }
    store.commit().expect("the store commits");
    keys
}

/// The engine fix, part 1 (RED before it): a committed tip is PARSED once
/// — at the commit (or open) that produced it — not once per lookup. The
/// measured BEFORE row paid a full-segment digest per `get`/`contains`
/// (`store_open` 2.6 s, `cert_load` 6.2 s, `ingest_sources` 12.0 s at
/// CORPUS-50 — every ingested file's `contains` re-verified the whole
/// segment). The cached index keeps every served byte's integrity: the
/// head slots are re-decoded on every access, and `payload` still checks
/// the per-record CRC and the content address at serve time.
#[test]
fn the_tip_is_parsed_once_per_commit_not_once_per_lookup() {
    let mut engine = MemoryStore::new();
    let keys = committed_store(&mut engine, 40, 2048);

    let _ = stats::snapshot(); // reset the accumulators this test inherits
    let before = stats::snapshot();
    let _ = before;
    let _ = before;

    // One hundred lookups over the committed tip — the warm cycle's
    // shape (per-file contains checks, per-record loads).
    for key in &keys {
        let _ = engine.get(key).expect("the record serves");
    }
    for key in &keys {
        assert!(
            engine.contains(key).expect("the probe answers"),
            "the committed record is present"
        );
    }
    let rows = stats::snapshot();
    let parses = rows
        .iter()
        .find(|row| row.phase == "segment_parse")
        .map_or(0, |row| row.count);
    // The committed tip parses AT MOST once for 200 lookups, never per
    // lookup (the BEFORE row's dominant cost) — zero when the commit
    // itself handed the chain cache the index it built (§5 W43's residual
    // fix: the delta commit carries its own link into the cache).
    assert!(
        parses <= 1,
        "the committed tip parses once for 200 lookups, not per lookup \
         (the BEFORE row's dominant cost): {parses}"
    );
}

/// The honesty control for the cached tip: a torn SLOT (the planted-bug
/// lever) must still fall back to the full scan and answer Torn — the
/// cache never serves past a slot whose CRC no longer verifies. The
/// durability oracle's rollback rule (§3.7) rides this.
#[test]
fn a_torn_slot_is_never_served_past_the_cached_tip() {
    let path = scratch("tear-slot");
    let _ = std::fs::remove_file(&path);
    let mut engine = MappedStore::create(&path).expect("the mapping creates");
    let keys = committed_store(&mut engine, 8, 512);
    engine
        .get(&keys[0])
        .expect("the record serves before the tear");

    engine.tear_active_slot_crc();
    // The torn generation is never served WHOLE: Ok(None) (rollback to
    // absence) or Err (Torn) — never wrong bytes (§3.6 invariant 5); the
    // mmap_arena tests pin the rollback shape this lever exists for.
    let served = engine.get(&keys[0]);
    assert!(
        served.as_ref().map_or(true, Option::is_none),
        "the torn slot's segment is never served from the cache: {served:?}"
    );
}

/// The honesty control, record level: bytes corrupted INSIDE the segment
/// (not the slot) must fail the per-record CRC at serve time —
/// `Error::Integrity`, never wrong bytes (§3.6 invariant 5). The cache
/// skips the whole-segment digest re-verify per lookup; this per-record
/// check is what keeps every served byte honest.
#[test]
fn a_torn_record_never_serves_bytes_even_with_the_cached_tip() {
    let mut engine = MemoryStore::new();
    let keys = committed_store(&mut engine, 8, 512);
    engine
        .get(&keys[3])
        .expect("the record serves before the tear");

    engine.tear_record_payload(&keys[3]);
    let served = engine.get(&keys[3]);
    assert!(
        matches!(
            served,
            Err(smelt_cas::Error::Integrity | smelt_cas::Error::WrongBytes)
        ),
        "the corrupted payload is refused by the record CRC: {served:?}"
    );
}

/// The engine fix, part 2 (RED before it): a flush whose engine holds
/// nothing staged since its last persist is a NO-OP — no whole-file
/// re-read, no rewrite. The BEFORE row's `generation_commit` stage
/// (8.6 s) paid the commit's own whole-file write and then a flush that
/// re-read the file twice (tip parse + equality compare, 1.36 GB at
/// CORPUS-50) to conclude "already persisted". Writing nothing never
/// erases a concurrent writer's records — the merge still runs on every
/// real commit (§2.2.1).
#[test]
fn a_flush_without_staged_records_never_rereads_or_rewrites() {
    let path = scratch("flush-noop");
    let mut store = FileStore::create(&path).expect("the store creates");
    let _keys = committed_store(&mut store, 6, 1024);

    let _ = stats::snapshot(); // reset
    store.flush().expect("the flush answers");

    let rows = stats::snapshot();
    let tip_bytes = rows
        .iter()
        .find(|row| row.phase == "store_tip_read")
        .map_or(0, |row| row.bytes);
    let persists = rows
        .iter()
        .find(|row| row.phase == "store_persist")
        .map_or(0, |row| row.count);
    assert_eq!(tip_bytes, 0, "the no-op flush never re-reads the file");
    assert_eq!(persists, 0, "the no-op flush never rewrites the file");

    // A commit turns the staged record into a real persist (the flush
    // persists the committed arena; staging alone never reaches it).
    let bytes = b"a genuinely new record".to_vec();
    store
        .insert(Key::of(&bytes), Tag::Blob.pack(false), &bytes)
        .expect("the record stages");
    store.commit().expect("the commit persists");
    store.flush().expect("the flush answers");
    let rows = stats::snapshot();
    let persists = rows
        .iter()
        .find(|row| row.phase == "store_persist")
        .map_or(0, |row| row.count);
    assert_eq!(persists, 1, "the committed record persists once");

    // And a fresh reader sees the record — the durability contract holds.
    let reader = FileStore::open(&path).expect("the file reopens");
    assert!(
        reader
            .get(&Key::of(&bytes))
            .expect("the reader probes")
            .is_some(),
        "the record survives the no-op flush path"
    );
    let _ = std::fs::remove_file(&path);
}

/// The engine fix, part 3 (RED before it): a commit with zero newly
/// staged records flips no slot and builds no segment — the warm cycle's
/// post-ingest arena commit staged only records the tip already carried
/// (the ingest's `contains` guard skips identical sources), yet the
/// BEFORE row's `store_commit` built five cumulative segments (317 MB
/// serialized, five slot flips) for one rebuilt unit. The generation is
/// the commit counter — a no-change commit must not bump it.
#[test]
fn a_commit_without_new_records_bumps_no_segment() {
    let mut engine = MemoryStore::new();
    let keys = committed_store(&mut engine, 4, 256);
    let generation = engine.generation();

    let _ = stats::snapshot(); // reset
    // Re-stage exactly what the tip already carries: the warm re-ingest
    // shape (same bytes, same keys — the contains guard above the engine).
    for key in &keys {
        let (tag, bytes) = engine
            .get(key)
            .expect("the record serves")
            .unwrap_or((0, Vec::new()));
        engine
            .insert(*key, tag, &bytes)
            .expect("the re-stage answers");
    }
    let bumped = engine.commit().expect("the commit answers");
    let rows = stats::snapshot();
    let commits = rows
        .iter()
        .find(|row| row.phase == "store_commit")
        .map_or(0, |row| row.count);
    let builds = rows
        .iter()
        .find(|row| row.phase == "segment_build")
        .map_or(0, |row| row.count);
    assert_eq!(commits, 0, "the no-change commit builds no segment");
    assert_eq!(builds, 0, "the no-change commit serializes nothing");
    assert_eq!(bumped, generation, "the generation does not move");

    // A genuinely new record still commits.
    let bytes = b"the one changed record".to_vec();
    engine
        .insert(Key::of(&bytes), Tag::Blob.pack(false), &bytes)
        .expect("the record stages");
    let bumped = engine.commit().expect("the commit answers");
    assert_eq!(bumped, generation + 1, "the real commit bumps once");
}

/// The mapped backend rides the same engine, so the same rules hold over
/// the §1.3 mapping: the cached tip serves the mapping's committed
/// segment, a commit with no staged records appends nothing (the file
/// does not grow), and a staged record extends it.
#[test]
fn the_mapped_store_commits_nothing_when_nothing_changed() {
    let path = scratch("mapped-noop");
    let _ = std::fs::remove_file(&path);
    let mut store = MappedStore::create(&path).expect("the mapping creates");
    let keys = committed_store(&mut store, 4, 256);
    let before_len = std::fs::metadata(&path).expect("the file stats").len();

    let _ = stats::snapshot(); // reset
    for key in &keys {
        let (tag, bytes) = store
            .get(key)
            .expect("the record serves")
            .unwrap_or((0, Vec::new()));
        store
            .insert(*key, tag, &bytes)
            .expect("the re-stage answers");
    }
    store.commit().expect("the commit answers");
    let rows = stats::snapshot();
    let builds = rows
        .iter()
        .find(|row| row.phase == "segment_build")
        .map_or(0, |row| row.count);
    assert_eq!(builds, 0, "the mapped no-change commit builds no segment");
    let after_len = std::fs::metadata(&path).expect("the file stats").len();
    assert_eq!(
        before_len, after_len,
        "the mapping does not grow on a no-change commit"
    );
    let _ = std::fs::remove_file(&path);
}

/// The engine type the tests drive directly (the `MemoryStore` shape
/// keeps the trait surface honest for part 3's re-stage helper).
#[test]
fn the_memory_store_shares_the_commit_rules() {
    let mut store = MemoryStore::new();
    let _keys = committed_store(&mut store, 4, 256);
    let generation = store.generation();
    let _ = stats::snapshot(); // reset
    let bumped = store.commit().expect("the empty commit answers");
    let rows = stats::snapshot();
    let builds = rows
        .iter()
        .find(|row| row.phase == "segment_build")
        .map_or(0, |row| row.count);
    assert_eq!(builds, 0, "an empty commit builds no segment");
    assert_eq!(bumped, generation, "an empty commit does not bump");
}
