//! M2 `-Zincremental` on memfd acceptance tests.
//!
//! These pin the plan's §2.3.5 "`-Zincremental` on memfd" spec, quoted
//! verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "rustc's red-green dep-graph [[72]] lives on a `memfd` (RAM), not
//! >  disk. Source comes from the `FileLoader`; metadata from the
//! >  `MetadataLoader`. Session warm (resident process)."
//!
//! The first test pins that acceptance criterion: the session image is a
//! record of the store arena ([`Tag::Incremental`]), so it lives where the
//! one mapping lives — RAM — and a session image whose bytes exist nowhere
//! on this machine still serves. The remaining tests pin the red-green
//! contract the dep-graph gives the store: a session serves warm while
//! every input it recorded (the [`FileLoader`](smelt_cas::FileLoader)
//! source keys and the [`MetadataLoader`](smelt_cas::MetadataLoader)
//! dependency keys) is still committed, and a session whose inputs left
//! the committed generation is never served — the red side is absence,
//! never stale bytes (§3.6 invariant 5). The §3.7 planted-bug controls
//! prove the oracle has teeth: a served stale session
//! ([`IncrViolation::StaleSession`]) and a lost warm session
//! ([`IncrViolation::SessionLost`]) must both be caught.

use std::collections::BTreeSet;

use smelt_cas::{
    CasFileLoader, CasIncrSession, CasMetadataLoader, Error, FileLoader, Group, IncrReport,
    IncrViolation, Key, MemoryStore, MetadataLoader, ReadList, SessionRecord, Store, Tag, Target,
    drive_incremental, explain, incr_key, incremental_schedule, planted_session_lost,
    planted_stale_session,
};

/// A session image whose exact bytes exist nowhere on this machine — if
/// the session touched the filesystem it could not serve them.
const IMAGE: &[u8] = b"SMDS\x00\x01dep-graph\x00nodes\x00edges\x00\x02";
const CORE_V1: &[u8] = b"SMRM\x00\x01core-vtables\x00\x02\x00\x00\x00\x7f";
const CORE_V2: &[u8] = b"SMRM\x00\x01core-vtables\x00\x03\x00\x00\x00\x7f";
const SOURCE: &str = "pub fn ignite() -> u32 { 314_159 }\n";

fn record() -> SessionRecord {
    SessionRecord {
        image: IMAGE.to_vec(),
        sources: vec![Key::of(SOURCE.as_bytes())],
        metadata: vec![Key::of(CORE_V1)],
    }
}

/// Stage the record's input keys into `session`'s arena: the source bytes
/// the `FileLoader` would ingest and the metadata bytes the `MetadataLoader`
/// would ingest, so the registered session has committed inputs to be
/// valid against.
fn stage_inputs(session: &mut CasIncrSession<MemoryStore>) {
    session
        .store_mut()
        .insert(
            Key::of(SOURCE.as_bytes()),
            Tag::Blob.pack(false),
            SOURCE.as_bytes(),
        )
        .unwrap();
    session
        .store_mut()
        .insert(Key::of(CORE_V1), Tag::Metadata.pack(false), CORE_V1)
        .unwrap();
}

#[test]
fn a_session_image_lives_in_the_arena_never_disk() {
    // Plan §2.3.5: "rustc's red-green dep-graph lives on a memfd (RAM),
    // not disk." The session is a store record under Tag::Incremental, so
    // the two-slot commit, segment checksums, and GC cover it like any
    // other record — and it serves only what the arena committed.
    let mut session = CasIncrSession::new(MemoryStore::new());
    stage_inputs(&mut session);
    let key = session.register(7, 1, &record()).unwrap();
    assert_eq!(
        session.serve(7, 1).unwrap_err(),
        Error::NotFound,
        "a staged record is not committed yet"
    );
    session.commit().unwrap();
    assert_eq!(
        session.serve(7, 1).unwrap().as_ref(),
        IMAGE,
        "the served image is the registered arena bytes, byte-identical"
    );
    // The record really carries the plan's incremental tag.
    let (tag, bytes) = session.store().get(&key).unwrap().unwrap();
    assert_eq!(tag, Tag::Incremental.pack(false));
    assert_eq!(SessionRecord::decode(&bytes).unwrap().image, IMAGE.to_vec());
}

#[test]
fn a_warm_session_serves_while_its_inputs_are_still_committed() {
    // "Session warm (resident process)": the re-opened session serves
    // while the source keys the FileLoader ingested and the metadata keys
    // the MetadataLoader ingested are all still part of the committed
    // generation.
    let mut session = CasIncrSession::new(MemoryStore::new());
    stage_inputs(&mut session);
    session.register(0, 1, &record()).unwrap();
    session.commit().unwrap();
    assert_eq!(session.serve(0, 1).unwrap().as_ref(), IMAGE);
    // An unknown unit or generation is absence, not a guess.
    assert_eq!(session.serve(1, 1).unwrap_err(), Error::NotFound);
    assert_eq!(session.serve(0, 2).unwrap_err(), Error::NotFound);
}

