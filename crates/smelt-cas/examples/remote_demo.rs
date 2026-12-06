//! Remote CAS demo: publish a signed shard, verify before fetching, trust by
//! sampled recompute.
//!
//! Mirrors §2.2.5: a publisher finishes a shard into a signed statement plus
//! payload bytes; the client opens the statement — the signature is verified
//! before a byte of payload is addressed — then fetches by one range read per
//! lookup, recomputing a sampled share against the content key. The machine
//! scan refuses a publish that leaks the machine root.

use std::fmt::Write as _;
use std::path::Path;

use smelt_cas::{
    Key, MachineScan, Recompute, ShardBuilder, SigningKey, Tag, drive_remote, open_statement,
    planted_remote_recompute, planted_remote_signature, remote_forge_schedule,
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
    let (statement, shard) = builder.finish(&signing)?;
    println!(
        "published {} records into {} shard bytes",
        statement.len(),
        shard.len()
    );

    // Open verifies the statement before any payload byte is addressed.
    let verified = open_statement(&statement.encode(), &signing)?;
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
    Ok(())
}

fn hex_prefix(key: &Key) -> String {
    let mut out = String::with_capacity(8);
    for byte in &key.as_bytes()[..4] {
        let _ = write!(out, "{byte:02x}");
    }
    out
}
