//! M5 remote CAS acceptance tests.
//!
//! These pin the plan's remote CAS deliverable, quoted verbatim from
//! `docs/ARCHITECTURE.md` §2.2.5 and §4.2:
//!
//! > "Signed statement verified **before** a byte is fetched; index served by
//! >  range (one ~64 KiB read per lookup in a 1M-key shard). **Trust by
//! >  sampled recompute:** a sampled share of remote hits is recomputed
//! >  locally and compared. Machine-path scan before publish
//! >  (`PutError::Machine`)."
//!
//! > "M5 ... Gate (must pass before next): only affected tests rerun; remote
//! >  hit verified by recompute"

use smelt_cas::{
    Error, IndexEntry, Key, MachineScan, MemoryStore, Recompute, RemoteViolation, ShardBuilder,
    SigningKey, Statement, Store, Tag, crc32c, drive_remote, open_statement, pack_place,
    planted_remote_recompute, planted_remote_signature, remote_forge_schedule, remote_schedule,
    unpack_place,
};

const SHARD_MAGIC: &[u8; 4] = b"SMRD";

fn signing_key() -> SigningKey {
    let mut raw = [0_u8; 32];
    raw[..6].copy_from_slice(b"pubkey");
    SigningKey::from_bytes(raw)
}

fn machine_root() -> MachineScan {
    MachineScan::with_denied(vec![b"/machine/alice".to_vec()])
}

fn entry_crc(key: &Key, tag: u16, payload: &[u8]) -> u32 {
    let mut covered = Vec::with_capacity(32 + 2 + payload.len());
    covered.extend_from_slice(key.as_bytes());
    covered.extend_from_slice(&tag.to_le_bytes());
    covered.extend_from_slice(payload);
    crc32c(&covered)
}

