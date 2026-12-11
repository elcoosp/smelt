//! W28 remote CAS over a real network transport.
//!
//! These pin the REAL noun the §0 protocol assigns the remote CAS — a server
//! binding a `TcpListener` and a client connecting over a `TcpStream` — beside
//! the sans-IO trust core (`drive_remote`, `Statement`, `open_statement_at`).
//! The core is gate evidence; these tests exercise the actual external
//! interface. Quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! > §2.2.5: "Signed statement verified **before** a byte is fetched; index
//! >  served by range (one ~64 KiB read per lookup in a 1M-key shard)."
//!
//! > §5 W28 deliverables: "~64 KiB range reads". Acceptance: "`m5_remote.rs`
//! >  — lying server caught by recompute (INV-11 control); unsigned statement
//! >  refused before any byte fetch."
//!
//! The first failing test (`a_network_fetch_serves_the_signed_record_over_one_range_read`)
//! pins the plan's "index served by range" line: the client verifies the
//! signed statement over the wire, then fetches each key with one range read
//! over the socket — never a shard scan.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::thread;

use smelt_cas::{
    Error, IndexEntry, Key, MachineScan, RangeRead, Recompute, RemoteServer, RemoteShard, ServerId,
    ShardBuilder, SigningKey, Statement, Tag, VerifyKey, crc32c, open_statement, pack_place,
};

/// The D-06 server seed the network tests share.
fn signing_key() -> SigningKey {
    SigningKey::from_bytes(*b"smelt remote net test signing ky")
}

/// The client half of `signing_key()`: the verify key, no private material.
fn client_key() -> VerifyKey {
    signing_key().verifying_key()
}

fn machine_root() -> MachineScan {
    MachineScan::with_denied(vec![b"/machine/alice".to_vec()])
}

/// The unkeyed record checksum, the `crc32c(key|tag|payload)` form.
fn entry_crc(key: &Key, tag: u16, payload: &[u8]) -> u32 {
    let mut covered = Vec::with_capacity(32 + 2 + payload.len());
    covered.extend_from_slice(key.as_bytes());
    covered.extend_from_slice(&tag.to_le_bytes());
    covered.extend_from_slice(payload);
    crc32c(&covered)
}

/// The BLAKE3 digest of `bytes`, the `shard_digest` form the D-06 statement
/// carries.
fn blake3_of(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(bytes);
    *hasher.finalize().as_bytes()
}

/// A 16-byte shard header: the `SMRD` magic, wire version 2, the record count.
fn shard_header(count: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(b"SMRD");
    out.extend_from_slice(&2_u32.to_le_bytes());
    out.extend_from_slice(&u32::try_from(count).unwrap_or(u32::MAX).to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out
}

/// Bind a server on an ephemeral loopback port serving `statement_wire` and
/// `shard`. Returns the bound address and the serving-thread handle (one
/// connection).
fn serve_wire(statement_wire: Vec<u8>, shard: Vec<u8>) -> (SocketAddr, thread::JoinHandle<()>) {
    let server = RemoteServer::bind(
        &SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)),
        statement_wire,
        shard,
    )
    .expect("bind");
    let addr = server.local_addr().expect("local_addr");
    let handle = thread::spawn(move || {
        let _ = server.serve_one();
    });
    (addr, handle)
}

/// Publish `records` under the test signing key, with a signed expiry, and
/// serve them on an ephemeral loopback port.
fn serve(records: &[(Key, &[u8])], expiry: u64) -> (SocketAddr, thread::JoinHandle<()>) {
    let mut builder = ShardBuilder::new(machine_root());
    for (key, bytes) in records {
        builder.push(*key, Tag::Blob.pack(false), bytes).unwrap();
    }
    let (statement, shard) = builder
        .finish_for(
            &signing_key(),
            ServerId::from_bytes(*b"net-test-server1"),
            expiry,
        )
        .unwrap();
    serve_wire(statement.encode(), shard)
}

#[test]
fn a_network_fetch_serves_the_signed_record_over_one_range_read() {
    // §2.2.5: "index served by range (one ~64 KiB read per lookup)". The
    // client verifies the statement over the wire, then fetches each key with
    // one range read over the socket.
    let alpha = Key::of(b"alpha-payload");
    let bravo = Key::of(b"bravo-payload");
    let (addr, handle) = serve(
        &[(alpha, b"alpha-payload"), (bravo, b"bravo-payload")],
        u64::MAX,
    );

    let client = RemoteShard::connect(&addr, &client_key(), 0).unwrap();
    // The statement verified over the wire before any payload range was
    // addressed: the client holds a verified statement and never reached a
    // range read until now.
    assert!(client.statement().contains(&alpha));

    let hit = client
        .fetch(&alpha, &Recompute::Always)
        .unwrap()
        .expect("alpha is published");
    assert_eq!(hit.bytes, b"alpha-payload");
    assert!(hit.recomputed);

    let miss = client
        .fetch(&Key::of(b"absent"), &Recompute::Always)
        .unwrap();
    assert!(miss.is_none());

    drop(client);
    handle.join().unwrap();
}

