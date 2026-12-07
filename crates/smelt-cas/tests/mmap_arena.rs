//! Mapped-arena acceptance tests: the §1.3 one-mapping store backend.
//!
//! These pin the plan's §1.3 shared address-space topology and the §2.3.6
//! open-path page-fault levers, quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! §1.3:
//! > "One `memfd_create("smelt-cas", MFD_CLOEXEC)` is `ftruncate`'d to the CAS
//! >  size and `mmap(MAP_SHARED)`'d into the coordinator and every worker at
//! >  spawn (fd inheritance — no `SCM_RIGHTS` chatter). The CAS index,
//! >  segments, chunk store, and the incremental dir all live in this one
//! >  mapping."
//!
//! §2.3.6:
//! > "Page-fault storms killed: `madvise(MADV_WILLNEED)` + `MAP_POPULATE` on
//! >  CAS segments at open; `MADV_HUGEPAGE` on image/arena reservations;
//! >  pre-touch hot index pages."
//!
//! `filemap.rs` deferred exactly this seam: "an `mmap`-backed file is the
//! §1.3 optimization, deferred until the bounds harness of M6 measures it."
//! The M6 bounds harness exists, so [`MappedStore`] lands it: the engine's
//! arena is one `MAP_SHARED` file mapping — the head, the index, and the
//! segments all live in the mapping, commit appends through it, `flush` is
//! `msync`, and open maps the file in place instead of reading it into RAM.
//!
//! The first test pins the acceptance criterion: commit, flush, and reopen
//! through one mapping serve exactly what the RAM engine committed, and the
//! mapping's bytes are byte-identical to the arena every other backend
//! writes. The planted control re-runs the §2.2.1 flip commit through the
//! mapping with the newest slot's CRC torn: recovery must roll back to the
//! prior generation, never serve wrong bytes (§3.6 invariant 5).
//!
//! The mapping seam is Linux (`mmap`/`madvise`/`msync` are the §1.3 levers),
//! so these tests are compiled only there — the same host policy `watch.rs`
//! applies to its inotify backend.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::PathBuf;

use smelt_cas::{ARENA_OFF, Key, MappedStore, MemoryStore, ReferenceModel, Store, Tag};

const BLOB: u16 = Tag::Blob.pack(false);

fn scratch_dir(label: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-cas-mapped-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn body(label: &[u8]) -> Vec<u8> {
    let mut bytes = label.to_vec();
    bytes.resize(bytes.len().max(64), b'.');
    bytes
}

#[test]
fn one_mapping_serves_commit_flush_and_reopen() {
    // Plan: "The CAS index, segments, chunk store, and the incremental dir
    // all live in this one mapping."
    let dir = scratch_dir("roundtrip");
    let path = dir.join("cas.bin");
    let mut store = MappedStore::create(&path).unwrap();
    let mut model = ReferenceModel::new();
    for label in [b"alpha".as_slice(), b"beta", b"gamma"] {
        let bytes = body(label);
        let key = Key::of(&bytes);
        store.insert(key, BLOB, &bytes).unwrap();
        model.insert(key, BLOB, &bytes);
    }
    let generation = store.commit().unwrap();
    model.commit();
    assert!(generation >= 1);
    store.flush().unwrap();

    // The mapping's bytes are the store's bytes: byte-identical to the RAM
    // engine's arena for the same record set, and to what the file holds.
    let mapped_bytes = store.to_bytes();
    let mut ram = MemoryStore::new();
    for label in [b"alpha".as_slice(), b"beta", b"gamma"] {
        let bytes = body(label);
        ram.insert(Key::of(&bytes), BLOB, &bytes).unwrap();
    }
    ram.commit().unwrap();
    assert_eq!(
        mapped_bytes,
        ram.into_bytes(),
        "the mapped arena and the RAM arena must be byte-identical"
    );
    assert_eq!(
        fs::metadata(&path).unwrap().len(),
        u64::try_from(mapped_bytes.len()).unwrap(),
        "the file must be exactly the CAS size the mapping covers"
    );
    assert_eq!(fs::read(&path).unwrap(), mapped_bytes);

    // Reopen: a fresh mapping serves the committed generation.
    let reopened = MappedStore::open(&path).unwrap();
    assert_eq!(reopened.generation(), generation);
    assert_eq!(reopened.len(), model.len());
    for (key, want) in model.iter() {
        let got = reopened.get(&key).unwrap().expect("key must reopen");
        assert_eq!(got.1, want);
    }
    assert!(!reopened.contains(&Key::of(b"absent")).unwrap());
    drop(reopened);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn open_ftruncates_a_short_file_to_the_cas_size() {
    // Plan: "`ftruncate`'d to the CAS size ... `mmap(MAP_SHARED)`'d".
    let dir = scratch_dir("grow");
    let path = dir.join("cas.bin");
    fs::write(&path, vec![0xA5_u8; 100]).unwrap();

    let mut store = MappedStore::open(&path).unwrap();
    assert!(store.is_empty(), "a head-only file reopens empty");
    assert_eq!(store.generation(), 0);

    // Commit grows the file to the mapping: the CAS size tracks the segments.
    let bytes = body(b"grow");
    store.insert(Key::of(&bytes), BLOB, &bytes).unwrap();
    store.commit().unwrap();
    let len = store.to_bytes().len();
    assert!(len > ARENA_OFF);
    store.flush().unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().len(),
        u64::try_from(len).unwrap(),
        "the file must be ftruncate'd to exactly the mapping length"
    );
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_torn_slot_rolls_back_to_the_prior_generation() {
    // Planted control (§3.7): "skipping the slot CRC must cause the oracle to
    // report WRONG_BYTES". Here the newest slot's CRC is torn through the
    // mapping; recovery must serve the prior generation, never wrong bytes.
    let dir = scratch_dir("tear");
    let path = dir.join("cas.bin");
    let mut store = MappedStore::create(&path).unwrap();

    let first = body(b"first");
    store.insert(Key::of(&first), BLOB, &first).unwrap();
    store.commit().unwrap();

    let second = body(b"second");
    store.insert(Key::of(&second), BLOB, &second).unwrap();
    store.commit().unwrap();

    // Tear the newest slot's CRC byte in the mapping itself.
    store.tear_active_slot_crc();

    // The torn generation's newest record is absent; the prior generation's
    // records are served whole: committed values or absence, never wrong
    // bytes (§3.6 invariant 5).
    assert!(
        store.get(&Key::of(&second)).unwrap().is_none(),
        "a torn generation must not serve its record"
    );
    let served_first = store
        .get(&Key::of(&first))
        .unwrap()
        .expect("the prior generation must still serve");
    assert_eq!(served_first.1, first);
    assert_eq!(store.len(), 1, "recovery rolls back one generation");
    drop(store);
    let _ = fs::remove_dir_all(&dir);
}
