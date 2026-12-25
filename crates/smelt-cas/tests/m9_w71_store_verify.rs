//! W71: read-only store integrity verification (fsck) in `smelt-cas`.
//!
//! `verify_store` walks a `FileStore` arena without mutating it and reports
//! every problem it finds — a bad head slot, a broken segment link, a
//! record CRC or content-address mismatch, or a torn tail — rather than
//! stopping at the first. These tests pin the four load-bearing cases:
//!
//! * a healthy store with committed records verifies clean;
//! * flipping one payload byte yields a finding naming that payload's offset;
//! * truncating the file mid-segment is a torn-tail finding, never a panic;
//! * corrupting the active head slot's CRC is a head finding.

use std::path::{Path, PathBuf};

use smelt_cas::{ARENA_OFF, FileStore, Key, SLOT1_OFF, Store, Tag, VerifyKind, verify_store};

const BLOB: u16 = Tag::Blob.pack(false);

fn scratch(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "smelt-cas-m9-w71-{name}-{}-{}",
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
fn a_healthy_store_verifies_clean() {
    let path = scratch("clean");
    let first = payload_of(b'a', 512);
    let second = payload_of(b'b', 700);
    let third = payload_of(b'c', 33);
    committed_store(&path, &[&first, &second, &third]);

    let report = verify_store(&path).expect("the store verifies");
    assert!(
        report.is_clean(),
        "a healthy store has no findings: {:?}",
        report.findings
    );
    assert_eq!(report.segments_walked, 1, "one committed segment is walked");
    assert_eq!(
        report.records_checked, 3,
        "every committed record is checked"
    );
    assert_eq!(report.generation, 1, "the active generation is reported");
    assert_eq!(report.head.expect("a head slot decodes").generation, 1);
    cleanup(&path);
}

#[test]
fn flipping_one_payload_byte_yields_a_finding_at_its_offset() {
    let path = scratch("payload-flip");
    let first = payload_of(b'x', 300);
    let second = payload_of(b'y', 450);
    committed_store(&path, &[&first, &second]);

    let bytes = std::fs::read(&path).expect("the store bytes read");
    let start = bytes
        .windows(second.len())
        .position(|window| window == second.as_slice())
        .expect("the second payload lives in the arena");
    let mut corrupted = bytes.clone();
    corrupted[start + 10] ^= 0xFF;
    std::fs::write(&path, &corrupted).expect("the corrupted store writes");

    let report = verify_store(&path).expect("the corrupted store still walks");
    assert!(!report.is_clean());
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.kind == VerifyKind::RecordCrc
                && finding.offset == u64::try_from(start).expect("the offset fits")),
        "the record CRC finding names the payload offset {start}: {:?}",
        report.findings
    );
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.kind == VerifyKind::ContentAddress
                && finding.offset == u64::try_from(start).expect("the offset fits")),
        "the content-address finding names the payload offset {start}: {:?}",
        report.findings
    );
    cleanup(&path);
}

#[test]
fn truncating_mid_segment_is_a_torn_tail_finding_without_a_panic() {
    let path = scratch("torn-tail");
    let payload = payload_of(b'z', 1024);
    committed_store(&path, &[&payload]);

    let bytes = std::fs::read(&path).expect("the store bytes read");
    assert!(bytes.len() > ARENA_OFF + 64, "the store carries a segment");
    let truncated = &bytes[..ARENA_OFF + 20];
    std::fs::write(&path, truncated).expect("the truncated store writes");

    let report = verify_store(&path).expect("the truncated store still walks");
    assert!(!report.is_clean());
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.kind == VerifyKind::TornTail
                && finding.offset == u64::try_from(ARENA_OFF).expect("the offset fits")),
        "a mid-segment truncation is a torn-tail finding at the segment start: {:?}",
        report.findings
    );
    assert_eq!(
        std::fs::read(&path).expect("the file rereads").len(),
        truncated.len(),
        "the walk never mutates the file"
    );
    cleanup(&path);
}

#[test]
fn corrupting_the_head_slot_crc_is_a_head_finding() {
    let path = scratch("head-crc");
    let payload = payload_of(b'h', 256);
    committed_store(&path, &[&payload]);

    let bytes = std::fs::read(&path).expect("the store bytes read");
    let mut corrupted = bytes.clone();
    corrupted[SLOT1_OFF + 60] ^= 0xFF;
    std::fs::write(&path, &corrupted).expect("the corrupted store writes");

    let report = verify_store(&path).expect("the corrupted store still walks");
    assert!(!report.is_clean());
    assert!(
        report
            .findings
            .iter()
            .any(|finding| finding.kind == VerifyKind::HeadCrc
                && finding.offset == u64::try_from(SLOT1_OFF).expect("the offset fits")),
        "the head CRC finding names the slot offset: {:?}",
        report.findings
    );
    cleanup(&path);
}
