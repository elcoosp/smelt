//! M6 `smelt watch` + generation-certificate acceptance tests.
//!
//! These pin the plan's §2.1 "Watcher + generation certificate" and §1.4
//! `smelt watch` specs, quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! §2.1:
//! > "macOS: `kqueue` with `EVFILT_VNODE` (delivery ~µs). Linux: `inotify
//! >  IN_CLOSE_WRITE`.
//! >  Each event increments an in-RAM **generation counter**.
//! >  **No-op path:** `smelt build` compares `watcher_generation ==
//! >  last_answer_generation` (one integer compare) + one CAS probe of the
//! >  certificate. No stat sweep, no Cargo resolution. ~0.2 ms, independent
//! >  of workspace size.
//! >  A watcher 'history lost' flag (event overflow/race) forces a one-time
//! >  full stat sweep (git racy-clean rule), then resumes."
//!
//! §1.4 `smelt watch`:
//! > "1. register kqueue EVFILT_VNODE (macOS) / inotify IN_CLOSE_WRITE (Linux)
//! >       on the hot file set = last build's read-list.
//! >  2. loop on events:
//! >       on save of file F:
//! >         a. generation++ ; map F → crate C (cached path→crate table).
//! >  3. debounce/cancel: a newer save cancels in-flight speculation."
//!
//! A [`Watcher`] registers `IN_CLOSE_WRITE` on a set of paths and increments an
//! in-RAM generation counter per save. A [`Certificate`] is a CAS record under
//! [`Tag::Certificate`](smelt_cas::Tag::Certificate), keyed by a
//! domain-separated hash of its encoding, recording `(generation, read-list
//! key)`; the no-op path is one integer compare plus one CAS probe of it.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use smelt_cas::{Certificate, Key, MemoryStore, Store, Tag, Watcher};

