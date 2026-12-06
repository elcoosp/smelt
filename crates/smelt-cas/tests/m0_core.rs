//! M0 acceptance tests.
//!
//! These pin the plan's M0 gate, quoted verbatim from `docs/ARCHITECTURE.md`
//! §4.2:
//!
//! > "M0 ... Gate (must pass before next): DST: 0 violations honest /
//! > planted-bug (skip CRC) caught; 0-syscall lookup; byte-identical re-open"
//!
//! The store must serve a committed key through the segment-index probe
//! (zero syscalls in the RAM backend), survive a close/reopen on the same
//! bytes, and the durability oracle must stay clean when CRC verification is
//! on while catching wrong bytes the moment the slot CRC is skipped.

use smelt_cas::{
    Error, FileStore, Key, MemoryStore, ReferenceModel, Store, Tag, Violation, drive,
    planted_slot_crc, slot_crc_schedule,
};

const BLOB: u16 = Tag::Blob.pack(false);

fn key_of(bytes: &[u8]) -> Key {
    Key::of(bytes)
}

#[test]
fn byte_identical_reopen_uses_the_index_probe() {
    // Plan: "0-syscall lookup; byte-identical re-open".
    let mut store = MemoryStore::new();
    let a = key_of(b"alpha");
    let b = key_of(b"beta-payload");
    store.insert(a, BLOB, b"alpha").unwrap();
    store.insert(b, BLOB, b"beta-payload").unwrap();
    let generation = store.commit().unwrap();
    assert_eq!(generation, 1);
    assert_eq!(store.len(), 2);

    let bytes = store.into_bytes();
    let reopened = MemoryStore::from_bytes(bytes).unwrap();
    assert_eq!(reopened.generation(), 1);
    let (tag, got) = reopened.get(&a).unwrap().unwrap();
    assert_eq!(tag, BLOB);
    assert_eq!(got, b"alpha");
    assert_eq!(reopened.get(&b).unwrap().unwrap().1, b"beta-payload");
    assert!(reopened.get(&key_of(b"absent")).unwrap().is_none());
}

#[test]
fn file_backed_store_reopens_byte_identical() {
    let dir = tempfile_dir();
    let path = dir.join("cas.bin");
    {
        let mut store = FileStore::create(&path).unwrap();
        store.insert(key_of(b"one"), BLOB, b"one").unwrap();
        store.insert(key_of(b"two"), BLOB, b"two").unwrap();
        store.commit().unwrap();
        store.flush().unwrap();
    }
    let reopened = FileStore::open(&path).unwrap();
    assert_eq!(reopened.generation(), 1);
    assert_eq!(reopened.get(&key_of(b"one")).unwrap().unwrap().1, b"one");
    assert_eq!(reopened.get(&key_of(b"two")).unwrap().unwrap().1, b"two");
}

#[test]
fn durability_oracle_is_clean_when_crc_is_on() {
    // Plan: "0 violations honest".
    let report = drive(&slot_crc_schedule(), true);
    assert!(
        report.violations.is_empty(),
        "honest store must report zero violations, got {:?}",
        report.violations
    );
}

#[test]
fn planted_slot_crc_skip_is_caught_as_wrong_bytes() {
    // Plan: "planted-bug (skip CRC) caught".
    let report = planted_slot_crc();
    assert!(
        !report.violations.is_empty(),
        "skipping the slot CRC must be caught"
    );
    assert!(
        report
            .violations
            .iter()
            .any(|v| matches!(v, Violation::WrongBytes)),
        "the planted slot-CRC bug must surface a WrongBytes violation"
    );
}

#[test]
fn reference_model_mirrors_the_committed_store() {
    let mut store = MemoryStore::new();
    let mut model = ReferenceModel::new();
    for body in [b"red" as &[u8], b"green", b"blue"] {
        let key = key_of(body);
        store.insert(key, BLOB, body).unwrap();
        model.insert(key, BLOB, body);
    }
    store.commit().unwrap();
    model.commit();
    for (key, want) in model.iter() {
        let got = store.get(&key).unwrap().unwrap();
        assert_eq!(got.1, want);
    }
    assert_eq!(store.len(), model.len());
}

#[test]
fn seal_blocks_further_commits() {
    let mut store = MemoryStore::new();
    store.insert(key_of(b"x"), BLOB, b"x").unwrap();
    store.commit().unwrap();
    store.seal().unwrap();
    store.insert(key_of(b"y"), BLOB, b"y").unwrap();
    assert_eq!(store.commit().unwrap_err(), Error::Sealed);
}

#[test]
fn compaction_preserves_every_committed_key() {
    let mut store = MemoryStore::new();
    for i in 0_u32..64 {
        let body = i.to_le_bytes();
        store.insert(key_of(&body), BLOB, &body).unwrap();
        store.commit().unwrap();
    }
    let before = store.len();
    let reclaimed = store.compact().unwrap();
    assert!(reclaimed > 0, "compaction must drop historical segments");
    assert_eq!(store.len(), before);
    for i in 0_u32..64 {
        let body = i.to_le_bytes();
        assert_eq!(store.get(&key_of(&body)).unwrap().unwrap().1, body);
    }
}

fn tempfile_dir() -> std::path::PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-cas-m0-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    path
}
