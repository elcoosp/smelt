//! W83 acceptance: coalesce rapid saves in the watch path.
//!
//! `drive_speculate` takes the debounce window as a parameter (virtual clock
//! units, the units `SpecOp::Settle` advances). Saves for one crate that
//! arrive inside the window collapse into one speculation for the newest
//! save — the older pending one is dropped, never queued twice — while a
//! save that arrives after the window starts its own speculation. A newer
//! save still cancels an in-flight session (§1.4 3), exactly as before.

use smelt_cas::{SPECULATE_STEPS, SpecOp, drive_speculate, speculation_key};

/// Two files that map to the same crate: one crate's edit burst can touch
/// more than one path.
const SAME_CRATE: &[(usize, usize)] = &[(0, 7), (1, 7)];

/// The coalescing window, in virtual clock units.
const WINDOW: u32 = 2;

#[test]
fn three_saves_inside_the_window_produce_one_speculation_for_the_newest() {
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Save { file: 1 },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: WINDOW + SPECULATE_STEPS,
        },
    ];
    let report = drive_speculate(SAME_CRATE, &ops, true, true, WINDOW);
    assert!(
        report.violations.is_empty(),
        "the coalesced schedule is honest: {:?}",
        report.violations
    );
    assert_eq!(
        report.sessions.len(),
        1,
        "three saves inside the window collapse into one speculation"
    );
    assert_eq!(
        report.sessions[0].started_gen, 3,
        "the newest save wins: the single session speculates generation 3"
    );
    assert!(
        report.sessions[0].completed,
        "the single session still completes"
    );
    assert_eq!(
        report.cancelled, 0,
        "coalesced saves never start a session only to cancel it"
    );
    assert_eq!(
        report.published,
        vec![(speculation_key(7, 3), smelt_cas::Tag::Metadata.pack(false))],
        "only the newest save's metadata record commits"
    );
    assert!(
        !report
            .published
            .iter()
            .any(|(key, _)| *key == speculation_key(7, 1) || *key == speculation_key(7, 2)),
        "the older pending saves are dropped, never speculated"
    );
}

#[test]
fn a_save_after_the_window_produces_a_second_speculation() {
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: WINDOW + SPECULATE_STEPS,
        },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: WINDOW + SPECULATE_STEPS,
        },
    ];
    let report = drive_speculate(SAME_CRATE, &ops, true, true, WINDOW);
    assert!(
        report.violations.is_empty(),
        "the split schedule is honest: {:?}",
        report.violations
    );
    assert_eq!(
        report.sessions.len(),
        2,
        "a save after the window starts its own speculation"
    );
    assert_eq!(
        report
            .sessions
            .iter()
            .map(|session| session.started_gen)
            .collect::<Vec<_>>(),
        vec![1, 2],
        "the first window speculates generation 1, the later save generation 2"
    );
    assert!(report.sessions.iter().all(|session| session.completed));
    assert_eq!(
        report.cancelled, 0,
        "nothing was in flight when the later save arrived"
    );
    assert!(
        report
            .published
            .iter()
            .any(|(key, _)| *key == speculation_key(7, 1)),
        "the first window's record commits"
    );
    assert!(
        report
            .published
            .iter()
            .any(|(key, _)| *key == speculation_key(7, 2)),
        "the later save's record commits"
    );
}

#[test]
fn a_newer_save_after_the_window_still_cancels_the_in_flight_speculation() {
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle { steps: WINDOW },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: WINDOW + SPECULATE_STEPS,
        },
    ];
    let report = drive_speculate(SAME_CRATE, &ops, true, true, WINDOW);
    assert!(
        report.violations.is_empty(),
        "the cancel is the honest §1.4 3 abort: {:?}",
        report.violations
    );
    assert_eq!(
        report.cancelled, 1,
        "the newer save cancels the in-flight generation-1 session"
    );
    assert_eq!(
        report.sessions.len(),
        1,
        "one session survives: the newest one"
    );
    assert_eq!(
        report.sessions[0].started_gen, 2,
        "the survivor speculates the newest edit"
    );
    assert!(report.sessions[0].completed);
    assert!(
        !report
            .published
            .iter()
            .any(|(key, _)| *key == speculation_key(7, 1)),
        "the cancelled session's record never stages (INV-05)"
    );
    assert!(
        report
            .published
            .iter()
            .any(|(key, _)| *key == speculation_key(7, 2)),
        "the fresh session's record commits"
    );
}

#[test]
fn a_save_inside_the_window_restarts_the_window_and_drops_the_older_pending() {
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle { steps: 1 },
        SpecOp::Save { file: 0 },
        SpecOp::Settle { steps: 1 },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: WINDOW + SPECULATE_STEPS,
        },
    ];
    let report = drive_speculate(SAME_CRATE, &ops, true, true, WINDOW);
    assert!(
        report.violations.is_empty(),
        "the trailing-window schedule is honest: {:?}",
        report.violations
    );
    assert_eq!(
        report.sessions.len(),
        1,
        "the three saves stay inside the trailing window"
    );
    assert_eq!(
        report.sessions[0].started_gen, 3,
        "the newest save replaces the pending one"
    );
    assert_eq!(
        report.cancelled, 0,
        "no pending save was ever started, so none was cancelled"
    );
}
