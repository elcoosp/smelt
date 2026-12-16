//! The `smelt gc` bench: the §2.2.6 lease scan and the §1.4 collection at
//! scale.
//!
//! Run with `cargo bench` or `cargo test --benches`. Two measurements, one
//! per seam this command drives:
//!
//! * the §2.2.6 lease scan — encode, decode, liveness-decide, and root-
//!   unify over a lease directory of 1,000 commands carrying 10 roots
//!   each; the printed per-lease cost is the scan gc runs before every
//!   collection;
//! * the §1.4 collection — a store of 10,000 committed records collected
//!   down to 100 rooted ones; the printed per-record cost is the rewrite
//!   the command runs after the answer ("AFTER the command answers
//!   (never blocks a build)").
//!
//! §4.1 assigns no numeric gc budget, so nothing is compared against a
//! target — the numbers are recorded, INV-12-style, with the scale they
//! were measured at. The honest drive ([`smelt_cas::gc_schedule`]) must
//! report zero violations, so `cargo test --benches` is green only when
//! the oracle still has teeth.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    Key, Lease, MemoryStore, Roots, Store, Tag, collect, drive_collect, gc_schedule, scan, unify,
};

/// The lease directory's scale: 1,000 live commands, 10 roots each.
const LEASES: u32 = 1_000;
/// The collected store's scale: 10,000 committed records, 100 rooted.
const RECORDS: usize = 10_000;
const ROOTED: usize = 100;

fn main() {
    lease_scan_bench();
    collect_bench();
    let honest = drive_collect(&gc_schedule());
    assert!(
        honest.violations.is_empty(),
        "the honest gc schedule must be clean: {:?}",
        honest.violations
    );
}

/// The §2.2.6 scan at scale: encode 1,000 leases, decode-and-decide them,
/// unify their roots. Prints the per-lease cost.
fn lease_scan_bench() {
    let roots_for = |seed: u32| -> Vec<Key> {
        (0..10_u32)
            .map(|root| {
                Key::domain(
                    "smelt gc bench root",
                    &[&seed.to_le_bytes(), &root.to_le_bytes()],
                )
            })
            .collect()
    };
    let encoded: Vec<(u32, Vec<u8>)> = (0..LEASES)
        .map(|pid| {
            let lease = Lease {
                pid,
                generation: u64::from(pid),
                roots: roots_for(pid),
            };
            (pid, lease.encode())
        })
        .collect();

    let started = Instant::now();
    let borrowed: Vec<(u32, &[u8])> = encoded
        .iter()
        .map(|(pid, bytes)| (*pid, bytes.as_slice()))
        .collect();
    let decided = scan(borrowed, &|_pid| true);
    let roots = unify(&decided);
    let elapsed = started.elapsed();
    assert_eq!(decided.live.len(), usize::try_from(LEASES).unwrap_or(0));
    assert_eq!(roots.len(), usize::try_from(LEASES).unwrap_or(0) * 10);
    let per_lease = elapsed.as_nanos() / u128::from(LEASES);
    println!(
        "gc lease scan: {LEASES} leases × 10 roots scanned and unified in {elapsed:?} ({per_lease} ns/lease)"
    );
    black_box(roots);
}

/// The §1.4 collection at scale: 10,000 committed records, 100 rooted —
/// the collection must keep exactly the rooted ones and reclaim the rest.
/// Prints the per-record cost.
fn collect_bench() {
    let mut store = MemoryStore::new();
    let mut roots = Roots::new();
    for index in 0..RECORDS {
        let bytes = format!("record-{index}").into_bytes();
        let key = Key::of(&bytes);
        store
            .insert(key, Tag::Blob.pack(false), &bytes)
            .expect("the record inserts");
        if index < ROOTED {
            roots.lease(key);
        }
    }
    store.commit().expect("the store commits");

    let started = Instant::now();
    let report = collect(&mut store, &roots).expect("the collection succeeds");
    let elapsed = started.elapsed();
    assert_eq!(report.kept, ROOTED, "exactly the rooted records survive");
    assert_eq!(
        report.collected,
        RECORDS - ROOTED,
        "everything unrooted is collected"
    );
    assert_eq!(store.len(), ROOTED, "the store serves only the survivors");
    let per_record = elapsed.as_nanos() / u128::try_from(RECORDS).unwrap_or(1);
    println!(
        "gc collect: {RECORDS} records down to {ROOTED} rooted in {elapsed:?} ({per_record} ns/record, {} bytes reclaimed)",
        report.reclaimed
    );
    black_box(store);
}
