//! Refinement tests: incremental commits equal build-from-nothing.
//!
//! These pin the plan's §3.6 invariant 2 and the §4.2 per-milestone shipping
//! line, quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! §3.6 invariant 2:
//! > "**Incremental build == build-from-nothing** (byte-identical, under both
//! >  under- and over-invalidation)."
//!
//! §4.2:
//! > "**Each milestone ships:** one reference model, one refinement test
//! >  (incremental == from-scratch), one planted-bug control, one
//! >  byte-identity check."
//!
//! The store-layer reading of invariant 2: the committed tip a store serves
//! after any commit schedule is byte-identical to the tip a store commits
//! from nothing, whenever the two end with the same live record set — the
//! result depends only on the final staged set, never on how many
//! generations it took to get there.
//!
//! - *Under-invalidation*: a first generation carries a strict subset of the
//!   final set (the scheduler missed inputs); the next generation carries
//!   the rest. The final tip must still equal the from-scratch tip.
//! - *Over-invalidation*: a first generation stages a wrong intermediate
//!   value for a key (the red of red-green); a later generation corrects it.
//!   Content-addressed keys cannot stage a wrong value at all —
//!   [`Store::insert`](smelt_cas::Store::insert) rejects it — so the wrong
//!   value rides a non-content-addressed tag, exactly how recorded outputs
//!   (read-lists, test results) can legitimately change between generations.
//!
//! The reference model guards every step: its committed map and the store's
//! served map must agree after each generation, under every schedule.
//! Every backend runs the schedules: the RAM reference, the durable file
//! backend, and the §1.3 mapped arena.

use std::fs;
use std::path::PathBuf;

use smelt_cas::{ARENA_OFF, Key, MemoryStore, ReferenceModel, Store, Tag};

const BLOB: u16 = Tag::Blob.pack(false);
const RESULT: u16 = Tag::TestResult.pack(false);

