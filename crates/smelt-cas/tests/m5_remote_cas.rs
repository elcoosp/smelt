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
//!
//! The W28 order finishes the §2.2.5 statement format (D-06):
//!
//! > "**Statement (D-06, supersedes v1.0 silence):** `Statement =
//! >  ed25519_sig(server_key, BLAKE3(shard_digest ‖ index_range ‖ expiry_unix
//! >  ‖ server_id)) ‖ payload`; verification uses `ed25519-dalek` (new
//! >  workspace dep). The baseline cas core's keyed-BLAKE3 MAC is a
//! >  same-host integrity check, **not** the remote signature; W28 replaces
//! >  it at the remote seam."
//!
//! > "**W28 · Remote CAS: ed25519 statements + range index + sampled
//! >  recompute · L · deps: W04 · ...** Acceptance: `m5_remote.rs` — lying
//! >  server caught by recompute (INV-11 control); unsigned statement
//! >  refused before any byte fetch."

use smelt_cas::{
    EXPIRY_NONE, Error, IndexEntry, Key, MachineScan, MemoryStore, Recompute, RemoteViolation,
    ServerId, ShardBuilder, SigningKey, Statement, Store, Tag, VerifyKey, crc32c, drive_remote,
    open_statement, open_statement_at, pack_place, planted_remote_recompute,
    planted_remote_signature, remote_forge_schedule, remote_schedule, unpack_place,
};

const SHARD_MAGIC: &[u8; 4] = b"SMRD";

fn signing_key() -> SigningKey {
    let mut raw = [0_u8; 32];
    raw[..6].copy_from_slice(b"pubkey");
    SigningKey::from_bytes(raw)
}

