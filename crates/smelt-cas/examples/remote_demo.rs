//! Remote CAS demo: publish a signed shard, verify before fetching, trust by
//! sampled recompute.
//!
//! Mirrors §2.2.5 and the D-06 statement: a publisher signs the statement
//! with its private ed25519 key; the client verifies it with the public key
//! — before a byte of payload is addressed — then fetches by one range read
//! per lookup, recomputing a sampled share against the content key, and pins
//! the whole shard against the signed digest once. The machine scan refuses
//! a publish that leaks the machine root, and an expired statement is
//! refused at open.

use std::fmt::Write as _;
use std::path::Path;

use smelt_cas::{
    EXPIRY_NONE, Key, MachineScan, Recompute, ServerId, ShardBuilder, SigningKey, Tag,
    drive_remote, open_statement_at, planted_remote_recompute, planted_remote_signature,
    remote_forge_schedule,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // §3.7 planted-bug controls: the honest schedule is clean; the two levers
    // are caught by the oracle.
    let honest = drive_remote(&remote_forge_schedule(), true, true);
    println!("honest schedule violations: {}", honest.violations.len());
    let recompute_bug = planted_remote_recompute();
    println!("recompute off: {:?}", recompute_bug.violations);
    let signature_bug = planted_remote_signature();
    println!("verification skipped: {:?}", signature_bug.violations);

    // Publish: the machine scan is the publish-side guard.
    let signing = SigningKey::from_bytes(*b"demo signing key material 32byte");
    let client = signing.verifying_key();
    let scan = MachineScan::new(Path::new("/home/demo"));
    let mut builder = ShardBuilder::new(scan.clone());
    let leak = b"/home/demo/work/out.o";
    let blocked = builder.push(Key::of(leak), Tag::Blob.pack(false), leak);
    println!(
        "machine-path publish refused: {:?}",
        match blocked {
            Err(error) => error.to_string(),
            Ok(()) => return Err("the scan let a machine path through".into()),
        }
    );

    let mut payloads = Vec::new();
    for name in ["alpha", "bravo", "charlie"] {
        let body = format!("{name}-rodata").into_bytes();
        let record_key = Key::of(&body);
        builder.push(record_key, Tag::Blob.pack(false), &body)?;
        payloads.push((record_key, body));
    }
    let (statement, shard) = builder.finish_for(
        &signing,
        ServerId::from_bytes(*b"demo-cas-server1"),
        EXPIRY_NONE,
    )?;
    println!(
        "published {} records into {} shard bytes, signed for server {:?}, signature {}B",
        statement.len(),
        shard.len(),
        String::from_utf8_lossy(statement.server_id().as_bytes()),
        statement.signature_len(),
    );

    // Open verifies the statement before any payload byte is addressed. A
    // statement whose signed expiry has closed is refused here too.
    let verified = open_statement_at(&statement.encode(), &client, 0)?;
    verified.check_shard(&shard)?;
    println!(
        "statement opened: shard digest pinned, index range {:?}",
        verified.index_range()
    );
    let policy = Recompute::Sampled { one_in: 2 };
    for (record_key, body) in &payloads {
        let hit = verified
            .fetch(&shard, record_key, &policy)?
            .expect("published key");
        println!(
            "fetch {} bytes={} recomputed={} matches={}",
            hex_prefix(record_key),
            hit.bytes.len(),
            hit.recomputed,
            hit.bytes == *body
        );
    }
    let miss = verified.fetch(&shard, &Key::of(b"absent"), &policy)?;
    println!("absent key served: {}", miss.is_some());

    // A statement signed with an expiry in the past is refused at open,
    // before any byte fetch (D-06's expiry_unix).
    let mut builder = ShardBuilder::new(MachineScan::default());
    builder.push(Key::of(b"stale"), Tag::Blob.pack(false), b"stale")?;
    let (stale, _shard) = builder.finish_for(&signing, ServerId::NONE, 1)?;
    println!(
        "expired statement at now=2: {:?}",
        open_statement_at(&stale.encode(), &client, 2).unwrap_err()
    );
    Ok(())
}

fn hex_prefix(key: &Key) -> String {
    let mut out = String::with_capacity(8);
    for byte in &key.as_bytes()[..4] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
