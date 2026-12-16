//! W29 acceptance, macOS-leg real edge (`docs/ARCHITECTURE.md` §5, Phase P6):
//!
//! > "**W29 · Real watcher + certificate no-op path · M · deps: W20 ·
//! >  NOT-STARTED.**
//! >  Deliverables: kqueue `EVFILT_VNODE` (macOS) / inotify `IN_CLOSE_WRITE`
//! >  (Linux) on the read-list; generation certificate; history-lost
//! >  full-sweep rule.
//! >  Acceptance: `m6_watch.rs` — save ⇒ generation++ ⇒ next build sees
//! >  delta; no-op build ≤0.5 ms p99 (REF class, recorded)."
//!
//! The fixture executes where its seam lives: the whole file is cfg-gated
//! to the macos-14 lane (§6) that runs the full gates, because the real
//! `kqueue`/`kevent` edge is that lane's surface — the same platform-gate
//! convention the W16–W19 fixtures follow, and the same split the W18
//! `mach_vm_remap` leg uses (`m3_macos_plan.rs` decides on every host, this
//! file executes on macOS). The save ⇒ generation++ ⇒ delta acceptance the
//! plan pins runs here against the real syscall: one `write`/`close` per
//! save is one `EVFILT_VNODE` `NOTE_WRITE` edge under `EV_CLEAR`.

#![cfg(target_os = "macos")]

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use smelt_cas::Watcher;

/// A scratch file watched for close-write events.
fn watched_file(dir: &std::path::Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, b"v0").expect("the watched file is written");
    path
}

fn save(path: &std::path::Path, body: &[u8]) {
    let mut file = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .expect("open for save");
    file.write_all(body).expect("write the save");
}

#[test]
fn a_save_bumps_the_generation_and_reports_the_path() {
    // The W29 acceptance: "save ⇒ generation++ ⇒ next build sees delta" —
    // on the real kqueue edge.
    let dir = std::env::temp_dir().join("smelt-m6-watch-macos");
    std::fs::create_dir_all(&dir).expect("the scratch dir");
    let path = watched_file(&dir, "liba.rs");

    let mut watcher = Watcher::new().expect("the kqueue descriptor opens");
    watcher.add(&path).expect("the vnode watch registers");

    assert_eq!(
        watcher.poll(Duration::from_millis(200)).unwrap(),
        Vec::<PathBuf>::new(),
        "a quiet watcher serves no events"
    );
    assert_eq!(watcher.generation(), 0);
    assert!(!watcher.history_lost());

    save(&path, b"v1");
    let changed = watcher.poll(Duration::from_millis(2_000)).unwrap();
    assert_eq!(changed, vec![path.clone()], "one save is one edge");
    assert_eq!(watcher.generation(), 1, "save ⇒ generation++");

    // A second save bumps again: the coordinator's next build sees delta.
    save(&path, b"v2");
    let changed = watcher.poll(Duration::from_millis(2_000)).unwrap();
    assert_eq!(changed, vec![path.clone()]);
    assert_eq!(watcher.generation(), 2);
}

#[test]
fn a_vanished_path_marks_history_lost() {
    // The §2.1 race: a watched path that disappears loses the events
    // between the names — NOTE_DELETE must force the one-time full stat
    // sweep instead of a generation the no-op path would trust.
    let dir = std::env::temp_dir().join("smelt-m6-watch-macos-vanish");
    std::fs::create_dir_all(&dir).expect("the scratch dir");
    let path = watched_file(&dir, "libb.rs");

    let mut watcher = Watcher::new().expect("the kqueue descriptor opens");
    watcher.add(&path).expect("the vnode watch registers");

    std::fs::remove_file(&path).expect("the watched path vanishes");
    let _ = watcher.poll(Duration::from_millis(2_000)).unwrap();
    assert!(
        watcher.history_lost(),
        "a vanished watch is the history-lost race"
    );
    // The §2.1 rule: the coordinator sweeps once, then resumes.
    watcher.resume_after_sweep();
    assert!(!watcher.history_lost());
}