/// The client half of `signing_key()`: the D-06 verify key the client opens
/// statements with, holding no private material.
fn client_key() -> VerifyKey {
    signing_key().verifying_key()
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
    // The D-06 statement's wire version: the shard header version must
    // match it for the fetch to serve.
    out.extend_from_slice(&2_u32.to_le_bytes());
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

    let verified = open_statement(&wire, &client_key()).unwrap();
    assert!(verified.contains(&alpha));
    assert_eq!(verified.len(), 1);

    // Corrupt one index-entry byte (the CRC field at entry+44), then the
    // signature.
    for at in [84 + 44, wire.len() - 1] {
        let mut forged = wire.clone();
        forged[at] ^= 0xFF;
        let error = open_statement(&forged, &client_key()).unwrap_err();
        assert_eq!(error, Error::Signature, "byte {at} must refuse at open");
    }

    // A stranger's public key never verifies the publisher's statement: the
    // signature is asymmetric, so holding a different key pair cannot forge.
    let mut stranger = [0_u8; 32];
    stranger[..6].copy_from_slice(b"strang");
    let error = open_statement(&wire, &VerifyKey::from_bytes(stranger)).unwrap_err();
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
    // payload is not the content its key names. The publisher stamps the
    // D-06 header fields itself — the signed index range covers the shard
    // it built, so only the recompute can catch the lie.
    let entry = IndexEntry {
        key: *alpha.as_bytes(),
        place: pack_place(16, tag).unwrap(),
        len: u32::try_from(lying.len()).unwrap(),
        crc: entry_crc(&alpha, tag, lying),
    };
    let mut shard = shard_header(1);
    shard.extend_from_slice(lying);
    let mut statement = Statement::build(vec![entry]).unwrap();
    statement.stamp(
        blake3_of(&shard),
        0,
        u64::try_from(shard.len()).unwrap(),
        ServerId::NONE,
        EXPIRY_NONE,
    );
    statement.sign(&key);
    let verified = open_statement(&statement.encode(), &client_key()).unwrap();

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
    let verified = open_statement(&statement.encode(), &client_key()).unwrap();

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
    let verified = open_statement(&statement.encode(), &client_key()).unwrap();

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

/// The D-06 server seed the W28 tests share.
fn server_key() -> SigningKey {
    SigningKey::from_bytes(*b"smelt remote w28 server seed 001")
}

#[test]
fn the_statement_verifies_under_the_publishers_public_key_only() {
    // Plan §2.2.5 (D-06): the statement is `ed25519_sig(server_key, …)`;
    // verification uses `ed25519-dalek`. The client holds only the public
    // key: a statement the server key never signed is refused at open,
    // before a byte of payload is addressed (INV-11, "unsigned statement
    // refused before any byte fetch").
    let server = server_key();
    let client = server.verifying_key();
    let mut builder = ShardBuilder::new(machine_root());
    let alpha = Key::of(b"alpha");
    builder
        .push(alpha, Tag::Blob.pack(false), b"alpha")
        .unwrap();
    let (statement, shard) = builder.finish(&server).unwrap();
    let wire = statement.encode();

    // The wire signature is the ed25519 64-byte form, not the retired
    // 32-byte MAC.
    assert!(wire.len() > 64, "the statement carries the signature");
    assert_eq!(statement.signature_len(), 64);

    let verified = open_statement(&wire, &client).unwrap();
    let hit = verified
        .fetch(&shard, &alpha, &Recompute::Always)
        .unwrap()
        .expect("the signed statement serves its record");
    assert_eq!(hit.bytes, b"alpha");

    // Flipping any wire byte after the entries — inside the signed body's
    // tail or the signature itself — is refused at open.
    for at in [wire.len() - 65, wire.len() - 1] {
        let mut forged = wire.clone();
        forged[at] ^= 0xFF;
        assert_eq!(
            open_statement(&forged, &client).unwrap_err(),
            Error::Signature,
            "byte {at} must refuse at open"
        );
    }

    // A stranger's verify key never accepts the publisher's statement.
    let stranger = VerifyKey::from_bytes(*b"stranger holds no signing seed!!");
    assert_eq!(
        open_statement(&wire, &stranger).unwrap_err(),
        Error::Signature
    );
}

#[test]
fn the_signature_binds_every_d06_header_field() {
    // Plan §2.2.5 (D-06): the signed digest covers "shard_digest ‖
    // index_range ‖ expiry_unix ‖ server_id". Every one of those fields is
    // load-bearing: re-stamping any of them on the wire flips the signature
    // and the statement is refused at open.
    let server = server_key();
    let client = server.verifying_key();
    let mut builder = ShardBuilder::new(machine_root());
    let alpha = Key::of(b"alpha");
    builder
        .push(alpha, Tag::Blob.pack(false), b"alpha")
        .unwrap();
    let (statement, shard) = builder
        .finish_for(
            &server,
            ServerId::from_bytes(*b"cas-server-00001"),
            1_800_000_000,
        )
        .unwrap();
    let wire = statement.encode();

    // The accessors report exactly what the publisher stamped.
    assert_eq!(statement.shard_digest(), blake3_of(&shard));
    assert_eq!(statement.index_range(), (0, shard.len() as u64));
    assert_eq!(statement.expiry_unix(), 1_800_000_000);
    assert_eq!(
        statement.server_id(),
        ServerId::from_bytes(*b"cas-server-00001")
    );

    // The header layout: magic(4) version(4) count(4) shard_digest(32)
    // index_base(8) index_len(8) expiry(8) server_id(16) = 84 bytes. One
    // flipped byte per signed field region is a signature refusal.
    for at in [
        12, // shard_digest[0]
        44, // index_base[0]
        52, // index_len[0]
        60, // expiry_unix[0]
        68, // server_id[0]
        84, // first index entry (the entries are signed too)
    ] {
        let mut forged = wire.clone();
        forged[at] ^= 0xFF;
        assert_eq!(
            open_statement(&forged, &client).unwrap_err(),
            Error::Signature,
            "field byte {at} must refuse at open"
        );
    }
}

#[test]
fn an_expired_statement_is_refused_before_any_fetch() {
    // The signed expiry_unix is the statement's validity window (D-06). The
    // client refuses an expired statement at open — before any byte fetch —
    // and serves while `now <= expiry`.
    let server = server_key();
    let client = server.verifying_key();
    let mut builder = ShardBuilder::new(machine_root());
    let alpha = Key::of(b"alpha");
    builder
        .push(alpha, Tag::Blob.pack(false), b"alpha")
        .unwrap();
    let (statement, _shard) = builder.finish_for(&server, ServerId::NONE, 1_000).unwrap();
    let wire = statement.encode();

    assert_eq!(open_statement_at(&wire, &client, 999).unwrap().len(), 1);
    assert_eq!(open_statement_at(&wire, &client, 1_000).unwrap().len(), 1);
    assert_eq!(
        open_statement_at(&wire, &client, 1_001).unwrap_err(),
        Error::Expired
    );
    // Without a clock the signature check still runs: open is usable when
    // the caller owns freshness policy.
    assert_eq!(open_statement(&wire, &client).unwrap().len(), 1);
}

/// The BLAKE3 digest of `bytes`, the `shard_digest` form the D-06 statement
/// carries.
fn blake3_of(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(bytes);
    *hasher.finalize().as_bytes()
}
