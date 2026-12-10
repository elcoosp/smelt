//! `smelt gc` collection bench.
//!
//! Run with `cargo bench` or `cargo test --benches`. Two phases:
//!
//! 1. The index-of-keys root machinery at the plan's scale — a hundred
//!    thousand digests built into one read-list record, encoded, decoded, and
//!    folded through the size-tiered schedule (§1.4: "Indexes-of-keys let one
//!    root keep 100k records"). Pure record work, no store probes.
//! 2. A full collect against the store: three generations of ten thousand
//!    records, a checkout answer root listing all ten thousand committed
//!    digests plus a lease and a smaller uncommitted bulk root. The probes
//!    here stay store-sized because the M0 engine re-derives the tip on every
//!    probe (see `benches/store.rs`); a shared-mapping CAS (§1.3) probes a
//!    page-faulting index instead.
//!
//! Asserts every reachable committed record survives the rewrite, so
//! `cargo test --benches` is green.

use std::collections::BTreeSet;
use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    GC_BASE_BYTES, GC_FANOUT, Group, Key, MemoryStore, ReadList, Roots, Store, Tag, collect,
    tiered_merge,
};

const RECORDS: u64 = 1_000;
const RECORD_SCHEDULE_KEYS: usize = 100_000;
const BULK_ROOT_KEYS: usize = 250;

fn main() {
    // Phase 1: the 100k-key root machinery, without store probes.
    let start = Instant::now();
    let scheduled: Vec<Key> = (0..RECORD_SCHEDULE_KEYS)
        .map(|i| {
            Key::domain(
                "smelt gc bench schedule",
                &[&u64::try_from(i).unwrap_or(u64::MAX).to_le_bytes()],
            )
        })
        .collect();
    let mut scheduled_list = ReadList::new();
    scheduled_list.push_all(Group::Deps, &scheduled);
    let encoded = scheduled_list.encode();
    let decoded = ReadList::decode(&encoded).expect("the 100k-key record must decode");
    let base = u64::try_from(GC_BASE_BYTES).unwrap_or(u64::MAX);
    let fold = tiered_merge(&[base; GC_FANOUT * 2]).expect("the bench fold merges");
    let schedule = start.elapsed();
    assert_eq!(
        decoded.group(Group::Deps),
        scheduled_list.group(Group::Deps)
    );
    assert_eq!(decoded.key(), scheduled_list.key());
    let per_key = schedule.as_nanos() / u128::try_from(RECORD_SCHEDULE_KEYS).unwrap_or(1);
    println!(
        "root machinery: {RECORD_SCHEDULE_KEYS} keys build+encode+decode+fold in {schedule:?} ({per_key} ns/key); fold sizes {fold:?}"
    );

    // Phase 2: a full collect against the store.
    let mut store = MemoryStore::new();
    let tag = Tag::Blob.pack(false);
    let mut keys = Vec::with_capacity(usize::try_from(RECORDS).unwrap_or(0));

    for generation in 0..3_u64 {
        for i in 0..RECORDS {
            let body = (i + generation * RECORDS).to_le_bytes();
            store
                .insert(Key::of(&body), tag, &body)
                .expect("bench insert must fit");
            if generation == 0 {
                keys.push(Key::of(&body));
            }
        }
        store.commit().expect("bench commit must succeed");
    }

    let mut answer = ReadList::new();
    for key in &keys {
        answer.push(Group::Source, *key);
    }
    let answer_key = answer.key();
    store
        .insert(answer_key, Tag::ReadList.pack(false), &answer.encode())
        .expect("read-list must insert");

    let bulk_keys: Vec<Key> = (0..BULK_ROOT_KEYS)
        .map(|i| {
            Key::domain(
                "smelt gc bench bulk",
                &[&u64::try_from(i).unwrap_or(u64::MAX).to_le_bytes()],
            )
        })
        .collect();
    let mut bulk = ReadList::new();
    bulk.push_all(Group::Deps, &bulk_keys);
    let bulk_key = bulk.key();
    store
        .insert(bulk_key, Tag::ReadList.pack(false), &bulk.encode())
        .expect("bulk read-list must insert");
    store.commit().expect("bench commit must succeed");

    let mut roots = Roots::new();
    roots.lease(keys[0]);
    roots.read_list(answer_key);
    roots.read_list(bulk_key);

    let start = Instant::now();
    let collection = collect(&mut store, &roots).expect("bench collect must succeed");
    let elapsed = start.elapsed();

    println!(
        "collect: records={} roots={} (probes are full-tip re-derivations, see benches/store.rs) kept={} collected={} reclaimed={}B elapsed={elapsed:?} ({:.1} MiB/s)",
        RECORDS * 3,
        roots.len(),
        collection.kept,
        collection.collected,
        collection.reclaimed,
        f64::from(u32::try_from(collection.reclaimed).unwrap_or(u32::MAX))
            / elapsed.as_secs_f64()
            / f64::from(1 << 20),
    );

    let expected: BTreeSet<Key> = keys.iter().copied().chain([answer_key, bulk_key]).collect();
    assert_eq!(
        collection.kept,
        expected.len(),
        "the reachable set must survive the collection"
    );
    for key in &expected {
        assert!(
            store.contains(key).expect("probe must succeed"),
            "a rooted record must survive collection"
        );
    }
    assert!(
        collection.reclaimed > 0,
        "the dropped generations must reclaim bytes"
    );
    let _ = black_box(store.len());
}
