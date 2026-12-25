//! `smelt watch` speculate-on-save demo: save, cancel, settle, and hand a
//! build its already-done front-end.
//!
//! Mirrors §1.4 `smelt watch` steps 2a–3: a save bumps the generation and
//! starts a speculative front-end for the owning crate; a newer save cancels
//! the in-flight session (the CAS txn abort); four settle stages complete it;
//! and a build arriving afterwards serves the completed speculation warm —
//! "its front-end is already done".

use std::hint::black_box;

use smelt_cas::{
    SPECULATE_STEPS, SpecOp, SpecViolation, drive_speculate, planted_stale_serve, speculation_key,
};

fn main() {
    // The cached path→crate table of §1.4 2a: file 0 → crate 7.
    let owners = [(0_usize, 7_usize)];

    // A double save of the same file: the gen-1 session is cancelled, the
    // gen-2 session speculates the newest edit.
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    let report = drive_speculate(&owners, &ops, true, true, 0);
    println!(
        "double save: cancelled={} warm_hits={}",
        report.cancelled, report.warm_hits
    );
    for session in &report.sessions {
        println!(
            "  session crate={} started_gen={} completed={}",
            session.crate_id, session.started_gen, session.completed
        );
    }
    for (key, tag) in &report.published {
        println!("  published {key} (tag {tag})");
    }
    let fresh = speculation_key(7, 2);
    println!("  fresh record key: {fresh}");
    assert!(
        report.violations.is_empty(),
        "honest debounce: {:?}",
        report.violations
    );

    // The planted coordinator skips the cancel: the stale session completes
    // and the build serves it — the oracle must catch it.
    let planted = planted_stale_serve();
    println!("planted (no cancel): violations={:?}", planted.violations);
    assert!(planted.violations.contains(&SpecViolation::StaleServe));
    assert!(
        planted
            .violations
            .contains(&SpecViolation::CancelledVisible)
    );

    // The §1.4 2c hand-off: settle, then build — warm hit, no cold front-end.
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    let handoff = drive_speculate(&owners, &ops, true, true, 0);
    println!(
        "hand-off: warm_hits={} cold_frontends={}",
        handoff.warm_hits, handoff.cold_frontends
    );
    assert!(handoff.violations.is_empty(), "{:?}", handoff.violations);
    assert_eq!(handoff.warm_hits, 1);
    black_box(&handoff.published);
}
