//! M6 speculate-on-save acceptance tests.
//!
//! These pin the plan's §1.4 `smelt watch` steps 2a–3, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! > "2. loop on events:
//! >       on save of file F:
//! >         a. generation++ ; map F → crate C (cached path→crate table).
//! >         b. SPECULATE: re-outline + re-parse + re-typeck + MIR-lower the
//! >            edited item of C on an idle worker, OFF the command's path.
//! >         c. if a build/run command arrives, its front-end is already done.
//! >  3. debounce/cancel: a newer save cancels in-flight speculation (CAS txn
//! >     abort)."
//!
//! [`drive_speculate`](smelt_cas::drive_speculate) is the §3.7 sans-IO core for
//! those steps: saves bump the generation and start a speculative front-end for
//! the owning crate (four virtual stages — outline, parse, typeck, MIR-lower),
//! a build arriving after a completed speculation serves it warm (§1.4 2c),
//! and a newer save cancels the in-flight session so its output never reaches
//! the CAS (§1.4 3). The two planted controls prove the checks have teeth.

use smelt_cas::{
    SPECULATE_STEPS, SpecOp, SpecViolation, Tag, drive_speculate, planted_rebuild,
    planted_stale_serve, speculate_debounce_schedule, speculate_schedule, speculation_key,
};

/// The cached path→crate table of §1.4 2a: file 0 belongs to crate 7, file 1
/// to crate 9. (Files are schedule-local indexes standing in for paths.)
const OWNERS: &[(usize, usize)] = &[(0, 7), (1, 9)];

#[test]
fn newer_save_cancels_in_flight_speculation() {
    // Plan §1.4 step 3: "debounce/cancel: a newer save cancels in-flight
    // speculation (CAS txn abort)."
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(
        report.violations.is_empty(),
        "honest debounce must be clean: {:?}",
        report.violations
    );
    assert_eq!(report.cancelled, 1, "the gen-1 session must be cancelled");
    assert_eq!(
        report.sessions.len(),
        1,
        "one session survives: the gen-2 one"
    );
    assert_eq!(
        report.sessions[0].started_gen, 2,
        "the survivor speculates the newest edit"
    );
    assert!(report.sessions[0].completed, "the survivor completes");
    assert_eq!(
        report.warm_hits, 1,
        "the build serves the fresh session (§1.4 2c)"
    );
}

#[test]
fn build_serves_the_completed_speculation() {
    // Plan §1.4 step 2c: "if a build/run command arrives, its front-end is
    // already done."
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(report.violations.is_empty(), "{:?}", report.violations);
    assert_eq!(report.warm_hits, 1, "completed speculation is served warm");
    assert_eq!(
        report.cold_frontends, 0,
        "the build never redoes the front-end"
    );
}

#[test]
fn build_does_not_wait_for_in_flight_speculation() {
    // Plan §1.4 step 2b: speculation runs "OFF the command's path" — a build
    // arriving before completion computes its own front-end instead of
    // waiting, and the idle session keeps running.
    let ops = [SpecOp::Save { file: 0 }, SpecOp::Build];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(report.violations.is_empty(), "{:?}", report.violations);
    assert_eq!(
        report.cold_frontends, 1,
        "an unfinished session cannot be served"
    );
    assert_eq!(report.warm_hits, 0);
    assert!(
        !report.sessions[0].completed,
        "the session is still in flight"
    );

    // It completes afterwards, off the command path.
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Build,
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
    ];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(
        report.sessions[0].completed,
        "speculation finishes off-path"
    );
}

#[test]
fn speculation_completes_after_exactly_four_stages() {
    // Plan §1.4 step 2b: "re-outline + re-parse + re-typeck + MIR-lower" —
    // four stages, so a session needs exactly `SPECULATE_STEPS` settle steps.
    assert_eq!(SPECULATE_STEPS, 4);
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS - 1,
        },
        SpecOp::Build,
    ];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(
        !report.sessions[0].completed,
        "three of four stages are not a finished front-end"
    );
    assert_eq!(report.cold_frontends, 1);

    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(report.sessions[0].completed);
}

#[test]
fn planted_stale_serve_is_caught() {
    // The debounce fixture with the cancel lever off: the gen-1 session is not
    // cancelled, completes after the gen-2 save, and the build serves it —
    // exactly the stale serve §1.4 step 3 exists to prevent. A correct oracle
    // reports `StaleServe` (served generation 1 < the crate's generation 2)
    // and `CancelledVisible` (the superseded session's record committed).
    let report = planted_stale_serve();
    assert!(
        report.violations.contains(&SpecViolation::StaleServe),
        "serving a pre-save session must be caught: {:?}",
        report.violations
    );
    assert!(
        report.violations.contains(&SpecViolation::CancelledVisible),
        "the superseded session committed its output: {:?}",
        report.violations
    );
    // The honest lever setting on the same schedule is clean.
    let honest = speculate_debounce_schedule();
    assert!(
        honest.violations.is_empty(),
        "honest debounce: {:?}",
        honest.violations
    );
}

#[test]
fn planted_rebuild_is_caught() {
    // The hand-off fixture with the reuse lever off: the build redoes a
    // front-end whose speculation had already completed — the wasted work
    // §1.4 step 2c exists to eliminate. A correct oracle reports
    // `FrontendRedone`.
    let report = planted_rebuild();
    assert!(
        report.violations.contains(&SpecViolation::FrontendRedone),
        "redoing a speculated front-end must be caught: {:?}",
        report.violations
    );
    let honest = speculate_schedule();
    assert!(
        honest.violations.is_empty() && honest.cold_frontends == 0,
        "honest hand-off serves every completed speculation: {:?}",
        honest.violations
    );
}