fn shard_header(count: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(SHARD_MAGIC);
    out.extend_from_slice(&1_u32.to_le_bytes());
    out.extend_from_slice(&u32::try_from(count).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out
}

#[test]
fn the_statement_is_verified_before_any_payload_is_read() {
    // Plan §2.2.5: "Signed statement verified before a byte is fetched".
    // A byte flipped anywhere in the signed body — an index entry or the
    // signature itself — must be refused at open, before the client can even
    // address a payload range. There is no API that fetches from a statement
    // that did not verify: `VerifiedStatement` is only produced by
    // `open_statement`.
    let key = signing_key();
    let mut builder = ShardBuilder::new(machine_root());
    let alpha = Key::of(b"alpha");
    builder
        .push(alpha, Tag::Blob.pack(false), b"alpha")
        .unwrap();
    let (statement, _shard) = builder.finish(&key).unwrap();
    let wire = statement.encode();

    let verified = open_statement(&wire, &key).unwrap();
    assert!(verified.contains(&alpha));
    assert_eq!(verified.len(), 1);

    // Corrupt one index-entry byte (the CRC field), then the signature.
    for at in [12 + 44, wire.len() - 1] {
        let mut forged = wire.clone();
        forged[at] ^= 0xFF;
        let error = open_statement(&forged, &key).unwrap_err();
        assert_eq!(error, Error::Signature, "byte {at} must refuse at open");
    }

    // A different signing key never verifies the publisher's statement.
    let mut stranger = [0_u8; 32];
    stranger[..6].copy_from_slice(b"strang");
    let error = open_statement(&wire, &SigningKey::from_bytes(stranger)).unwrap_err();
    assert_eq!(error, Error::Signature);
}

#[test]
fn a_remote_hit_is_verified_by_sampled_recompute() {
    // Plan §4.2 M5 gate: "remote hit verified by recompute". A self-consistent
    // lying publisher — statement signed over a payload that does not hash to
    // its key — is refused exactly when the hit is sampled.
    let key = signing_key();
    let alpha = Key::of(b"alpha");
    let lying = b"alpha-LYING";
    let tag = Tag::Blob.pack(false);

    // Hand-build the lying shard: the statement's signature is valid, the
    // payload is not the content its key names.
    let entry = IndexEntry {
        key: *alpha.as_bytes(),
        place: pack_place(16, tag).unwrap(),
        len: u32::try_from(lying.len()).unwrap(),
        crc: entry_crc(&alpha, tag, lying),
    };
    let mut statement = Statement::build(vec![entry]).unwrap();
    statement.sign(&key);
    let mut shard = shard_header(1);
    shard.extend_from_slice(lying);
    let verified = open_statement(&statement.encode(), &key).unwrap();

    let error = verified
        .fetch(&shard, &alpha, &Recompute::Always)
        .unwrap_err();
    assert_eq!(error, Error::Recompute);

    // `one_in = 1` samples every hit, `one_in = u32::MAX` samples this key
    // never (its prefix is not a multiple): the unsampled hit is trusted.
    let hit = verified
        .fetch(&shard, &alpha, &Recompute::Sampled { one_in: u32::MAX })
        .unwrap()
        .expect("the key is in the verified statement");
    assert!(!hit.recomputed);
    assert_eq!(hit.bytes, lying);

    let hit = verified
        .fetch(&shard, &alpha, &Recompute::Sampled { one_in: 1 })
        .unwrap_err();
    assert_eq!(hit, Error::Recompute);
}

#[test]
fn sampled_recompute_selects_deterministically() {
    // Trust by sampled recompute: the same key always reaches the same
    // decision, half of a uniform set is sampled at one_in = 2, and a miss is
    // served without recompute work.
    let key = signing_key();
    let mut builder = ShardBuilder::new(machine_root());
    let mut keys = Vec::new();
    for i in 0..64_u32 {
        let body = format!("record-{i}").into_bytes();
        let record_key = Key::of(&body);
        builder
            .push(record_key, Tag::Blob.pack(false), &body)
            .unwrap();
        keys.push(record_key);
    }
    let (statement, shard) = builder.finish(&key).unwrap();
    let verified = open_statement(&statement.encode(), &key).unwrap();

    let mut sampled = 0;
    for record_key in &keys {
        let first = verified
            .fetch(&shard, record_key, &Recompute::Sampled { one_in: 2 })
            .unwrap()
            .expect("every published key is in the statement");
        let second = verified
            .fetch(&shard, record_key, &Recompute::Sampled { one_in: 2 })
            .unwrap()
            .expect("deterministic");
        assert_eq!(first.recomputed, second.recomputed, "stable per key");
        sampled += u64::from(first.recomputed);
    }
    // Uniform keys split the sample; the exact share is deterministic for a
    // fixed key set, so a band pins it without pinning luck.
    assert!(
        (20..=44).contains(&sampled),
        "one_in = 2 must split the set, got {sampled}/64"
    );

    let miss = verified
        .fetch(&shard, &Key::of(b"absent"), &Recompute::Always)
        .unwrap();
    assert!(miss.is_none());
}

#[test]
fn the_machine_path_scan_blocks_publish() {
    // Plan §2.2.5: "Machine-path scan before publish (`PutError::Machine`)".
    let mut builder = ShardBuilder::new(machine_root());
    let leak = b"/machine/alice/build/out.o";
    let error = builder
        .push(Key::of(leak), Tag::Blob.pack(false), leak)
        .unwrap_err();
    assert_eq!(error, Error::Machine);

    // A scan with no denied roots publishes the same bytes.
    let mut open_scan = ShardBuilder::new(MachineScan::with_denied(Vec::new()));
    open_scan
        .push(Key::of(leak), Tag::Blob.pack(false), leak)
        .unwrap();

    // The publish itself must fail closed: finish without the pushed record.
    let (statement, _shard) = builder.finish(&signing_key()).unwrap();
    assert_eq!(statement.len(), 0);
}

#[test]
fn fetched_bytes_match_the_publishing_store() {
    // The remote shard and the local store agree byte for byte; a payload
    // flipped in transit is refused by the record checksum.
    let key = signing_key();
    let mut builder = ShardBuilder::new(machine_root());
    let mut store = MemoryStore::new();
    for name in ["alpha", "bravo", "charlie"] {
        let body = format!("{name}-payload").into_bytes();
        let record_key = Key::of(&body);
        builder
            .push(record_key, Tag::Blob.pack(false), &body)
            .unwrap();
        store
            .insert(record_key, Tag::Blob.pack(false), &body)
            .unwrap();
    }
    store.commit().unwrap();
    let (statement, shard) = builder.finish(&key).unwrap();
    let verified = open_statement(&statement.encode(), &key).unwrap();

    for name in ["alpha", "bravo", "charlie"] {
        let body = format!("{name}-payload").into_bytes();
        let record_key = Key::of(&body);
        let hit = verified
            .fetch(&shard, &record_key, &Recompute::Always)
            .unwrap()
            .expect("published");
        assert!(hit.recomputed);
        let (_, stored) = store.get(&record_key).unwrap().expect("committed");
        assert_eq!(hit.bytes, stored);
    }

    // Transport tamper: flip a payload byte of the record the statement
    // actually points at; the checksum refuses it.
    let body = b"alpha-payload".to_vec();
    let flipped = Key::of(&body);
    let entry = verified
        .entries()
        .iter()
        .find(|entry| entry.key == *flipped.as_bytes())
        .expect("published key is in the statement");
    let (offset, _) = unpack_place(entry.place);
    let at = usize::try_from(offset).unwrap_or(0) + 3;
    let mut corrupted = shard.clone();
    corrupted[at] ^= 0xFF;
    let error = verified
        .fetch(&corrupted, &flipped, &Recompute::Never)
        .unwrap_err();
    assert_eq!(error, Error::Integrity);
}

#[test]
fn the_statement_encoding_is_deterministic() {
    let key = signing_key();
    let mut builder = ShardBuilder::new(machine_root());
    builder
        .push(Key::of(b"bravo"), Tag::Blob.pack(false), b"bravo")
        .unwrap();
    builder
        .push(Key::of(b"alpha"), Tag::Blob.pack(false), b"alpha")
        .unwrap();
    let (statement, _shard) = builder.finish(&key).unwrap();
    // The builder sorts: the statement is key-ordered no matter the push order.
    let entries = statement.entries();
    assert!(entries[0].key < entries[1].key);
    let reopened = Statement::decode(&statement.encode()).unwrap();
    assert_eq!(reopened.encode(), statement.encode());
    assert_eq!(statement.encode(), statement.encode());

    // Decode validates the frame without verifying the signature.
    let mut truncated = statement.encode();
    truncated.truncate(truncated.len() - 8);
    assert_eq!(Statement::decode(&truncated).unwrap_err(), Error::Truncated);
    let mut magic = statement.encode();
    magic[0] = 0;
    assert_eq!(Statement::decode(&magic).unwrap_err(), Error::BadMagic);
}

#[test]
fn the_durability_oracle_runs_honest_and_catches_both_planted_bugs() {
    // Plan §3.7: every invariant carries a planted-bug control beside it.
    // Honest: zero violations. Skipping the sampled recompute must let the
    // lying publisher serve wrong bytes; skipping the statement verification
    // must accept a forged statement at open.
    let honest = drive_remote(&remote_forge_schedule(), true, true);
    assert_eq!(
        honest.violations,
        Vec::new(),
        "honest run: {:?}",
        honest.violations
    );

    let recompute_bug = planted_remote_recompute();
    assert!(
        recompute_bug
            .violations
            .contains(&RemoteViolation::WrongBytes)
    );

    let signature_bug = planted_remote_signature();
    assert!(
        signature_bug
            .violations
            .contains(&RemoteViolation::UnsignedFetch)
    );
    let schedule_only = drive_remote(&remote_schedule(), true, true);
    assert_eq!(schedule_only.violations, Vec::new());
}
