//! W29 acceptance, macOS-leg decision half (`docs/ARCHITECTURE.md` §5,
//! Phase P6):
//!
//! > "**W29 · Real watcher + certificate no-op path · M · deps: W20 ·
//! >  NOT-STARTED.**
//! >  Deliverables: kqueue `EVFILT_VNODE` (macOS) / inotify `IN_CLOSE_WRITE`
//! >  (Linux) on the read-list; generation certificate; history-lost
//! >  full-sweep rule.
//! >  Acceptance: `m6_watch.rs` — save ⇒ generation++ ⇒ next build sees
//! >  delta; no-op build ≤0.5 ms p99 (REF class, recorded)."
//!
//! The Linux `inotify` leg and the certificate/no-op path are pinned by
//! `crates/smelt-cas/tests/m6_watch.rs`. The macOS leg — the real `kqueue`
//! `EVFILT_VNODE` backend §2.1 assigns ("register kqueue `EVFILT_VNODE`
//! (macOS) / inotify `IN_CLOSE_WRITE` (Linux) on the hot file set") — is
//! decided here on every host, and the real `kevent` edge is executed by
//! `crates/smelt-cas/tests/m6_watch_macos.rs`, cfg-gated to the macos-14
//! lane (§6) — the same split the W18 `mach_vm_remap` leg uses
//! (`m3_macos_plan.rs` decides, `m3_macos.rs` executes).

use std::collections::HashMap;
use std::path::PathBuf;

use smelt_cas::{
    EV_ADD, EV_CLEAR, EV_ENABLE, EV_ERROR, EVFILT_VNODE, Error, KqueueDecision, KqueueRegistration,
    NOTE_DELETE, NOTE_RENAME, NOTE_WRITE, O_EVTONLY, decode_kevent,
};

/// The watched table a decode consults: fd → the path it was registered
/// with (the backend's own mapping).
fn watched(pairs: &[(i32, &str)]) -> HashMap<i32, PathBuf> {
    pairs
        .iter()
        .map(|(fd, path)| (*fd, PathBuf::from(path)))
        .collect()
}

#[test]
fn the_kqueue_registration_watches_vnode_write_events() {
    // §2.1: "macOS: kqueue with EVFILT_VNODE (delivery ~µs)". One vnode
    // watch per path, registered once: EV_ADD | EV_ENABLE to attach, and
    // EV_CLEAR so one save is one edge — the IN_CLOSE_WRITE parity the
    // plan's two-platform contract needs (§1.4 watches "the hot file set").
    let reg = KqueueRegistration::for_fd(7);
    assert_eq!(reg.ident(), 7, "the ident is the O_EVTONLY fd");
    assert_eq!(reg.filter(), EVFILT_VNODE);
    assert_eq!(reg.flags(), EV_ADD | EV_ENABLE | EV_CLEAR);
    assert_eq!(
        reg.fflags(),
        NOTE_WRITE | NOTE_DELETE | NOTE_RENAME,
        "the save event, plus the vanish pair that races history away"
    );
    assert_eq!(reg.data(), 0);
}

#[test]
fn the_o_evtonly_open_reads_nothing_writes_nothing() {
    // The watch fd must not perturb the watched file: O_EVTONLY is the
    // open-for-events-only mode (Darwin `sys/fcntl.h`), the read-write-free
    // open the plan's watcher needs.
    assert_eq!(O_EVTONLY, 0x0000_8000);
}

#[test]
fn the_decode_maps_a_save_to_the_watched_path() {
    // §1.4 2a: "on save of file F: generation++; map F → crate C". A
    // NOTE_WRITE event on a watched ident decodes to the save of the
    // watched path — the generation bump the Watcher applies per event.
    let table = watched(&[(7, "src/lib.rs")]);
    assert_eq!(
        decode_kevent(7, 0, NOTE_WRITE, &table).unwrap(),
        vec![KqueueDecision::Save {
            path: PathBuf::from("src/lib.rs"),
        }]
    );
}

#[test]
fn the_decode_maps_a_vanish_to_history_lost() {
    // §2.1: the "history lost" flag covers an "event overflow/race". A
    // watched path that is deleted or renamed is that race: the events
    // between the old and the new name are gone, so the coordinator must
    // run the one-time full stat sweep (git racy-clean rule).
    let table = watched(&[(7, "src/lib.rs")]);
    for vanish in [NOTE_DELETE, NOTE_RENAME] {
        assert_eq!(
            decode_kevent(7, 0, vanish, &table).unwrap(),
            vec![KqueueDecision::HistoryLost {
                path: PathBuf::from("src/lib.rs"),
            }],
            "fflags {vanish:#x} must mark history lost"
        );
    }
}

#[test]
fn the_decode_serves_the_save_before_its_vanish() {
    // fflags is a bitmask: one kevent can carry both the save that landed
    // and the rename that followed. The save decodes first — the generation
    // counts it — then the history-lost marker forces the sweep.
    let table = watched(&[(7, "src/lib.rs")]);
    assert_eq!(
        decode_kevent(7, 0, NOTE_WRITE | NOTE_RENAME, &table).unwrap(),
        vec![
            KqueueDecision::Save {
                path: PathBuf::from("src/lib.rs"),
            },
            KqueueDecision::HistoryLost {
                path: PathBuf::from("src/lib.rs"),
            },
        ]
    );
}

#[test]
fn a_registration_error_refuses_the_watch() {
    // kqueue returns a failed registration in the eventlist under EV_ERROR:
    // the backend must refuse the watch — Error::Io, never a silently
    // unwatched path (§0 environment honesty: degrade honestly).
    let table = watched(&[(7, "src/lib.rs")]);
    let error = decode_kevent(7, EV_ERROR, 0, &table).unwrap_err();
    assert!(matches!(error, Error::Io(_)));
}

#[test]
fn an_unwatched_ident_serves_no_decision() {
    // A kevent for an ident the table does not hold cannot name a path; it
    // carries no decision rather than a guessed one.
    let table = watched(&[(7, "src/lib.rs")]);
    assert_eq!(decode_kevent(9, 0, NOTE_WRITE, &table).unwrap(), Vec::new());
}

#[test]
fn a_quiet_fflags_serves_no_decision() {
    // Only the registered fflags produce decisions; anything else on the
    // vnode (e.g. NOTE_ATTRIB) is not a save and not a vanish.
    let table = watched(&[(7, "src/lib.rs")]);
    assert_eq!(decode_kevent(7, 0, 0, &table).unwrap(), Vec::new());
    assert_eq!(
        decode_kevent(7, 0, 0x0000_0008, &table).unwrap(),
        Vec::new(),
        "NOTE_ATTRIB is neither a save nor a vanish"
    );
}
