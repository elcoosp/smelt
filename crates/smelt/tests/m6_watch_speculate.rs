//! W30 acceptance (`docs/ARCHITECTURE.md` §5, Phase P6) — speculate-on-save
//! and the txn abort, quoted from the plan:
//!
//! > "**W30 · Speculate-on-save + txn abort · M · deps: W29, W14.**
//! >  Deliverables: idle-worker speculation of the edited item; newer save
//! >  cancels in-flight (CAS txn abort); command arrival finds FE done.
//! >  Acceptance: `m6_speculate.rs` — save-then-build latency shows FE
//! >  already complete; cancel leaves no partial state (INV-05)."
//!
//! The sans-IO core (`smelt_cas::drive_speculate`, `m6_speculate.rs`) pins
//! the contract; this file pins the REAL noun the core is gate evidence
//! for (§0, INV-07): the §1.4 `smelt watch` lifecycle over the real
//! seams — the real kernel watcher delivers the save, the cached
//! path→crate table maps it (§1.4 2a), the edited crate's front-end
//! session runs on a real idle `smelt-driver worker` process (§1.4 2b:
//! re-outline + re-parse + re-typeck + MIR-lower — the stock FE attempt,
//! the four stages the plan names), and its real record commits into the
//! records store under the core's [`speculation_key`] (§1.4 2c: a build
//! that arrives after completion serves it warm; a build that arrives
//! early computes its own front-end instead of waiting). A newer save
//! cancels the in-flight session — its record never stages, the §1.4 3
//! CAS txn abort (INV-05: cancel leaves no partial state) — and the
//! loop's own op log replays clean through the oracle.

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

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::fs;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::path::{Path, PathBuf};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::time::Duration;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt::watch::{ServeOutcome, WatchSession};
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

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m6-watch-{name}-{}", std::process::id()));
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

/// The records store the watch lifecycle publishes into — the same store
/// the build's generations live in (`smelt::watch::records_store_path`).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn open_store(root: &Path) -> Box<dyn Store> {
    Box::new(
        smelt_cas::FileStore::open(&smelt::watch::records_store_path(root))
            .expect("the records store opens"),
    )
}