#[test]
fn fresh_speculation_is_committed_as_metadata_and_stale_is_not() {
    // The CAS txn abort of §1.4 step 3, observed through the store: the fresh
    // session's metadata record is committed under its speculation key; the
    // cancelled gen-1 session's record is absent.
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    let fresh = speculation_key(7, 2);
    let metadata_tag = Tag::Metadata.pack(false);
    assert!(
        report
            .published
            .iter()
            .any(|(key, tag)| *key == fresh && *tag == metadata_tag),
        "speculated front-end output commits as front-end metadata: {:?}",
        report.published
    );
    assert!(
        !report
            .published
            .iter()
            .any(|(key, _)| *key == speculation_key(7, 1)),
        "the cancelled session's record must never be committed"
    );
}

#[test]
fn unmapped_save_is_flagged() {
    // Plan §1.4 step 2a: "map F → crate C (cached path→crate table)" — a save
    // the table cannot map is a violation, never a guessed crate.
    let ops = [SpecOp::Save { file: 99 }];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert_eq!(
        report.violations,
        vec![SpecViolation::UnmappedSave],
        "an unmapped save must be reported"
    );
}

#[test]
fn a_save_on_one_crate_does_not_cancel_another_crate_session() {
    // The debounce is per crate: saving crate 9's file must not touch crate
    // 7's in-flight speculation.
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Save { file: 1 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(report.violations.is_empty(), "{:?}", report.violations);
    assert_eq!(
        report.cancelled, 0,
        "different crates do not cancel each other"
    );
    assert_eq!(
        report.warm_hits, 2,
        "both builds' front-ends were already done"
    );
    assert_eq!(report.sessions.len(), 2);
}

#[test]
fn a_stale_completed_session_is_never_served() {
    // A completed session for crate 7 goes stale the moment crate 7's file is
    // saved again — even though the save restarts speculation, the *old*
    // record stays committed (content-addressed history). A build must serve
    // only the fresh one; the fixture drives the honest path, and the oracle
    // flags any serve whose generation is behind the crate's.
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    let report = drive_speculate(OWNERS, &ops, true, true, 0);
    assert!(
        report.violations.is_empty(),
        "the honest path serves only the fresh session: {:?}",
        report.violations
    );
    assert_eq!(report.warm_hits, 1, "one serve: the gen-2 session");
    let fresh = speculation_key(7, 2);
    assert!(
        report.published.iter().any(|(key, _)| *key == fresh),
        "the fresh session's record is committed: {:?}",
        report.published
    );
}

#[test]
fn reports_carry_the_schedule_shape() {
    let report = speculate_schedule();
    // The hand-off fixture: two crates, each saved, settled, and built.
    assert_eq!(report.sessions.len(), 2);
    assert!(report.sessions.iter().all(|s| s.completed));
    assert_eq!(
        report.warm_hits, 3,
        "crate 7 serves at both builds, crate 9 at the second"
    );
    assert_eq!(report.cold_frontends, 0);
    assert_eq!(report.cancelled, 0);
    assert_eq!(
        report.published.len(),
        2,
        "one metadata record per speculated crate"
    );
}

#[test]
fn the_record_round_trips_with_the_evidence_the_gate_vouches() {
    // The reuse gate's freshness vouch (§1.4 2c) reads the record's own
    // evidence: the outputs' content keys, the source reads, the
    // dependency metadata keys it compiled against, and the session shape
    // (profile + flags). Encoding and decoding must preserve all of it —
    // a record that lost a field would vouch on partial evidence.
    use std::path::PathBuf;

    use smelt_cas::{Key, Profile, SpeculationRecord};

    let record = SpeculationRecord {
        package: "liba".to_owned(),
        generation: 42,
        profile: Profile::Dev,
        flags: vec!["-Cdebug-assertions=no".to_owned()],
        outputs: vec![(
            PathBuf::from("/tmp/smelt-out/liba.rmeta"),
            Key::domain("smelt speculate test", &[b"rmeta"]),
        )],
        source_reads: vec![
            Key::domain("smelt speculate test", &[b"lib.rs"]),
            Key::domain("smelt speculate test", &[b"util.rs"]),
        ],
        dep_metadata: vec![(
            "libz".to_owned(),
            Key::domain("smelt speculate test", &[b"dep"]),
        )],
    };
    let bytes = record.encode();
    let decoded = SpeculationRecord::decode(&bytes).expect("the record decodes");
    assert_eq!(decoded, record, "the record round-trips field for field");
    assert_eq!(decoded.key(), record.key(), "the record key is stable");

    // A wrong magic or a truncated buffer is a decode error, never a
    // partial record (INV-05: torn bytes are reported, never served).
    assert!(SpeculationRecord::decode(b"XXXX").is_err());
    assert!(SpeculationRecord::decode(&bytes[..bytes.len() - 8]).is_err());
}

#[test]
fn the_head_names_the_freshest_record_under_its_own_domain() {
    // The head pointer is what an arriving build probes (§1.4 2c): one key
    // per package, naming the freshest record's CAS key. The head key is
    // domain-separated from the record keys, and the pointer round-trips.
    use smelt_cas::{speculation_head_decode, speculation_head_encode, speculation_head_key};

    let head_key = speculation_head_key("liba");
    let record_key = speculation_key(3, 12);
    assert_ne!(
        head_key, record_key,
        "a head pointer can never alias a record key"
    );
    assert_ne!(
        speculation_head_key("libb"),
        head_key,
        "heads are per-package"
    );
    let bytes = speculation_head_encode(&record_key);
    assert_eq!(
        speculation_head_decode(&bytes).expect("the head decodes"),
        record_key,
        "the head round-trips to the record key"
    );
    assert!(speculation_head_decode(b"XXXXtruncated").is_err());
}
