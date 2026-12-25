//! W83 acceptance: the real `smelt watch` loop coalesces rapid saves.
//!
//! Saves for one crate that arrive inside the session's debounce window
//! collapse into one speculation for the newest save (the older pending
//! one is dropped, never queued twice); the real loop's default window is a
//! sensible debounce. The coalescing core itself is pinned by
//! `smelt-cas/tests/m9_w83_watch_coalesce.rs`.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this test
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::time::Duration;

use smelt::watch::WATCH_DEBOUNCE;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::fs;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::path::{Path, PathBuf};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt::watch::WatchSession;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_cas::Store;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_cas::{Tag, speculation_key};

/// The watcher's poll timeout: the save must surface within it.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const POLL: Duration = Duration::from_secs(5);

/// The idle worker's join timeout: one FE session compiles well inside it.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const SETTLE: Duration = Duration::from_secs(120);

/// The explicit coalescing window this fixture drives: long enough for the
/// writer thread's three saves to land inside it deterministically.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const WINDOW: Duration = Duration::from_millis(300);

#[test]
fn the_default_watch_window_is_a_sensible_debounce() {
    assert!(
        WATCH_DEBOUNCE >= Duration::from_millis(10),
        "the default window is not so short that rapid saves slip through: {WATCH_DEBOUNCE:?}"
    );
    assert!(
        WATCH_DEBOUNCE <= Duration::from_millis(500),
        "the default window stays imperceptible: {WATCH_DEBOUNCE:?}"
    );
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w83-watch-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, dir);
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn open_store(root: &Path) -> Box<dyn Store> {
    Box::new(
        smelt_cas::FileStore::open(&smelt::watch::records_store_path(root))
            .expect("the records store opens"),
    )
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn rapid_saves_inside_the_window_collapse_into_one_speculation() {
    let dir = scratch("coalesce");
    copy_fixture_into(&dir);
    let mut session =
        WatchSession::start_at_with_debounce(&dir, WINDOW).expect("the cold start answers");
    let libb_source = dir.join("libb/src/lib.rs");

    // Three saves inside the window: the first lands before the poll; the
    // writer thread lands the second and third while the loop drains the
    // coalescing window.
    fs::write(&libb_source, "pub fn doubled() -> i32 { 1 * 2 }\n").unwrap();
    let writer_source = libb_source.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        fs::write(&writer_source, "pub fn doubled() -> i32 { 2 * 2 }\n").unwrap();
        std::thread::sleep(Duration::from_millis(40));
        fs::write(&writer_source, "pub fn doubled() -> i32 { 3 * 2 }\n").unwrap();
    });
    let cycle = session
        .poll_and_speculate(POLL)
        .expect("the watch cycle runs")
        .expect("the watcher delivered the saves");
    writer.join().unwrap();

    assert_eq!(
        cycle.generation, 3,
        "every save still bumps the generation (§1.4 2a)"
    );
    assert_eq!(
        cycle.cancelled, 0,
        "coalesced saves never start a speculation only to cancel it"
    );
    assert_eq!(cycle.package.as_deref(), Some("libb"));

    // One speculation for the whole burst, and it speculates the newest save.
    let turns = session.settle(SETTLE).expect("the idle worker settles");
    assert_eq!(
        turns.iter().filter(|turn| turn.completed).count(),
        1,
        "one speculation for the whole save burst"
    );
    assert_eq!(
        turns[0].generation, 3,
        "the single speculation is the newest save's"
    );

    let store = open_store(&dir);
    let libb = session.crate_index("libb").expect("libb is in the table");
    assert!(
        store
            .get(&speculation_key(libb, 3))
            .expect("the store reads")
            .is_some(),
        "the newest save's record committed"
    );
    assert!(
        store
            .get(&speculation_key(libb, 1))
            .expect("the store reads")
            .is_none(),
        "the dropped pending save was never speculated"
    );
    assert!(
        store
            .get(&speculation_key(libb, 2))
            .expect("the store reads")
            .is_none(),
        "the dropped pending save was never speculated"
    );
    assert_eq!(
        store
            .get(&speculation_key(libb, 3))
            .expect("the store reads")
            .map(|(tag, _)| tag),
        Some(Tag::Metadata.pack(false)),
        "the record carries Tag::Metadata"
    );
    fs::remove_dir_all(&dir).unwrap();
}