fn scratch_dir(label: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "smelt-cas-refinement-{label}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

/// Eight content-addressed records, the "workspace" every build produces.
fn corpus() -> Vec<(Key, Vec<u8>)> {
    (0..8)
        .map(|i| {
            let bytes = format!("record-{i}").into_bytes();
            (Key::of(&bytes), bytes)
        })
        .collect()
}

/// The tip segment bytes: everything after the head, once compaction has
/// dropped history. This is what "byte-identical" compares.
fn tip(bytes: &[u8]) -> &[u8] {
    &bytes[ARENA_OFF..]
}

/// The corrected recorded output: what the over-invalidation schedule ends
/// with, and what its from-scratch baseline stages directly.
fn corrected_result() -> (Key, Vec<u8>) {
    (
        Key::domain("smelt refinement", &[b"test-result"]),
        b"verdict: green".to_vec(),
    )
}

/// From-scratch baseline for the under-invalidation schedule: one generation
/// carries the whole corpus, nothing else.
fn from_scratch<S: Store>(store: &mut S, model: &mut ReferenceModel, corpus: &[(Key, Vec<u8>)]) {
    for (key, bytes) in corpus {
        store.insert(*key, BLOB, bytes).unwrap();
        model.insert(*key, BLOB, bytes);
    }
    store.commit().unwrap();
    model.commit();
}

/// From-scratch baseline for the over-invalidation schedule: one generation
/// carries the corpus plus the corrected recorded output.
fn from_scratch_with_result<S: Store>(
    store: &mut S,
    model: &mut ReferenceModel,
    corpus: &[(Key, Vec<u8>)],
) {
    let (key, corrected) = corrected_result();
    store.insert(key, RESULT, &corrected).unwrap();
    model.insert(key, RESULT, &corrected);
    from_scratch(store, model, corpus);
}

/// Under-invalidation: generation 1 carries a strict subset, generation 2
/// the rest.
fn under_invalidated<S: Store>(
    store: &mut S,
    model: &mut ReferenceModel,
    corpus: &[(Key, Vec<u8>)],
) {
    let (head, tail) = corpus.split_at(3);
    for (key, bytes) in head {
        store.insert(*key, BLOB, bytes).unwrap();
        model.insert(*key, BLOB, bytes);
    }
    store.commit().unwrap();
    model.commit();
    for (key, bytes) in tail {
        store.insert(*key, BLOB, bytes).unwrap();
        model.insert(*key, BLOB, bytes);
    }
    store.commit().unwrap();
    model.commit();
}

/// Over-invalidation: generation 1 stages a wrong intermediate value for a
/// recorded-output key and commits it; generation 2 corrects the value and
/// carries the full corpus. The store must serve only the corrected value.
fn over_invalidated<S: Store>(
    store: &mut S,
    model: &mut ReferenceModel,
    corpus: &[(Key, Vec<u8>)],
) {
    let stale_key = Key::domain("smelt refinement", &[b"test-result"]);
    let stale = b"verdict: red".to_vec();
    store.insert(stale_key, RESULT, &stale).unwrap();
    model.insert(stale_key, RESULT, &stale);
    store.commit().unwrap();
    model.commit();

    let corrected = b"verdict: green".to_vec();
    store.insert(stale_key, RESULT, &corrected).unwrap();
    model.insert(stale_key, RESULT, &corrected);
    for (key, bytes) in corpus {
        store.insert(*key, BLOB, bytes).unwrap();
        model.insert(*key, BLOB, bytes);
    }
    store.commit().unwrap();
    model.commit();
}

/// After every generation, the store must serve exactly what the reference
/// model committed, and the wrong intermediate value must be gone.
fn check_model<S: Store>(store: &S, model: &ReferenceModel, stale_key: Option<&Key>) {
    assert_eq!(
        store.len(),
        model.len(),
        "the store serves the model's committed set"
    );
    for (key, want) in model.iter() {
        let served = store
            .get(&key)
            .unwrap()
            .unwrap_or_else(|| panic!("key {key:?} must be served"));
        assert_eq!(served.1, want, "served bytes must match the model");
    }
    if let Some(key) = stale_key {
        assert_eq!(
            store.get(key).unwrap().unwrap().1,
            b"verdict: green".to_vec(),
            "the corrected value replaces the wrong intermediate one"
        );
    }
}

#[test]
fn incremental_commits_equal_the_from_scratch_tip() {
    let corpus = corpus();
    let stale_key = Key::domain("smelt refinement", &[b"test-result"]);

    // Under-invalidation: the baseline stages the corpus in one generation.
    let mut straight = MemoryStore::new();
    let mut straight_model = ReferenceModel::new();
    from_scratch(&mut straight, &mut straight_model, &corpus);
    straight.compact().unwrap();
    let straight_bytes = straight.into_bytes();
    let straight_tip = tip(&straight_bytes).to_vec();

    let mut incremental = MemoryStore::new();
    let mut incremental_model = ReferenceModel::new();
    under_invalidated(&mut incremental, &mut incremental_model, &corpus);
    check_model(&incremental, &incremental_model, None);
    incremental.compact().unwrap();
    let incremental_bytes = incremental.into_bytes();
    assert_eq!(
        tip(&incremental_bytes),
        straight_tip.as_slice(),
        "under-invalidation must converge to the from-scratch tip"
    );

    // Over-invalidation: the baseline stages the corpus plus the corrected
    // output in one generation.
    let mut straight = MemoryStore::new();
    let mut straight_model = ReferenceModel::new();
    from_scratch_with_result(&mut straight, &mut straight_model, &corpus);
    straight.compact().unwrap();
    let straight_bytes = straight.into_bytes();
    let straight_tip = tip(&straight_bytes).to_vec();

    let mut over = MemoryStore::new();
    let mut over_model = ReferenceModel::new();
    over_invalidated(&mut over, &mut over_model, &corpus);
    check_model(&over, &over_model, Some(&stale_key));
    over.compact().unwrap();
    let over_bytes = over.into_bytes();
    assert_eq!(
        tip(&over_bytes),
        straight_tip.as_slice(),
        "over-invalidation must converge to the from-scratch tip"
    );
}

#[test]
fn refinement_holds_on_the_file_backend() {
    let corpus = corpus();
    let stale_key = Key::domain("smelt refinement", &[b"test-result"]);
    let dir = scratch_dir("file");

    let path = dir.join("straight-under.bin");
    let mut straight = smelt_cas::FileStore::create(&path).unwrap();
    let mut model = ReferenceModel::new();
    from_scratch(&mut straight, &mut model, &corpus);
    straight.compact().unwrap();
    straight.flush().unwrap();
    let straight_bytes = fs::read(&path).unwrap();
    let straight_tip = tip(&straight_bytes).to_vec();

    let path = dir.join("incremental.bin");
    let mut incremental = smelt_cas::FileStore::create(&path).unwrap();
    let mut incremental_model = ReferenceModel::new();
    under_invalidated(&mut incremental, &mut incremental_model, &corpus);
    check_model(&incremental, &incremental_model, None);
    incremental.compact().unwrap();
    incremental.flush().unwrap();
    let incremental_bytes = fs::read(&path).unwrap();
    assert_eq!(
        tip(&incremental_bytes),
        straight_tip.as_slice(),
        "the file backend's incremental tip is byte-identical"
    );

    let path = dir.join("straight-over.bin");
    let mut straight = smelt_cas::FileStore::create(&path).unwrap();
    let mut model = ReferenceModel::new();
    from_scratch_with_result(&mut straight, &mut model, &corpus);
    straight.compact().unwrap();
    straight.flush().unwrap();
    let straight_bytes = fs::read(&path).unwrap();
    let straight_tip = tip(&straight_bytes).to_vec();

    let path = dir.join("over.bin");
    let mut over = smelt_cas::FileStore::create(&path).unwrap();
    let mut over_model = ReferenceModel::new();
    over_invalidated(&mut over, &mut over_model, &corpus);
    check_model(&over, &over_model, Some(&stale_key));
    over.compact().unwrap();
    over.flush().unwrap();
    let over_bytes = fs::read(&path).unwrap();
    assert_eq!(
        tip(&over_bytes),
        straight_tip.as_slice(),
        "the file backend's over-invalidated tip is byte-identical"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[cfg(target_os = "linux")]
fn refinement_holds_on_the_mapped_backend() {
    let corpus = corpus();
    let stale_key = Key::domain("smelt refinement", &[b"test-result"]);
    let dir = scratch_dir("mapped");

    let path = dir.join("straight-under.bin");
    let mut straight = smelt_cas::MappedStore::create(&path).unwrap();
    let mut model = ReferenceModel::new();
    from_scratch(&mut straight, &mut model, &corpus);
    straight.compact().unwrap();
    straight.flush().unwrap();
    let straight_bytes = straight.to_bytes();
    let straight_tip = tip(&straight_bytes).to_vec();

    let path = dir.join("incremental.bin");
    let mut incremental = smelt_cas::MappedStore::create(&path).unwrap();
    let mut incremental_model = ReferenceModel::new();
    under_invalidated(&mut incremental, &mut incremental_model, &corpus);
    check_model(&incremental, &incremental_model, None);
    incremental.compact().unwrap();
    incremental.flush().unwrap();
    let incremental_bytes = incremental.to_bytes();
    assert_eq!(
        tip(&incremental_bytes),
        straight_tip.as_slice(),
        "the mapped arena's incremental tip is byte-identical"
    );

    let path = dir.join("straight-over.bin");
    let mut straight = smelt_cas::MappedStore::create(&path).unwrap();
    let mut model = ReferenceModel::new();
    from_scratch_with_result(&mut straight, &mut model, &corpus);
    straight.compact().unwrap();
    straight.flush().unwrap();
    let straight_bytes = straight.to_bytes();
    let straight_tip = tip(&straight_bytes).to_vec();

    let path = dir.join("over.bin");
    let mut over = smelt_cas::MappedStore::create(&path).unwrap();
    let mut over_model = ReferenceModel::new();
    over_invalidated(&mut over, &mut over_model, &corpus);
    check_model(&over, &over_model, Some(&stale_key));
    over.compact().unwrap();
    over.flush().unwrap();
    let over_bytes = over.to_bytes();
    assert_eq!(
        tip(&over_bytes),
        straight_tip.as_slice(),
        "the mapped arena's over-invalidated tip is byte-identical"
    );

    let _ = fs::remove_dir_all(&dir);
}
