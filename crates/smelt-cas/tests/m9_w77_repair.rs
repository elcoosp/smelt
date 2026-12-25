//! W77: repair of a damaged `FileStore` arena in `smelt-cas`.
//!
//! `repair_store` trims a torn tail using the engine's own rollback and
//! resets a head slot whose CRC fails to the surviving slot (or an empty
//! head). Record damage is reported, never silently dropped. These tests
//! pin the four load-bearing cases:
//!
//! * a clean store refuses repair and stays byte-identical;
//! * a store with a torn tail is repaired and its records open again;
//! * a corrupted active head slot falls back to the surviving generation;
//! * a corrupted record stays in the file and is reported as a finding.

use std::path::{Path, PathBuf};

use smelt_cas::{
    Error, FileStore, Key, SLOT0_OFF, Store, Tag, VerifyKind, repair_store, verify_store,
};

const BLOB: u16 = Tag::Blob.pack(false);

fn scratch(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "smelt-cas-m9-w77-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
    ));
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_dir_all(path);
}

fn committed_store(path: &Path, payloads: &[&[u8]]) {
    let mut store = FileStore::create(path).expect("the store creates");
    for payload in payloads {
        store
            .insert(Key::of(payload), BLOB, payload)
            .expect("the blob inserts");
    }
    store.commit().expect("the records commit");
}

fn payload_of(byte: u8, len: usize) -> Vec<u8> {
    vec![byte; len]
}

#[test]
fn a_clean_store_refuses_repair_and_stays_byte_identical() {
    let path = scratch("clean");
    committed_store(&path, &[&payload_of(b'a', 256), &payload_of(b'b', 512)]);
    let before = std::fs::read(&path).expect("the clean store reads");

    let result = repair_store(&path);
    assert!(
        matches!(result, Err(Error::Clean)),
        "a clean store must refuse repair: {result:?}"
    );
    assert_eq!(
        std::fs::read(&path).expect("the clean store rereads"),
        before,
        "refusing repair must not touch a clean store"
    );
    cleanup(&path);
}

#[test]
fn a_torn_tail_is_trimmed_and_committed_records_open_again() {
    let path = scratch("torn-tail");
    let first = payload_of(b'x', 400);
    let second = payload_of(b'y', 600);
    committed_store(&path, &[&first, &second]);
    let clean = std::fs::read(&path).expect("the store reads");

    let mut torn = clean.clone();
    torn.extend_from_slice(&[0xAB; 20]);
    std::fs::write(&path, &torn).expect("the torn store writes");
    assert!(
        verify_store(&path)
            .expect("the torn store walks")
            .findings
            .iter()
            .any(|finding| finding.kind == VerifyKind::TornTail),
        "the appended bytes are a torn tail"
    );

    let report = repair_store(&path).expect("the torn store repairs");
    assert_eq!(report.trimmed_bytes, 20, "the appended tail is trimmed");
    assert!(!report.head_reset, "the head slots were healthy");
    assert!(
        report.is_clean(),
        "no damage remains after trimming: {:?}",
        report.findings
    );
    assert_eq!(
        std::fs::read(&path).expect("the repaired store reads"),
        clean,
        "the repaired file is the last walkable segment boundary"
    );

    let reopened = FileStore::open(&path).expect("the repaired store opens");
    assert_eq!(
        reopened.get(&Key::of(&first)).expect("lookup succeeds"),
        Some((BLOB, first)),
        "the first committed record is readable again"
    );
    assert_eq!(
        reopened.get(&Key::of(&second)).expect("lookup succeeds"),
        Some((BLOB, second)),
        "the second committed record is readable again"
    );
    assert!(
        verify_store(&path)
            .expect("the repaired store verifies")
            .is_clean(),
        "the repaired store verifies clean"
    );
    cleanup(&path);
}

#[test]
fn a_corrupted_head_slot_falls_back_to_the_surviving_slot() {
    let path = scratch("head-crc");
    let first = payload_of(b'p', 300);
    let second = payload_of(b'q', 700);
    let mut store = FileStore::create(&path).expect("the store creates");
    store
        .insert(Key::of(&first), BLOB, &first)
        .expect("the first blob inserts");
    store.commit().expect("the first record commits");
    store
        .insert(Key::of(&second), BLOB, &second)
        .expect("the second blob inserts");
    store.commit().expect("the second record commits");
    assert_eq!(store.generation(), 2, "two generations are committed");

    let bytes = std::fs::read(&path).expect("the store bytes read");
    let mut corrupted = bytes;
    corrupted[SLOT0_OFF + 60] ^= 0xFF;
    std::fs::write(&path, &corrupted).expect("the corrupted store writes");

    let report = repair_store(&path).expect("the store repairs");
    assert!(report.head_reset, "the corrupted slot was reset");
    assert_eq!(report.trimmed_bytes, 0, "no tail was trimmed");
    assert!(
        report.is_clean(),
        "the fallback head leaves no findings: {:?}",
        report.findings
    );
    assert!(
        verify_store(&path)
            .expect("the repaired store verifies")
            .is_clean(),
        "the repaired store verifies clean"
    );

    let reopened = FileStore::open(&path).expect("the repaired store opens");
    assert_eq!(
        reopened.generation(),
        1,
        "the surviving slot names the previous generation"
    );
    assert_eq!(
        reopened.get(&Key::of(&first)).expect("lookup succeeds"),
        Some((BLOB, first)),
        "the surviving generation still serves its record"
    );
    cleanup(&path);
}

#[test]
fn a_corrupted_record_is_reported_and_left_untouched() {
    let path = scratch("record-crc");
    let first = payload_of(b'r', 320);
    let second = payload_of(b's', 480);
    committed_store(&path, &[&first, &second]);

    let bytes = std::fs::read(&path).expect("the store reads");
    let start = bytes
        .windows(second.len())
        .position(|window| window == second.as_slice())
        .expect("the second payload lives in the arena");
    let mut corrupted = bytes;
    corrupted[start + 10] ^= 0xFF;
    std::fs::write(&path, &corrupted).expect("the corrupted store writes");

    let report = repair_store(&path).expect("the corrupted record is reported");
    assert_eq!(report.trimmed_bytes, 0, "no tail was trimmed");
    assert!(!report.head_reset, "the head slots were healthy");
    let offset = u64::try_from(start).expect("the offset fits");
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.kind == VerifyKind::RecordCrc && finding.offset == offset),
        "the record CRC finding names the payload offset: {:?}",
        report.findings
    );
    assert!(
        report.findings.iter().any(|finding| {
            finding.kind == VerifyKind::ContentAddress && finding.offset == offset
        }),
        "the content-address finding names the payload offset: {:?}",
        report.findings
    );
    assert_eq!(
        std::fs::read(&path).expect("the store rereads"),
        corrupted,
        "a record whose CRC fails is never dropped or rewritten"
    );
    cleanup(&path);
}
