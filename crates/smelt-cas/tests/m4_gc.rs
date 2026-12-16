//! M4 `smelt gc` acceptance tests.
//!
//! These pin the plan's §1.4 `smelt gc` spec and §3.6 invariant 1, quoted
//! verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "collect CAS: roots = live commands' leases + checkout answers'
//! >  read-lists. size-tiered compaction (B=1MiB, G=4, K=4): merge segments,
//! >  keep only what roots reach; copy on a lowered thread AFTER the command
//! >  answers (never blocks a build); retired segments unlinked after a grace
//! >  period. Indexes-of-keys let one root keep 100k records. Watermark
//! >  high/low for budget." (§1.4 `smelt gc`)
//!
//! > "The store is a map from key → bytes (reference model). A key that
//! >  misses an input is a bug; a value is valid by its key _or_ its
//! >  read-list." (§3.6 invariant 1)
//!
//! > "Crash safety: ... recovery returns committed values or absence, never
//! >  wrong bytes." (§3.6 invariant 5) — collection reports what it dropped
//! > and never serves a wrong byte afterwards.

use std::collections::BTreeSet;

use smelt_cas::{
    Certificate, CodeId, CollectOp, Collection, Error, GC_BASE_BYTES, GcPolicy, Group, Key,
    MemoryStore, Postings, ReadList, Retired, Roots, Store, Tag, Violation, collect, drive_collect,
    gc_schedule, planted_root_omission, reachable, reap, tiered_merge, watermark_collecting,
};

const BLOB: u16 = Tag::Blob.pack(false);

/// A committed blob record; the key is the BLAKE3 of the bytes (`Tag::Blob` is
/// content-addressed) and is returned for rooting.
fn put(store: &mut MemoryStore, bytes: &[u8]) -> Key {
    let key = Key::of(bytes);
    store.insert(key, BLOB, bytes).expect("blob must insert");
    key
}

#[test]
fn roots_scoped_collect_keeps_only_reachable() {
    // §1.4: "keep only what roots reach" — a lease reaches one record; a
    // read-list root reaches every digest the answer listed. Everything else
    // is collected, and the next commit never resurrects it.
    let mut store = MemoryStore::new();
    let ka = put(&mut store, b"alpha");
    let kb = put(&mut store, b"bravo");
    let kc = put(&mut store, b"charlie");
    let kd = put(&mut store, b"delta");
    store.commit().expect("commit must succeed");

    // The checkout answer's read-list lists bravo and charlie.
    let mut answer = ReadList::new();
    answer.push(Group::Source, kb);
    answer.push(Group::Deps, kc);
    let answer_key = answer.key();
    store
        .insert(answer_key, Tag::ReadList.pack(false), &answer.encode())
        .expect("read-list must insert");
    store.commit().expect("commit must succeed");

    let mut roots = Roots::new();
    roots.lease(ka);
    roots.read_list(answer_key);
    let Collection {
        kept,
        collected,
        reclaimed,
    } = collect(&mut store, &roots).expect("collect must succeed");
    assert_eq!(
        kept, 4,
        "alpha, the answer record, and the two read-listed records stay"
    );
    assert_eq!(collected, 1, "delta is not reachable");
    assert!(reclaimed > 0, "history and delta's bytes are reclaimed");

    let wants: [(&Key, &[u8]); 3] = [(&ka, b"alpha"), (&kb, b"bravo"), (&kc, b"charlie")];
    for (key, want) in wants {
        assert_eq!(
            store.get(key).unwrap().unwrap().1,
            want,
            "a reachable record must serve identical bytes (§3.6 inv 1)"
        );
    }
    assert_eq!(store.get(&kd).unwrap(), None, "delta is collected");

    // The next commit never resurrects a collected record.
    store.commit().expect("commit must succeed");
    assert_eq!(store.get(&kd).unwrap(), None);
    assert_eq!(store.get(&ka).unwrap().unwrap().1, b"alpha");
}