#[test]
fn a_session_whose_inputs_left_the_generation_is_never_served() {
    // The red side of red-green: the dependency recompiled (new metadata
    // bytes, new key) and GC retired the old record (§1.4 build step 6).
    // A session still keyed on the old digest is stale: it must read as
    // absent — never as the image it once guarded.
    let mut store = MemoryStore::new();
    let source_key = Key::of(SOURCE.as_bytes());
    store
        .insert(source_key, Tag::Blob.pack(false), SOURCE.as_bytes())
        .unwrap();
    let meta_v1 = Key::of(CORE_V1);
    store
        .insert(meta_v1, Tag::Metadata.pack(false), CORE_V1)
        .unwrap();
    let mut session = CasIncrSession::new(store);
    session.register(0, 1, &record()).unwrap();
    session.commit().unwrap();
    assert_eq!(session.serve(0, 1).unwrap().as_ref(), IMAGE);

    // The dep recompiles: new metadata bytes under a new content key, then
    // the coordinator's async GC (§1.4 build step 6) retires the old one.
    let meta_v2 = Key::of(CORE_V2);
    session
        .store_mut()
        .insert(meta_v2, Tag::Metadata.pack(false), CORE_V2)
        .unwrap();
    session.commit().unwrap();
    let keep: BTreeSet<_> = [source_key, meta_v2, incr_key(0, 1)].into_iter().collect();
    session.store_mut().collect(&keep).unwrap();
    assert_eq!(
        session.serve(0, 1).unwrap_err(),
        Error::NotFound,
        "the session's metadata input is gone: the session is stale"
    );
    assert_ne!(meta_v1, meta_v2, "new metadata bytes, new content key");
}

#[test]
fn serving_a_session_records_its_inputs_in_the_read_list() {
    // §3.6 invariant 1 + §1.4 `smelt why`: a warm serve records the
    // session's inputs — sources under `source`, dependency metadata under
    // `deps` — so `explain` can name the group that forces a rerun.
    let mut session = CasIncrSession::new(MemoryStore::new());
    stage_inputs(&mut session);
    session.register(0, 1, &record()).unwrap();
    session.commit().unwrap();
    session.serve(0, 1).unwrap();

    let reads = session.read_list();
    assert_eq!(reads.group(Group::Source).len(), 1);
    assert_eq!(reads.group(Group::Deps).len(), 1);
    // A re-serve folds: the read-list is a set of digests, not a log.
    session.serve(0, 1).unwrap();
    assert_eq!(session.read_list().group(Group::Source).len(), 1);

    let prior = ReadList::new();
    let report = explain(&prior, &reads);
    assert_eq!(report.changed(), vec![Group::Source, Group::Deps]);
}

#[test]
fn a_session_record_round_trips_through_its_wire_format() {
    // The record is the stable stand-in for the memfd-resident dep-graph:
    // encode → decode is byte-identity, and a torn or foreign record is an
    // error, never silent bytes (§3.6 invariant 5).
    let encoded = record().encode().unwrap();
    assert_eq!(SessionRecord::decode(&encoded).unwrap(), record());
    assert_eq!(
        SessionRecord::decode(&encoded[..encoded.len() - 1]).unwrap_err(),
        Error::Truncated
    );
    let mut foreign = encoded.clone();
    foreign[0] = b'X';
    assert_eq!(
        SessionRecord::decode(&foreign).unwrap_err(),
        Error::Integrity
    );
}

#[test]
fn the_oracle_catches_a_served_stale_session_and_a_lost_warm_one() {
    // §3.7: every invariant carries a planted-bug control. The honest run
    // is clean; each planted lever must be caught, else the test lacks
    // teeth.
    let (units, recompile) = incremental_schedule();
    let honest: IncrReport = drive_incremental(units, recompile, false, false);
    assert!(honest.violations.is_empty(), "honest run: no violations");
    assert_eq!(honest.warm, vec![0, 2], "units 0 and 2 serve warm");
    assert_eq!(honest.stale, vec![1], "unit 1's dependency recompiled");

    let stale: IncrReport = planted_stale_session();
    assert!(stale.violations.contains(&IncrViolation::StaleSession));

    let lost: IncrReport = planted_session_lost();
    assert!(lost.violations.contains(&IncrViolation::SessionLost));
    assert!(
        !lost.warm.contains(&0) && !lost.warm.contains(&2),
        "the reuse lever off refuses every warm session"
    );
}

#[test]
fn the_session_seam_composes_with_the_loader_seams_it_consumes() {
    // §2.3.5: "Source comes from the FileLoader; metadata from the
    // MetadataLoader." The keys the loaders' read-lists record are exactly
    // the inputs a session registers — one digest set, no re-hashing.
    let mut loader = CasFileLoader::new(MemoryStore::new());
    loader
        .ingest_source("src/ignite.rs", SOURCE.as_bytes())
        .unwrap();
    loader.commit().unwrap();
    loader.read_file("src/ignite.rs".as_ref()).unwrap();

    let mut metadata = CasMetadataLoader::new(MemoryStore::new());
    metadata
        .ingest_metadata(Target::LinuxX86_64, "deps/libcore.rmeta", CORE_V1)
        .unwrap();
    metadata.commit().unwrap();
    metadata
        .get_rlib_metadata(&Target::LinuxX86_64, "deps/libcore.rmeta".as_ref())
        .unwrap();

    let session_record = SessionRecord {
        image: IMAGE.to_vec(),
        sources: loader.read_list().group(Group::Source).to_vec(),
        metadata: metadata.read_list().group(Group::Deps).to_vec(),
    };
    assert_eq!(session_record.sources.len(), 1);
    assert_eq!(session_record.metadata.len(), 1);
    assert_eq!(
        SessionRecord::decode(&session_record.encode().unwrap()).unwrap(),
        session_record
    );
}