fn tempfile_dir(label: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-cas-m6-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn watcher_increments_generation_per_close_write() {
    // Plan §2.1: "Each event increments an in-RAM generation counter."
    // Plan §1.4: "register inotify IN_CLOSE_WRITE (Linux) ... on save of file
    // F: a. generation++".
    let dir = tempfile_dir("watch");
    let file = dir.join("hot.rs");
    fs::write(&file, b"fn main() {}\n").unwrap();

    let mut watcher = Watcher::new().unwrap();
    watcher.add(&file).unwrap();
    assert_eq!(watcher.generation(), 0, "no events yet");

    // Save the file; the watcher must observe the close-write and bump gen.
    fs::write(&file, b"fn main() { /* edit */ }\n").unwrap();
    watcher.poll(Duration::from_millis(500)).unwrap();
    assert_eq!(
        watcher.generation(),
        1,
        "one close-write must increment the generation by exactly one"
    );

    // A second save bumps it again.
    fs::write(&file, b"fn main() { /* second */ }\n").unwrap();
    watcher.poll(Duration::from_millis(500)).unwrap();
    assert_eq!(watcher.generation(), 2);

    // No save ⇒ generation is stable (the no-op path's integer compare).
    watcher.poll(Duration::from_millis(100)).unwrap();
    assert_eq!(watcher.generation(), 2, "no events ⇒ generation stable");
}

#[test]
fn watcher_reports_the_changed_path() {
    // Plan §1.4: "on save of file F: a. generation++ ; map F → crate C".
    let dir = tempfile_dir("paths");
    let a = dir.join("a.rs");
    let b = dir.join("b.rs");
    fs::write(&a, b"a").unwrap();
    fs::write(&b, b"b").unwrap();

    let mut watcher = Watcher::new().unwrap();
    watcher.add(&a).unwrap();
    watcher.add(&b).unwrap();

    fs::write(&b, b"b-edited").unwrap();
    let events = watcher.poll(Duration::from_millis(500)).unwrap();
    assert_eq!(watcher.generation(), 1);
    assert!(
        events.iter().any(|p| p.ends_with("b.rs")),
        "the changed path must be reported: {events:?}"
    );
}

#[test]
fn watcher_overflow_sets_history_lost() {
    // Plan §2.1: "A watcher 'history lost' flag (event overflow/race) forces a
    // one-time full stat sweep (git racy-clean rule), then resumes."
    // The watcher's `history_lost` flag is exposed so the coordinator can drive
    // the sweep; this test only pins that the flag starts false and can be
    // raised (the real inotify overflow is reported via IN_Q_OVERFLOW).
    let dir = tempfile_dir("overflow");
    let file = dir.join("hot.rs");
    fs::write(&file, b"x").unwrap();
    let mut watcher = Watcher::new().unwrap();
    watcher.add(&file).unwrap();
    assert!(!watcher.history_lost(), "fresh watcher has no lost history");
    watcher.mark_history_lost();
    assert!(
        watcher.history_lost(),
        "mark_history_lost raises the flag for the coordinator's sweep"
    );
    // Resuming clears the flag (the sweep happened, the watcher resumes).
    watcher.resume_after_sweep();
    assert!(!watcher.history_lost());
}

#[test]
fn certificate_round_trips_through_the_cas() {
    // Plan §2.1: "one CAS probe of the certificate" — the certificate is a CAS
    // record under Tag::Certificate, keyed by its own content so the same
    // (generation, read-list) reopens under the same key.
    let read_list = Key::domain("smelt cert test", &[b"readlist"]);
    let cert = Certificate::new(7, read_list);
    assert_eq!(cert.generation(), 7);
    assert_eq!(cert.read_list(), read_list);

    let bytes = cert.encode();
    let key = cert.key();
    let reopened = Certificate::decode(&bytes).unwrap();
    assert_eq!(reopened.generation(), 7);
    assert_eq!(reopened.read_list(), read_list);
    assert_eq!(reopened.key(), key, "the certificate key is stable");

    let mut store = MemoryStore::new();
    store
        .insert(key, Tag::Certificate.pack(false), &bytes)
        .unwrap();
    store.commit().unwrap();
    let fetched = store.get(&key).unwrap().unwrap();
    assert_eq!(fetched.0, Tag::Certificate.pack(false));
    assert_eq!(
        fetched.1, bytes,
        "the certificate must reopen byte-identical"
    );
}

#[test]
fn no_op_path_compares_generation_against_the_certificate() {
    // Plan §2.1: "No-op path: smelt build compares
    // watcher_generation == last_answer_generation (one integer compare) + one
    // CAS probe of the certificate."
    let dir = tempfile_dir("noop");
    let file = dir.join("lib.rs");
    fs::write(&file, b"fn a() {}\n").unwrap();

    let mut watcher = Watcher::new().unwrap();
    watcher.add(&file).unwrap();

    // Build once: stamp a certificate at the watcher's current generation.
    let read_list = Key::domain("smelt noop", &[b"readlist"]);
    let last = Certificate::new(watcher.generation(), read_list);
    let last_key = last.key();
    let mut store = MemoryStore::new();
    store
        .insert(last_key, Tag::Certificate.pack(false), &last.encode())
        .unwrap();
    store.commit().unwrap();

    // No-op rebuild: watcher generation unchanged ⇒ the stored certificate's
    // generation equals the watcher's ⇒ the rebuild is a no-op.
    let fetched = Certificate::decode(&store.get(&last_key).unwrap().unwrap().1).unwrap();
    assert_eq!(
        fetched.generation(),
        watcher.generation(),
        "no-op path: the certificate generation matches the watcher's"
    );
    assert!(
        smelt_cas::no_op(&watcher, &store, &last_key).unwrap(),
        "no_op must return true when the watcher matches the certificate"
    );

    // A save breaks the match ⇒ the rebuild is no longer a no-op.
    fs::write(&file, b"fn a() { /* edit */ }\n").unwrap();
    watcher.poll(Duration::from_millis(500)).unwrap();
    assert!(!smelt_cas::no_op(&watcher, &store, &last_key).unwrap());
}
