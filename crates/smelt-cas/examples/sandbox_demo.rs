//! Sandbox demo: a manifest-reading proc-macro is keyed by every read its
//! sandbox recorded; a flipped env read moves the result key; a macro that
//! loads a manifest reader is keyed checkout-local; a macro Forge cannot
//! build falls back through the §2.4.5 record (§3.1).

use smelt_cas::{
    FallbackRecord, Group, Key, MemoryStore, ReadList, Store, Tag, drive_sandbox,
    planted_cross_checkout, planted_missed_read, planted_unrecorded_fallback, sandbox_schedule,
};

fn main() {
    // The §3.1 fixture: `config-ext`, a manifest-reading derive.
    let (op, served) = sandbox_schedule();
    let report = drive_sandbox(&op, &served, None);
    println!("violations: {:?}", report.violations);
    println!(
        "result key {} · checkout-local: {}",
        report.key, report.checkout_local
    );

    // The recorded ledger is a read-list record beside the expansion, so
    // `smelt why` can explain a rerun from it.
    let mut store = MemoryStore::new();
    store
        .insert(report.key, Tag::Sandbox.pack(false), b"expanded tokens")
        .unwrap();
    store
        .insert(
            report.reads_key,
            Tag::ReadList.pack(false),
            &op.recorded.encode(),
        )
        .unwrap();
    store.commit().unwrap();
    let committed = store
        .get(&report.key)
        .unwrap()
        .map(|(tag, bytes)| (Tag::unpack(tag).unwrap().0, bytes.len()));
    println!("committed under Tag::Sandbox: {committed:?}");

    // A flipped env read moves both the ledger and the result key.
    let mut flipped = op.clone();
    flipped.recorded = ReadList::new();
    flipped.recorded.push(Group::Source, Key::of(b"Cargo.toml"));
    flipped
        .recorded
        .push(Group::Env, Key::of(b"SMELT_EXT_CONFIG=/other.toml"));
    let other = drive_sandbox(&flipped, &flipped.recorded, None);
    println!("env read flipped: key moved = {}", other.key != report.key);

    // The same content in another checkout: a manifest-reading macro keys
    // per checkout, so one checkout's expansion is never served to another.
    let (mut elsewhere, served) = sandbox_schedule();
    elsewhere.checkout = Key::of(b"checkout/bob");
    let bob = drive_sandbox(&elsewhere, &served, None);
    println!(
        "other checkout: key moved = {} (checkout-local)",
        bob.key != report.key
    );

    // A proc-macro Forge cannot build falls back to stock rustc — and the
    // §2.4.5 record carries it, or the rerun is unexplained.
    let (mut broken, served) = sandbox_schedule();
    broken.backend_failed = true;
    let record = FallbackRecord {
        units: vec![broken.unit],
    };
    let fell_back = drive_sandbox(&broken, &served, Some(&record));
    println!(
        "backend failed: fallback record units {:?}",
        fell_back.fallback.map(|r| r.units)
    );

    // The planted controls show what the oracle catches (§3.7).
    println!(
        "planted missed-read caught: {:?}",
        planted_missed_read().violations
    );
    println!(
        "planted cross-checkout caught: {:?}",
        planted_cross_checkout().violations
    );
    println!(
        "planted unrecorded fallback caught: {:?}",
        planted_unrecorded_fallback().violations
    );
}
