//! Remote CAS network demo: a server binds a `TcpListener`, a client connects
//! over a `TcpStream`, verifies the signed statement over the wire before any
//! payload byte is fetched, then fetches each key with one range read and
//! trusts by sampled recompute.
//!
//! Mirrors §2.2.5 and the D-06 statement over the REAL network noun: the
//! publisher signs the statement with its private ed25519 key; the server
//! serves it once (plus the 16-byte shard header); the client verifies with
//! the public key — before a byte of payload is addressed — then drives its own
//! range reads. A lying publisher's record is caught by the recompute over the
//! wire, and an expired statement is refused at connect.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::thread;

use smelt_cas::{
    IndexEntry, Key, MachineScan, RangeRead, Recompute, RemoteServer, RemoteShard, ServerId,
    ShardBuilder, SigningKey, Statement, Tag, VerifyKey, crc32c, pack_place,
};

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(*b"demo net signing key material 32")
}

fn client_key() -> VerifyKey {
    signing_key().verifying_key()
}

fn blake3_of(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(bytes);
    *hasher.finalize().as_bytes()
}

fn entry_crc(key: &Key, tag: u16, payload: &[u8]) -> u32 {
    let mut covered = Vec::with_capacity(32 + 2 + payload.len());
    covered.extend_from_slice(key.as_bytes());
    covered.extend_from_slice(&tag.to_le_bytes());
    covered.extend_from_slice(payload);
    crc32c(&covered)
}

/// Bind a server on an ephemeral loopback port serving `statement_wire` and
/// `shard`; return the address and the serving-thread handle.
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Publish three records under the demo signing key.
    let mut builder = ShardBuilder::new(MachineScan::new(std::path::Path::new("/home/demo")));
    let mut payloads = Vec::new();
    for name in ["alpha", "bravo", "charlie"] {
        let body = format!("{name}-rodata").into_bytes();
        let record_key = Key::of(&body);
        builder.push(record_key, Tag::Blob.pack(false), &body)?;
        payloads.push((record_key, body));
    }
    let (statement, shard) = builder.finish_for(
        &signing_key(),
        ServerId::from_bytes(*b"demo-cas-server1"),
        smelt_cas::EXPIRY_NONE,
    )?;
    println!(
        "published {} records into {} shard bytes, signed for server {:?}",
        statement.len(),
        shard.len(),
        String::from_utf8_lossy(statement.server_id().as_bytes()),
    );

    let (addr, handle) = serve_wire(statement.encode(), shard.clone());
    println!("server bound at {addr}");

    // Connect verifies the statement over the wire before any payload byte is
    // addressed.
    let remote = RemoteShard::connect(&addr, &client_key(), 0)?;
    println!("client opened the verified statement over the wire");
    let policy = Recompute::Sampled { one_in: 2 };
    for (record_key, body) in &payloads {
        let hit = remote.fetch(record_key, &policy)?.expect("published key");
        println!(
            "fetch {} bytes={} recomputed={} matches={}",
            hex_prefix(record_key),
            hit.bytes.len(),
            hit.recomputed,
            hit.bytes == *body,
        );
    }
    let miss = remote.fetch(&Key::of(b"absent"), &policy)?;
    println!("absent key served over the wire: {}", miss.is_some());
    drop(remote);
    handle.join().expect("server thread");

    // A lying publisher — a valid signature over a payload that does not hash
    // to its key — is caught by the recompute over the wire.
    let alpha = Key::of(b"alpha");
    let lying = b"alpha-LYING";
    let tag = Tag::Blob.pack(false);
    let entry = IndexEntry {
        key: *alpha.as_bytes(),
        place: pack_place(16, tag)?,
        len: u32::try_from(lying.len())?,
        crc: entry_crc(&alpha, tag, lying),
    };
    let mut lying_shard = vec![b'S', b'M', b'R', b'D'];
    lying_shard.extend_from_slice(&2_u32.to_le_bytes());
    lying_shard.extend_from_slice(&1_u32.to_le_bytes());
    lying_shard.extend_from_slice(&0_u32.to_le_bytes());
    lying_shard.extend_from_slice(lying);
    let mut lying_statement = Statement::build(vec![entry])?;
    lying_statement.stamp(
        blake3_of(&lying_shard),
        0,
        u64::try_from(lying_shard.len())?,
        ServerId::NONE,
        smelt_cas::EXPIRY_NONE,
    );
    lying_statement.sign(&signing_key());
    let (addr, handle) = serve_wire(lying_statement.encode(), lying_shard);
    let remote = RemoteShard::connect(&addr, &client_key(), 0)?;
    println!(
        "lying publisher over the wire, recompute on: {:?}",
        remote.fetch(&alpha, &Recompute::Always).unwrap_err()
    );
    let served = remote
        .fetch(&alpha, &Recompute::Never)?
        .expect("alpha is in the statement");
    println!(
        "lying publisher over the wire, recompute off: served {} bytes (the recompute is the only catch)",
        served.bytes.len(),
    );
    drop(remote);
    handle.join().expect("server thread");

    // An expired statement is refused at connect, before any byte fetch.
    let alpha = Key::of(b"alpha");
    let mut builder = ShardBuilder::new(MachineScan::default());
    builder.push(alpha, Tag::Blob.pack(false), b"alpha")?;
    let (stale, _shard) = builder.finish_for(&signing_key(), ServerId::NONE, 1)?;
    let (addr, handle) = serve_wire(
        stale.encode(),
        b"SMRD\x02\x01\x00\x00\x00\x00\x00\x00alpha".to_vec(),
    );
    println!(
        "expired statement at now=2 over the wire: {:?}",
        RemoteShard::connect(&addr, &client_key(), 2).unwrap_err()
    );
    handle.join().expect("server thread");

    // The slice is a RangeRead too: the in-memory seam the network noun
    // mirrors.
    let header = shard[..].read_range(0, 16)?;
    println!(
        "in-memory range read, shard header magic: {:?}",
        std::str::from_utf8(&header[..4]),
    );
    Ok(())
}

fn hex_prefix(key: &Key) -> String {
    let mut out = String::with_capacity(8);
    for byte in &key.as_bytes()[..4] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}