#[test]
fn every_root_kind_expands_to_its_records() {
    // §1.4: "Indexes-of-keys let one root keep 100k records." A read-list root
    // expands to its digests; a certificate root chains to its read-list; a
    // postings root expands to every test key it recorded.
    let mut store = MemoryStore::new();

    let test = put(&mut store, b"test-one");

    let mut answer = ReadList::new();
    answer.push(Group::Link, test);
    let answer_key = answer.key();
    store
        .insert(answer_key, Tag::ReadList.pack(false), &answer.encode())
        .expect("read-list must insert");

    let cert = Certificate::new(7, answer_key);
    let cert_key = cert.key();
    store
        .insert(cert_key, Tag::Certificate.pack(false), &cert.encode())
        .expect("certificate must insert");

    let mut postings = Postings::new();
    let mut code_raw = [0_u8; 32];
    code_raw[0] = 0xEE;
    postings.record(test, &[CodeId::from_bytes(code_raw)]);
    let postings_key = postings.key();
    store
        .insert(postings_key, Tag::Postings.pack(false), &postings.encode())
        .expect("postings must insert");
    store.commit().expect("commit must succeed");

    let mut roots = Roots::new();
    roots.lease(cert_key);
    roots.read_list(postings_key);
    let keep = reachable(&store, &roots).expect("reachability must resolve");
    let expected: BTreeSet<Key> = [cert_key, answer_key, postings_key, test]
        .into_iter()
        .collect();
    assert_eq!(keep, expected, "each root kind must expand to its records");

    let collection = collect(&mut store, &roots).expect("collect must succeed");
    assert_eq!(collection.collected, 0, "everything is reachable");
}

#[test]
fn collect_reports_counts_and_reclaims_history() {
    // Three generations rewriting one key leave historical segments behind;
    // collection drops them (§1.4: "merge segments") and the generation is
    // preserved — collection is not a commit.
    let mut store = MemoryStore::new();
    let mut kx = Key::of(&[0]);
    for version in 0..3_u32 {
        // Blob records are content-addressed, so each generation's rewrite is
        // a new key; the lease follows the newest one.
        kx = put(&mut store, &version.to_le_bytes());
        store.commit().expect("commit must succeed");
    }
    let ky = put(&mut store, b"kept");
    store.commit().expect("commit must succeed");

    let mut roots = Roots::new();
    roots.lease(kx);
    roots.lease(ky);
    let Collection {
        kept,
        collected,
        reclaimed,
    } = collect(&mut store, &roots).expect("collect must succeed");
    assert_eq!(kept, 2, "the newest version and the kept record stay");
    assert_eq!(collected, 2, "the two superseded versions are unreachable");
    assert!(reclaimed > 0, "historical segments must be reclaimed");
    assert_eq!(store.generation(), 4, "collection is not a commit");
    assert_eq!(
        store.get(&kx).unwrap().unwrap().1,
        2_u32.to_le_bytes(),
        "the newest version survives"
    );

    // Reopen byte-identical after a collect (§3.6 invariant 5: committed
    // values or absence, never wrong bytes).
    let bytes = store.into_bytes();
    let reopened = MemoryStore::from_bytes(bytes).expect("reopen must succeed");
    assert_eq!(reopened.generation(), 4);
    assert_eq!(reopened.get(&kx).unwrap().unwrap().1, 2_u32.to_le_bytes());
}

#[test]
fn watermark_high_low_gates_collection() {
    // §1.4: "Watermark high/low for budget." Collection starts at the high
    // watermark and stops only below the low watermark — hysteresis, so a
    // store hovering between the two is collected exactly once.
    let policy = GcPolicy { high: 100, low: 40 };
    assert!(
        !watermark_collecting(false, 99, &policy),
        "below high: idle"
    );
    assert!(
        watermark_collecting(false, 100, &policy),
        "at high: collect"
    );
    assert!(
        watermark_collecting(true, 60, &policy),
        "collecting between low and high must continue"
    );
    assert!(
        watermark_collecting(true, 41, &policy),
        "above low: continue"
    );
    assert!(!watermark_collecting(true, 40, &policy), "at low: stop");
}

