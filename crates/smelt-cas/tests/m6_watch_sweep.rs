//! The §2.1 history-lost full stat sweep (W29's "history-lost full-sweep
//! rule"), quoted from `docs/ARCHITECTURE.md` §2.1:
//!
//! > "A watcher 'history lost' flag (event overflow/race) forces a one-time
//! >  full stat sweep (git racy-clean rule), then resumes."
//!
//! The sweep is the no-op path's honesty fallback: when the event history
//! cannot be trusted, the coordinator re-derives the delta from the
//! filesystem itself instead of trusting (or inventing) a generation. These
//! tests pin the sans-IO decision core the coordinator drives:
//!
//! * every input the fresh stat pass shows changed surfaces as a save —
//!   including the git-racy case where the stat is identical but the bytes
//!   are not (the content check the racy-clean rule exists for);
//! * a vanished file is reported, never guessed into a save or a clean;
//! * a file the sweep cannot read (the stat-only fact) decides on its stat
//!   alone and is counted, never silently vouched;
//! * the §3.7 planted-bug control — a stat-only sweep that skips the
//!   content check — must be caught ([`SweepViolation::MissedSave`]), or
//!   the sweep has no teeth and the no-op path could serve stale answers.

use smelt_cas::{Key, SweepFile, SweepViolation, drive_sweep, planted_sweep_miss, sweep_schedule};

fn key(seed: u8) -> Key {
    Key::domain("smelt sweep test", &[&[seed]])
}

fn present(len: u64, seed: u8) -> SweepFile {
    SweepFile {
        len,
        key: Some(key(seed)),
    }
}

type Table = Vec<(usize, Option<SweepFile>)>;

#[test]
fn the_sweep_surfaces_exactly_what_the_events_lost() {
    // The fresh stat pass is the truth; the sweep's delta is everything the
    // remembered state cannot explain: the edited file (same stat, new
    // bytes — the racy case), the new file, and the vanished one.
    let remembered: Vec<(usize, SweepFile)> = vec![
        (0, present(16, 1)),
        (1, present(16, 2)),
        (2, present(24, 3)),
        (3, present(8, 4)),
    ];
    let fresh: Table = vec![
        (0, Some(present(16, 1))), // untouched
        (1, Some(present(16, 9))), // same stat, different bytes: the racy save
        (2, Some(present(24, 3))), // untouched
        (3, None),                 // vanished: reported, never guessed
        (4, Some(present(32, 5))), // new file: the events never named it
    ];
    let report = drive_sweep(&remembered, &fresh, false);
    assert_eq!(
        report.saves,
        vec![1, 4],
        "the racy save and the new file surface"
    );
    assert_eq!(report.vanished, vec![3], "the vanished file is reported");
    assert_eq!(report.clean, 2);
    assert_eq!(report.stat_only, 0);
    assert!(
        report.violations.is_empty(),
        "the honest sweep violates nothing: {:?}",
        report.violations
    );
}

#[test]
fn the_sweep_schedule_fixture_is_clean() {
    // The honest fixture: one edit, one new file, one vanish, decided from
    // the stat pass — zero violations, exact delta.
    let report = sweep_schedule();
    assert!(
        report.violations.is_empty(),
        "the honest fixture is clean: {:?}",
        report.violations
    );
    assert_eq!(report.saves.len(), 2);
    assert_eq!(report.vanished.len(), 1);
}

#[test]
fn a_stat_only_decision_is_counted_never_vouched() {
    // A file the sweep cannot read contributes a stat-only fact: equal
    // length decides clean (there is no better evidence), and the report
    // says so instead of claiming a content vouch. A permission race —
    // readable at the last sweep, unreadable now — is a save: the bytes
    // changed under the sweep's feet, possibly invisibly.
    let remembered: Vec<(usize, SweepFile)> = vec![
        (0, present(16, 1)),
        (1, SweepFile { len: 16, key: None }),
        (2, present(16, 2)),
    ];
    let fresh: Table = vec![
        (0, Some(present(16, 1))),
        (1, Some(SweepFile { len: 16, key: None })),
        (2, Some(SweepFile { len: 16, key: None })), // went unreadable: save
    ];
    let report = drive_sweep(&remembered, &fresh, false);
    assert_eq!(report.saves, vec![2], "the permission race is a save");
    assert_eq!(
        report.clean, 2,
        "the untouched and the stat-only-stable are clean"
    );
    assert_eq!(
        report.stat_only, 1,
        "the unreadable file is counted, not vouched"
    );
    assert!(report.violations.is_empty(), "{:?}", report.violations);
}

#[test]
fn the_planted_stat_only_sweep_misses_the_racy_save_and_is_caught() {
    // The §3.7 control: a sweep that decides on the stat alone skips the
    // content check the racy-clean rule names, so the same-stat-different-
    // bytes save is silenced — a correct oracle catches it
    // ([`SweepViolation::MissedSave`]) and the delta stays honest.
    let planted = planted_sweep_miss();
    assert!(
        planted
            .violations
            .contains(&SweepViolation::MissedSave { file: 1 }),
        "the racy save the stat-only sweep silenced must be caught: {:?}",
        planted.violations
    );
    assert!(
        !planted.saves.contains(&1),
        "the silenced save never reached the delta: {:?}",
        planted.saves
    );
}
