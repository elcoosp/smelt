//! The `smelt watch` bench: the §1.4 2c hand-off's decision cost at the
//! real working set's shape.
//!
//! Run with `cargo bench` or `cargo test --benches`. The scale mirrors a
//! long watch session over CORPUS-50: 50 edited crates × 10 generations —
//! 500 speculation records — published one insert+commit per completion,
//! exactly as [`WatchSession::settle`] does. Between generations the
//! store collects down to the live set — a crate's latest record; the
//! older generations' records are stale (a build serves only the latest
//! generation's record, the core's `StaleServe` rule) and are exactly the
//! §2.2.6 roots' collectable bytes — so the live set the commits carry
//! stays at the edited-crate width. It then drives the arriving command's
//! side of the §1.4 2c contract: one CAS probe per edited crate
//! ([`Store::get`]) plus the record decode. It prints the per-publish and
//! per-arrival cost against the plan's decision story (§2.1's no-op path:
//! "one integer compare + one CAS probe" — the arrival decision must stay
//! O(edited set), never O(workspace)), and asserts every probe finds its
//! record and every record decodes to what the publish wrote, so
//! `cargo test --benches` is green.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this bench
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::collections::BTreeSet;
use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

use smelt::watch::{
    SpeculationRecord, records_store_path, speculation_head_decode, speculation_head_encode,
    speculation_head_key,
};
use smelt_cas::{FileStore, Key, Profile, Store, Tag, speculation_key};

/// The workspace's edited-crate set (CORPUS-50's width).
const CRATES: u64 = 50;
/// The generations the session watches (§1.4 2a: one bump per save).
const GENERATIONS: u64 = 10;

/// One speculation record for `crate_id` at `generation`, the shape
/// `settle` publishes: the session's shape (profile + flags), the outputs
/// vouched by content key, the VFS source reads, and the dep metadata
/// keys — the evidence the arriving build's reuse gate vouches (§1.4 2c).
fn record(crate_id: u64, generation: u64) -> SpeculationRecord {
    SpeculationRecord {
        package: format!("crate_{crate_id:02}"),
        generation,
        profile: Profile::Dev,
        flags: vec!["-Cdebug-assertions=no".to_owned()],
        outputs: vec![(
            PathBuf::from(format!("target/smelt/out/libcrate_{crate_id:02}.rmeta")),
            Key::domain(
                "smelt watch bench output",
                &[&crate_id.to_le_bytes(), &generation.to_le_bytes()],
            ),
        )],
        source_reads: vec![Key::domain(
            "smelt watch bench read",
            &[&crate_id.to_le_bytes(), &generation.to_le_bytes()],
        )],
        dep_metadata: vec![(
            format!("dep_{crate_id:02}"),
            Key::domain(
                "smelt watch bench dep",
                &[&crate_id.to_le_bytes(), &generation.to_le_bytes()],
            ),
        )],
    }
}

fn main() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-watch-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the bench scratch creates");
    let store_path = records_store_path(&dir);
    std::fs::create_dir_all(store_path.parent().expect("the store path has a parent"))
        .expect("the bench store dir creates");
    // The bench stands in for the watch session's own store: the real
    // lifecycle's cold start (`drive_build`) creates `records.cas`
    // before the session opens it; the bench creates it directly.
    let mut store = FileStore::create(&store_path).expect("the bench store creates");

    // The publish side: one insert + one commit per speculation record —
    // the store work `settle` does when an idle session completes (§2.3.2:
    // one atomic stage+commit, partial work never visible). Between
    // generations the store collects down to the latest record per crate —
    // the gc cadence the §2.2.6 roots own.
    let started = Instant::now();
    let mut collected = 0_usize;
    for generation in 1..=GENERATIONS {
        let mut latest = BTreeSet::new();
        for crate_id in 0..CRATES {
            let record = record(crate_id, generation);
            let key = speculation_key(usize::try_from(crate_id).unwrap_or(0), generation);
            store
                .insert(key, Tag::Metadata.pack(false), &record.encode())
                .expect("the record stages");
            // The head pointer rides the same commit as the record — the
            // commit work `settle` does per completion (§1.4 2c).
            let head = speculation_head_key(&record.package);
            store
                .insert(
                    head,
                    Tag::Metadata.pack(false),
                    &speculation_head_encode(&key),
                )
                .expect("the head stages");
            store.commit().expect("the record commits");
            // The heads join the live set: a head is the freshest record's
            // pointer — the next generation replaces it, and the previous
            // generation's head is exactly the collectable stale bytes.
            latest.insert(head);
            latest.insert(key);
        }
        if generation > 1 {
            collected += store.collect(&latest).expect("the stale records collect");
        }
    }
    let publish_us = started.elapsed().as_micros();
    let publishes = usize::try_from(CRATES * GENERATIONS).unwrap_or(usize::MAX);

    // The arrival side: the §1.4 2c decision the arriving build's reuse
    // gate runs — one head probe per edited crate, the record fetch the
    // head names, the record decode — against the store as the session
    // left it.
    let started = Instant::now();
    for crate_id in 0..CRATES {
        let generation = GENERATIONS;
        let key = speculation_key(usize::try_from(crate_id).unwrap_or(0), generation);
        let record = record(crate_id, generation);
        let head = speculation_head_key(&record.package);
        let (_, head_bytes) = store
            .get(&head)
            .expect("the head probe reads")
            .expect("the head is present: a warm serve finds what the publish committed");
        assert_eq!(
            speculation_head_decode(&head_bytes).expect("the head decodes"),
            key,
            "the head names the freshest record"
        );
        let (tag, bytes) = store.get(&key).expect("the probe reads").expect(
            "the fresh record is present: a warm serve finds what the \
             publish committed",
        );
        assert_eq!(tag, Tag::Metadata.pack(false));
        let decoded = SpeculationRecord::decode(&bytes).expect("the record decodes");
        assert_eq!(&decoded, &record, "the decode round-trips the publish");
        black_box(decoded);
    }
    let arrival_us = started.elapsed().as_micros();

    println!(
        "publish: {publishes} speculation records ({CRATES} crates × \
         {GENERATIONS} generations) in {publish_us} µs ({:.1} µs/publish; \
         one insert + one commit each, collected to the latest-per-crate \
         live set between generations — {collected} stale records reaped)",
        publish_us / u128::try_from(publishes).unwrap_or(1),
    );
    println!(
        "arrival: {CRATES} §1.4 2c probes in {arrival_us} µs ({:.1} µs/probe; \
         one CAS probe + one decode)",
        arrival_us / u128::from(CRATES),
    );
    println!(
        "decision: the arriving build's O(edited set) compare-and-probe — \
         the §2.1 no-op story (one integer compare + one CAS probe per \
         crate), independent of the workspace's size"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