#[test]
fn tiered_merge_folds_g_per_tier_up_to_k() {
    // §1.4: "size-tiered compaction (B=1MiB, G=4, K=4): merge segments." Same-
    // tier segments fold G at a time, for at most K tiers; a remainder waits
    // for the next collection.
    let base = u64::try_from(GC_BASE_BYTES).expect("1 MiB fits u64");
    assert_eq!(
        tiered_merge(&[base; 8]).expect("the fold merges"),
        vec![4 * base, 4 * base],
        "8 base batches fold into two tier-1 segments"
    );
    assert_eq!(
        tiered_merge(&[base; 16]).expect("the fold merges"),
        vec![16 * base],
        "16 base batches fold through three tiers into one segment"
    );
    assert_eq!(
        tiered_merge(&[base; 3]).expect("the fold merges"),
        vec![base, base, base],
        "fewer than G batches never fold"
    );
}

#[test]
fn reap_unlinks_retired_segments_after_the_grace_period() {
    // §1.4: "retired segments unlinked after a grace period." Unlinking is a
    // deterministic schedule over an injected clock.
    let mut retired = vec![
        Retired {
            seg_id: 1,
            bytes: 100,
            retired_at: 10,
        },
        Retired {
            seg_id: 2,
            bytes: 200,
            retired_at: 14,
        },
    ];
    assert_eq!(reap(&mut retired, 12, 5), 0, "grace not elapsed yet");
    assert_eq!(reap(&mut retired, 15, 5), 1, "15 - 10 >= grace: unlink");
    assert_eq!(retired.len(), 1, "the younger segment stays retired");
    assert_eq!(retired[0].seg_id, 2);
}

#[test]
fn gc_schedule_is_clean_and_the_planted_omission_is_caught() {
    // §3.7: "Every invariant carries a planted-bug control beside it." The
    // honest schedule roots everything and reports zero violations; the
    // planted schedule omits one lease, and the store losing a record the
    // reference still holds is the caught bug.
    let honest = drive_collect(&gc_schedule());
    assert!(
        honest.violations.is_empty(),
        "a fully rooted collect must report zero violations, got {:?}",
        honest.violations
    );
    let planted = planted_root_omission();
    assert!(
        !planted.violations.is_empty(),
        "a root set that omits a live record must be caught"
    );
    assert!(
        planted
            .violations
            .iter()
            .any(|v| matches!(v, Violation::MissingCommitted)),
        "the omitted record must surface a MissingCommitted violation"
    );
}

#[test]
fn a_root_missing_from_the_store_reports_not_found() {
    // A root names a key that must be committed; an absent root is a bug at
    // the call site, reported — never guessed at.
    let mut store = MemoryStore::new();
    store.commit().expect("commit must succeed");
    let mut roots = Roots::new();
    roots.lease(Key::of(b"ghost"));
    assert_eq!(reachable(&store, &roots).unwrap_err(), Error::NotFound);
    assert_eq!(collect(&mut store, &roots).unwrap_err(), Error::NotFound);
}

#[test]
fn collect_on_an_empty_store_is_a_noop() {
    let mut store = MemoryStore::new();
    store.commit().expect("commit must succeed");
    let roots = Roots::new();
    let collection = collect(&mut store, &roots).expect("collect must succeed");
    assert_eq!(collection.kept, 0);
    assert_eq!(collection.collected, 0);
    assert_eq!(collection.reclaimed, 0);
}

#[test]
fn the_collect_schedule_plants_no_violations_itself() {
    // The schedule the planted control reuses must be well-formed on its own.
    let ops = gc_schedule();
    assert!(ops.len() >= 8, "inserts, a commit, roots, collect, reads");
    assert!(matches!(ops.last(), Some(CollectOp::Read { .. })));
}