/// The watcher seam is the real kernel backend (§2.1: inotify on this
/// lane; the W29 kqueue leg on macOS); the §1.4 lifecycle runs wherever
/// the watcher watches. The DST-only assertions run everywhere.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn watcher_is_real() -> bool {
    cfg!(target_os = "linux") || cfg!(target_os = "macos")
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_save_speculates_the_edited_crate_on_a_real_idle_worker() {
    let dir = scratch("speculate");
    copy_fixture_into(&dir);

    // The cold start: the session runs the §1.4 build lifecycle first —
    // the watcher's hot set and the path→crate table come from its answer.
    let mut session = WatchSession::start_at(&dir).expect("the cold start answers");
    assert_eq!(session.generation(), 0, "no save yet: generation 0");
    let libb_source = dir.join("libb/src/lib.rs");
    assert!(
        session.owners().contains_key(&libb_source),
        "the cached path→crate table maps the fixture's sources"
    );

    // §1.4 2a–b: the save bumps the generation, maps F → crate C through
    // the cached table, and speculates the edited crate's front-end on an
    // idle worker — a real `smelt-driver worker` process, off the command
    // path.
    fs::write(&libb_source, "pub fn doubled() -> i32 { 21 * 2 }\n").unwrap();
    let cycle = session
        .poll_and_speculate(POLL)
        .expect("the watch cycle runs")
        .expect("the watcher delivered the save");
    assert_eq!(cycle.changed, vec![libb_source.clone()]);
    assert_eq!(cycle.package.as_deref(), Some("libb"), "F maps to crate C");
    assert_eq!(cycle.generation, 1, "the save bumped the generation");
    assert_eq!(cycle.cancelled, 0, "nothing was in flight");
    assert!(
        cycle.frontend_stages == smelt_cas::SPECULATE_STEPS,
        "the idle worker runs the §1.4 2b stages"
    );

    // The idle session completes: its record commits under the core's
    // speculation key with the metadata tag, and the record's own output
    // (the FE session's .rmeta) exists on disk — the front-end really ran.
    let turns = session.settle(SETTLE).expect("the idle worker settles");
    assert_eq!(turns.len(), 1, "one session completed");
    assert_eq!(turns[0].package, "libb");
    assert_eq!(turns[0].generation, 1);
    assert!(turns[0].completed, "the FE session finished");
    assert!(
        turns[0].reads_sources >= 1,
        "the session's VFS recorded the source reads (INV-01)"
    );

    let store = open_store(&dir);
    let key = speculation_key(
        session.crate_index("libb").expect("libb is in the table"),
        cycle.generation,
    );
    let (tag, bytes) = store
        .get(&key)
        .expect("the store reads")
        .expect("the completed session's record committed");
    assert_eq!(
        tag,
        Tag::Metadata.pack(false),
        "the record carries Tag::Metadata"
    );
    let record = smelt::watch::SpeculationRecord::decode(&bytes).expect("the record decodes");
    assert_eq!(record.package, "libb");
    assert_eq!(record.generation, 1);
    for (output, key) in &record.outputs {
        let bytes = std::fs::read(output).expect("the FE session's output reads");
        assert_eq!(
            smelt_cas::Key::of(&bytes),
            *key,
            "the record vouches {} by its content key",
            output.display()
        );
    }

    // The command path was never blocked: the cold start's answer is
    // already rendered, and the cycle returned without waiting on the
    // worker (the wait happened in settle, the idle turn).
    let rendered = session.render();
    assert!(
        rendered.contains("libb: gen 1 front-end done"),
        "the ledger names the completed session: {rendered}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn command_arrival_after_completion_serves_the_front_end_warm() {
    // Plan §1.4 step 2c: "if a build/run command arrives, its front-end is
    // already done." After the session completed, the arriving build
    // serves the speculated front-end's record warm; before it completed,
    // the build computes its own front-end instead of waiting (§1.4 2b).
    let dir = scratch("warm");
    copy_fixture_into(&dir);
    let mut session = WatchSession::start_at(&dir).expect("the cold start answers");

    // A save that never settles: the build arriving mid-flight is cold.
    let libb_source = dir.join("libb/src/lib.rs");
    fs::write(&libb_source, "pub fn doubled() -> i32 { 5 * 2 }\n").unwrap();
    let cycle = session
        .poll_and_speculate(POLL)
        .expect("the watch cycle runs")
        .expect("the watcher delivered the save");
    let serve = session.build_arrives().expect("the build arrives");
    assert_eq!(
        serve.per_crate.get("libb"),
        Some(&ServeOutcome::Cold),
        "an unfinished session cannot be served: the build computes its own front-end"
    );
    assert_eq!(serve.warm_hits, 0);
    assert_eq!(serve.cold_frontends, 1);

    // The session completes off the command path (§1.4 2b: "OFF the
    // command's path" — the build above never waited for it).
    let turns = session.settle(SETTLE).expect("the idle worker settles");
    assert_eq!(turns.len(), 1);
    assert!(turns[0].completed, "the session finishes off-path");

    // The next arrival serves the fresh record warm (§1.4 2c).
    let serve = session.build_arrives().expect("the build arrives");
    assert_eq!(
        serve.per_crate.get("libb"),
        Some(&ServeOutcome::Warm),
        "the front-end is already done: the record serves warm"
    );
    assert_eq!(serve.warm_hits, 1);
    assert_eq!(serve.cold_frontends, 0);
    assert_eq!(
        serve.speculated_generation("libb"),
        Some(cycle.generation),
        "the warm serve is the fresh session, never a stale one"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_newer_save_cancels_the_in_flight_speculation_and_nothing_stages() {
    // Plan §1.4 step 3: "debounce/cancel: a newer save cancels in-flight
    // speculation (CAS txn abort)." The superseded session's record must
    // never reach the store (INV-05: cancel leaves no partial state);
    // only the fresh session's record commits.
    let dir = scratch("cancel");
    copy_fixture_into(&dir);
    let mut session = WatchSession::start_at(&dir).expect("the cold start answers");
    let libb_source = dir.join("libb/src/lib.rs");

    // Two saves of the same file before any settle: the gen-1 session is
    // cancelled, the gen-2 session speculates the newest edit.
    fs::write(&libb_source, "pub fn doubled() -> i32 { 1 * 2 }\n").unwrap();
    let first = session
        .poll_and_speculate(POLL)
        .expect("the watch cycle runs")
        .expect("the watcher delivered the save");
    fs::write(&libb_source, "pub fn doubled() -> i32 { 2 * 2 }\n").unwrap();
    let second = session
        .poll_and_speculate(POLL)
        .expect("the watch cycle runs")
        .expect("the watcher delivered the second save");
    assert_eq!(second.generation, first.generation + 1);
    assert_eq!(
        second.cancelled, 1,
        "the newer save cancelled the gen-1 session"
    );

    let turns = session.settle(SETTLE).expect("the idle worker settles");
    assert_eq!(
        turns.iter().filter(|turn| turn.completed).count(),
        1,
        "one session survives: the gen-2 one"
    );
    assert_eq!(
        turns[0].generation, 2,
        "the survivor speculates the newest edit"
    );

    // The txn abort, observed through the store: the cancelled session's
    // record is absent; the fresh one committed.
    let store = open_store(&dir);
    let libb = session.crate_index("libb").expect("libb is in the table");
    assert!(
        store
            .get(&speculation_key(libb, 1))
            .expect("the store reads")
            .is_none(),
        "the cancelled session's record must never be committed (INV-05)"
    );
    assert!(
        store
            .get(&speculation_key(libb, 2))
            .expect("the store reads")
            .is_some(),
        "the fresh session's record committed"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_loop_replays_clean_through_the_oracle_and_the_controls_have_teeth() {
    // INV-07: the core is gate evidence attached to the real noun. The
    // real lifecycle's op log replays through `drive_speculate` clean;
    // the cas module's planted controls prove the checks catch the two
    // failures the plan forbids (the stale serve, the redone front-end).
    let schedule = smelt_cas::drive_speculate(
        &[(0, 0)],
        &[
            smelt_cas::SpecOp::Save { file: 0 },
            smelt_cas::SpecOp::Settle {
                steps: smelt_cas::SPECULATE_STEPS,
            },
            smelt_cas::SpecOp::Build,
        ],
        true,
        true,
        0,
    );
    assert!(
        schedule.violations.is_empty(),
        "the honest hand-off replays clean: {:?}",
        schedule.violations
    );
    assert_eq!(schedule.warm_hits, 1);
    assert_eq!(schedule.cold_frontends, 0);

    let stale = smelt_cas::planted_stale_serve();
    assert!(
        stale
            .violations
            .contains(&smelt_cas::SpecViolation::StaleServe),
        "the stale serve is caught: {:?}",
        stale.violations
    );
    let rebuild = smelt_cas::planted_rebuild();
    assert!(
        rebuild
            .violations
            .contains(&smelt_cas::SpecViolation::FrontendRedone),
        "the redone front-end is caught: {:?}",
        rebuild.violations
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_session_replays_its_own_ops_clean_through_the_oracle() {
    // The real loop's op log — the saves, settles, and arrivals it actually
    // walked — replays through the §3.7 oracle with zero violations: the
    // real noun and the core agree on the §1.4 contract.
    let dir = scratch("replay");
    copy_fixture_into(&dir);
    let mut session = WatchSession::start_at(&dir).expect("the cold start answers");
    let libb_source = dir.join("libb/src/lib.rs");
    fs::write(&libb_source, "pub fn doubled() -> i32 { 3 * 2 }\n").unwrap();
    session
        .poll_and_speculate(POLL)
        .expect("the watch cycle runs")
        .expect("the watcher delivered the save");
    let serve = session.build_arrives().expect("the build arrives");
    assert_eq!(serve.cold_frontends, 1, "the in-flight build is cold");
    session.settle(SETTLE).expect("the idle worker settles");
    let serve = session.build_arrives().expect("the build arrives");
    assert_eq!(serve.warm_hits, 1, "the completed arrival is warm");

    let replay = session.oracle_replay();
    assert!(
        replay.violations.is_empty(),
        "the real loop's own ops satisfy the §1.4 contract: {:?}",
        replay.violations
    );
    assert_eq!(replay.warm_hits, 1, "the oracle saw the warm serve");
    assert_eq!(replay.cold_frontends, 1, "the oracle saw the cold arrival");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn watch_is_a_real_command_on_the_cli_surface() {
    // §1.1's seven commands, all real: `watch` no longer names its roadmap
    // row, the parser accepts it, and the lib entry renders a session.
    assert_eq!(
        smelt::cli::parse(&["smelt".into(), "watch".into()]),
        Ok(smelt::cli::Command::Watch)
    );
    assert_eq!(
        smelt::cli::Command::Watch.roadmap_row(),
        None,
        "the command is real: no roadmap row refuses it"
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_save_the_table_cannot_map_is_reported_never_guessed() {
    // The oracle's UnmappedSave rule at the real seam: a path outside the
    // cached table is an error naming the path, never a guessed crate.
    let dir = scratch("unmapped");
    copy_fixture_into(&dir);
    if !watcher_is_real() {
        return;
    }
    // The hot set arms over the workspace at start: the unmapped file
    // must exist (and then be saved) for its save to surface.
    let outside = dir.join("outside.txt");
    fs::write(&outside, "not a mapped source\n").unwrap();
    let mut session = WatchSession::start_at(&dir).expect("the cold start answers");
    fs::write(&outside, "an edit the table cannot map\n").unwrap();
    let error = session
        .poll_and_speculate(POLL)
        .expect_err("an unmapped save must be reported");
    assert!(
        error.to_string().contains("outside.txt"),
        "the error names the unmapped path: {error}"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn history_lost_session_sweeps_the_delta_the_events_could_not_deliver() {
    // Plan §2.1: "A watcher 'history lost' flag (event overflow/race) forces
    // a one-time full stat sweep (git racy-clean rule), then resumes." —
    // W29's "history-lost full-sweep rule" deliverable, at the real session
    // seam. A workspace holding an unreadable file (a `0600` secret) fails
    // one watch registration, so the session starts degraded — the §2.1
    // history-lost state — and its polls serve no events at all. The save
    // must still surface: the session's full stat sweep owns the delta.
    let dir = scratch("sweep");
    copy_fixture_into(&dir);
    // The unreadable file degrades one watch registration: the session's
    // watcher cannot arm over the whole hot set, so it starts history-lost.
    let notes = dir.join("notes.txt");
    fs::write(&notes, "a file this process cannot read again\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&notes).unwrap().permissions();
        perms.set_mode(0o000);
        fs::set_permissions(&notes, perms).unwrap();
    }

    let mut session = WatchSession::start_at(&dir).expect("the degraded cold start answers");
    assert!(
        !session.watch_is_real(),
        "the unreadable file degrades the watcher: history is lost"
    );

    // The save: no event can deliver it (the degraded backend serves
    // none), so the §2.1 sweep owns the delta — the generation bumps, the
    // cached table maps libb, and the idle worker speculates it.
    let libb_source = dir.join("libb/src/lib.rs");
    fs::write(&libb_source, "pub fn swept() -> i32 { 6 * 7 }\n").unwrap();
    let cycle = session
        .poll_and_speculate(POLL)
        .expect("the sweep cycle runs")
        .expect("the sweep surfaced the save the events lost");
    assert_eq!(
        cycle.changed,
        vec![libb_source.clone()],
        "the sweep names the save"
    );
    assert_eq!(
        cycle.generation, 1,
        "the sweep's save bumped the generation"
    );
    assert_eq!(cycle.package.as_deref(), Some("libb"), "F maps to crate C");

    let turns = session.settle(SETTLE).expect("the idle worker settles");
    assert_eq!(turns.len(), 1, "the swept save speculates");
    assert!(turns[0].completed, "the swept save's front-end finished");

    // The next idle turn sweeps clean: no save, no spurious delta.
    let idle = session
        .poll_and_speculate(POLL)
        .expect("the idle sweep runs");
    assert!(idle.is_none(), "a clean sweep answers no delta: {idle:?}");

    // A vanished file is reported as itself, never guessed into a save.
    fs::remove_file(&notes).expect("the unreadable file removes");
    let after_vanish = session
        .poll_and_speculate(POLL)
        .expect("the sweep after the vanish runs");
    assert!(
        after_vanish.is_none(),
        "a vanish is not a save: {after_vanish:?}"
    );

    // The swept saves are real saves: the loop's op log replays clean
    // through the §3.7 oracle (INV-07).
    let replay = session.oracle_replay();
    assert!(
        replay.violations.is_empty(),
        "the swept saves satisfy the §1.4 contract: {:?}",
        replay.violations
    );
    assert_eq!(replay.warm_hits, 0);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_arriving_build_serves_the_speculated_front_end_warm_at_the_reuse_gate() {
    // Plan §1.4 `smelt watch`, step 2c (W30's deliverable "command arrival
    // finds FE done"):
    //
    // > "c. if a build/run command arrives, its front-end is already done."
    //
    // The record-level hand-off (`build_arrives`) is one half of the seam;
    // this pins the other: the arriving build's own FE scheduling — the
    // two-phase scheduler's reuse gate (W14) — consults the speculation
    // records before it dispatches a front-end. The save edits `liba`,
    // whose metadata `libb`'s front-end consumes through the §2.3.4
    // bridge, so a warm-served `liba` FE whose bytes the bridge serves is
    // the full proof: the dependent compiles against the speculated
    // record's committed metadata.
    let dir = scratch("reuse-gate");
    copy_fixture_into(&dir);
    if !watcher_is_real() {
        return;
    }
    let mut session = WatchSession::start_at(&dir).expect("the cold start answers");

    // The save: liba's body edit maps to liba, and the idle worker
    // speculates its front-end (§1.4 2b).
    let liba_source = dir.join("liba/src/lib.rs");
    fs::write(&liba_source, "pub fn anchor() -> i32 {\n    84\n}\n").unwrap();
    let cycle = session
        .poll_and_speculate(POLL)
        .expect("the save cycle runs")
        .expect("the watcher delivered the save");
    assert_eq!(cycle.package.as_deref(), Some("liba"));
    let turns = session.settle(SETTLE).expect("the idle worker settles");
    assert_eq!(turns.len(), 1, "liba's front-end completed");
    assert!(turns[0].completed, "the speculation session succeeded");

    // The arriving build (§1.4 2c): the same lifecycle `smelt build` runs.
    let report = smelt::run::drive_build(&dir).expect("the arriving build answers");
    let fe_of = |package: &str| {
        report
            .trace
            .runs
            .iter()
            .find(|run| run.phase == smelt_cas::Phase::Fe && run.package == package)
            .unwrap_or_else(|| panic!("lib {package} has an FE run"))
    };
    let edited_fe = fe_of("liba");
    assert!(
        edited_fe.speculated,
        "liba's FE answered from the speculation record, not a worker"
    );
    assert!(!edited_fe.dispatched, "the warm serve dispatches nothing");
    let dependent_fe = fe_of("libb");
    assert!(
        !dependent_fe.speculated,
        "libb was never speculated: its FE computes itself"
    );
    assert!(
        report.trace.audit().violations.is_empty(),
        "the arriving build passes its own edge audit: {:?}",
        report.trace.audit().violations
    );
    assert!(
        dir.join("target/smelt/out/libliba.rlib").is_file(),
        "liba's rlib artifact of record landed"
    );

    // The warm-served build's records explain the next build: the no-op
    // path stays honest after a warm serve (INV-01).
    let again = smelt::run::drive_build(&dir).expect("the follow-up build answers");
    assert!(
        again.already_built,
        "the follow-up build is the no-op path: {}",
        again.already_built
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_newer_save_refuses_the_stale_record_at_the_reuse_gate() {
    // The core's `StaleServe` rule at the real gate: a record whose source
    // reads no longer match the current bytes is never served — a newer
    // save the settle never saw leaves the head pointing at a record the
    // arriving build's vouch must refuse.
    let dir = scratch("stale-gate");
    copy_fixture_into(&dir);
    if !watcher_is_real() {
        return;
    }
    let mut session = WatchSession::start_at(&dir).expect("the cold start answers");
    let liba_source = dir.join("liba/src/lib.rs");
    fs::write(&liba_source, "pub fn anchor() -> i32 {\n    84\n}\n").unwrap();
    session
        .poll_and_speculate(POLL)
        .expect("the save cycle runs")
        .expect("the watcher delivered the save");
    let turns = session.settle(SETTLE).expect("the idle worker settles");
    assert_eq!(turns.len(), 1);

    // A newer save, never settled: the head still names the gen-1 record.
    fs::write(&liba_source, "pub fn anchor() -> i32 {\n    7\n}\n").unwrap();
    let report = smelt::run::drive_build(&dir).expect("the arriving build answers");
    let edited_gate = report
        .trace
        .runs
        .iter()
        .find(|run| run.phase == smelt_cas::Phase::Fe && run.package == "liba")
        .expect("liba has an FE run");
    assert!(
        !edited_gate.speculated,
        "the stale record is refused at the reuse gate"
    );
    assert!(
        edited_gate.dispatched,
        "the refused FE computes itself on a worker"
    );
    assert!(
        report.trace.audit().violations.is_empty(),
        "the build passes its own audit: {:?}",
        report.trace.audit().violations
    );
    fs::remove_dir_all(&dir).unwrap();
}