#[test]
fn the_statement_verifies_over_the_wire_before_any_payload_is_fetched() {
    // §2.2.5: "Signed statement verified before a byte is fetched." A
    // statement tampered on the wire is refused at connect — the client never
    // reaches a range read.
    let alpha = Key::of(b"alpha");
    let (statement, shard) = {
        let mut builder = ShardBuilder::new(machine_root());
        builder
            .push(alpha, Tag::Blob.pack(false), b"alpha")
            .unwrap();
        builder.finish(&signing_key()).unwrap()
    };
    let mut tampered = statement.encode();
    // Flip a byte inside the signed body (the first index entry) — the
    // ed25519 signature must refuse it at open, before any range read.
    tampered[84] ^= 0xFF;
    let (addr, handle) = serve_wire(tampered, shard);

    let error = RemoteShard::connect(&addr, &client_key(), 0).unwrap_err();
    assert_eq!(error, Error::Signature);
    handle.join().unwrap();
}

#[test]
fn a_lying_publisher_is_caught_by_sampled_recompute_over_the_wire() {
    // INV-11 / W28 acceptance: "lying server caught by recompute". A
    // self-consistent lying publisher — its statement is valid, its payload
    // does not hash to its key — is refused exactly when the hit is sampled,
    // over the network transport.
    let alpha = Key::of(b"alpha");
    let lying = b"alpha-LYING";
    let tag = Tag::Blob.pack(false);

    // Hand-build the lying shard: a valid signature over an entry whose
    // payload does not match its key. `ShardBuilder` enforces content-
    // addressing, so the lie is staged directly on the wire.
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
        u64::MAX,
    );
    statement.sign(&signing_key());

    let (addr, handle) = serve_wire(statement.encode(), shard);
    let client = RemoteShard::connect(&addr, &client_key(), 0).unwrap();

    // Sampled (Always): the recompute catches the lie over the wire.
    let error = client.fetch(&alpha, &Recompute::Always).unwrap_err();
    assert_eq!(error, Error::Recompute);
    // Unsampled (Never): the lie is served — the recompute is the only catch.
    let hit = client
        .fetch(&alpha, &Recompute::Never)
        .unwrap()
        .expect("alpha is in the statement");
    assert_eq!(hit.bytes, lying);
    assert!(!hit.recomputed);

    drop(client);
    handle.join().unwrap();
}

#[test]
fn an_expired_statement_is_refused_at_connect_before_any_fetch() {
    // D-06 `expiry_unix`: an expired statement is refused at connect — before
    // any byte fetch.
    let alpha = Key::of(b"alpha");
    let (addr, handle) = serve(&[(alpha, b"alpha")], 1_000);
    let error = RemoteShard::connect(&addr, &client_key(), 1_001).unwrap_err();
    assert_eq!(error, Error::Expired);
    handle.join().unwrap();
}

#[test]
fn the_machine_path_scan_blocks_publish_before_the_server_sees_it() {
    // §2.2.5: "Machine-path scan before publish." A record leaking the machine
    // root never reaches the wire: `ShardBuilder::push` refuses it, so the
    // server has nothing to serve under that key.
    let leak = b"/machine/alice/build/out.o";
    let mut builder = ShardBuilder::new(machine_root());
    let error = builder
        .push(Key::of(leak), Tag::Blob.pack(false), leak)
        .unwrap_err();
    assert_eq!(error, Error::Machine);
    let (statement, _shard) = builder.finish(&signing_key()).unwrap();
    assert_eq!(statement.len(), 0);
}

#[test]
fn the_in_memory_range_reader_matches_the_slice_fetch() {
    // The `RangeRead` seam over an in-memory slice is byte-identical to the
    // existing `fetch` path: the refactor that wired `fetch_over` did not
    // change behavior.
    let mut builder = ShardBuilder::new(machine_root());
    let alpha = Key::of(b"alpha");
    builder
        .push(alpha, Tag::Blob.pack(false), b"alpha")
        .unwrap();
    let (statement, shard) = builder.finish(&signing_key()).unwrap();
    let verified = open_statement(&statement.encode(), &client_key()).unwrap();

    let via_slice = verified
        .fetch(&shard, &alpha, &Recompute::Always)
        .unwrap()
        .unwrap();
    let via_trait = verified
        .fetch_over::<[u8]>(&shard, &alpha, &Recompute::Always)
        .unwrap()
        .unwrap();
    assert_eq!(via_slice.bytes, via_trait.bytes);
    assert_eq!(via_slice.recomputed, via_trait.recomputed);
    assert_eq!(via_trait.bytes, b"alpha");

    // The slice itself is a `RangeRead`: the header range and the payload
    // range read straight out of the buffer.
    let header = shard[..].read_range(0, 16).unwrap();
    assert_eq!(&header[..4], b"SMRD");
    let payload = shard[..].read_range(16, 5).unwrap();
    assert_eq!(payload, b"alpha");
}
