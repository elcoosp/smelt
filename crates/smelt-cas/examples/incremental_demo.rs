//! `-Zincremental` on memfd demo: register a unit's dep-graph session into
//! the store arena, re-open it warm, then recompile the dependency, retire
//! the old record with GC, and watch the same session read as absent — the
//! red side that sends the front-end back to work.

use std::collections::BTreeSet;

use smelt_cas::{CasIncrSession, Error, Key, MemoryStore, SessionRecord, Store, Tag, incr_key};

const IMAGE: &[u8] = b"SMDS\x00\x01dep-graph\x00nodes\x00edges\x00\x02";
const SOURCE: &str = "pub fn ignite() -> u32 { 314_159 }\n";
const CORE_V1: &[u8] = b"SMRM\x00\x01core-vtables\x00\x02\x00\x00\x00\x7f";
const CORE_V2: &[u8] = b"SMRM\x00\x01core-vtables\x00\x03\x00\x00\x00\x7f";

fn main() {
    let mut session = CasIncrSession::new(MemoryStore::new());

    // The two input groups §2.3.5 names: sources from the FileLoader,
    // metadata from the MetadataLoader (their stand-ins here are the raw
    // records; the loaders' read-lists carry the same keys).
    let source_key = Key::of(SOURCE.as_bytes());
    session
        .store_mut()
        .insert(source_key, Tag::Blob.pack(false), SOURCE.as_bytes())
        .unwrap();
    let core_v1 = Key::of(CORE_V1);
    session
        .store_mut()
        .insert(core_v1, Tag::Metadata.pack(false), CORE_V1)
        .unwrap();

    // Generation 1: register the dep-graph session and commit it.
    let record = SessionRecord {
        image: IMAGE.to_vec(),
        sources: vec![source_key],
        metadata: vec![core_v1],
    };
    session.register(0, 1, &record).unwrap();
    session.commit().unwrap();
    let warm = session.serve(0, 1).unwrap();
    println!(
        "warm re-open served {}B byte-identical: {}",
        warm.len(),
        warm.as_ref() == IMAGE
    );

    // The dependency recompiles: new metadata bytes under a new content
    // key, commit, then the coordinator's async GC retires the old record
    // (§1.4 build step 6) while keeping the source and the session itself.
    let core_v2 = Key::of(CORE_V2);
    session
        .store_mut()
        .insert(core_v2, Tag::Metadata.pack(false), CORE_V2)
        .unwrap();
    session.commit().unwrap();
    let keep: BTreeSet<_> = [source_key, core_v2, incr_key(0, 1)].into_iter().collect();
    session.store_mut().collect(&keep).unwrap();

    // The same session now reads as absent: its metadata input is gone.
    let red = session.serve(0, 1).unwrap_err();
    println!(
        "after the dep recompiled and GC retired the old record: {red} \
         — the front-end re-runs, it never serves stale state"
    );
    assert_eq!(red, Error::NotFound);
}
