//! M4 acceptance: the `smelt gc` command and the §2.2.6 lease protocol.
//!
//! Row M4 of `docs/ARCHITECTURE.md` §4.2 assigns §5 order W24 the CLI half
//! of the gc row (the cas collection core landed with the baseline audit).
//! The gate this file pins, quoted from the order:
//!
//! > "`m4_gc_cli.rs` — live lease protects its roots (INV-10 control: drop
//! >  a lease root ⇒ detector); retired segments reaped after grace; gc
//! >  never blocks a concurrent build (latency assertion)."
//!
//! The lease protocol is §2.2.6's, quoted verbatim:
//!
//! > "Each live command writes `run/leases/<pid>.lease` = `{ generation,
//! >  roots: [Key] }` (its answer's read-list) at answer time, removes it
//! >  at exit; a stale lease (pid dead, verified by `kill(pid,0)`) is
//! >  reapable."
//!
//! The tests invoke the real `smelt` binary (`CARGO_BIN_EXE_smelt`) for
//! the builds and the argv surface, and drive the command's library edge
//! (`smelt::gc`) for the assertions a subprocess cannot carry back. Two
//! real builds with a source edit between them make a superseded
//! generation real: the first generation's record is exactly the garbage
//! `smelt gc` reaps, and the lease root that protects it is exactly the
//! INV-10 control.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use smelt::gc::{self, GcLimits};
use smelt_cas::{FileStore, Key, Lease, Store};
use smelt_engine::generation_certificate;

/// Copy the checked-in CORPUS-2 fixture into a scratch workspace: builds
/// write `target/`, and the source fixture must stay pristine.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m4-gc-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, dir);
}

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

/// One real `smelt build` through the binary (real workers, real plugin).
fn build(root: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg("build")
        .current_dir(root)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A one-line body edit in `liba`: the second build's unit reruns, so the
/// first generation's record becomes superseded garbage.
fn edit_liba(root: &Path) {
    let source = root.join("liba/src/lib.rs");
    let text = fs::read_to_string(&source).unwrap();
    fs::write(&source, format!("{text}// gc-acceptance edit\n")).unwrap();
}

/// Whether the records store still serves `key`.
fn serves(root: &Path, key: &Key) -> bool {
    let store = FileStore::open(&root.join("target/smelt/records.cas")).unwrap();
    store.get(key).unwrap().is_some()
}

/// The lease file the protocol names: `run/leases/<pid>.lease` under the
/// root's `target/smelt` directory.
fn lease_path(root: &Path, pid: u32) -> PathBuf {
    gc::leases_dir(root).join(format!("{pid}.lease"))
}

/// A child process that is alive for the duration of a test.
fn live_child() -> std::process::Child {
    Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("the live lease holder spawns")
}

#[test]
fn gc_collects_superseded_generations_and_keeps_the_answer_of_record() {
    let root = scratch("collect");
    copy_fixture_into(&root);
    build(&root);
    let first = generation_certificate(&root)
        .unwrap()
        .expect("the first build commits a generation");
    edit_liba(&root);
    build(&root);
    let second = generation_certificate(&root)
        .unwrap()
        .expect("the second build commits a generation");
    assert_ne!(first.latest, second.latest, "a rerun commits a new record");

    let report = gc::run_with(&root, GcLimits::default()).unwrap();
    assert!(
        report.collected >= 1,
        "the superseded generation's record is collected: {report:?}"
    );
    assert!(
        !serves(&root, &first.latest),
        "the superseded answer is gone after collection"
    );
    assert!(
        serves(&root, &second.latest),
        "the answer of record survives collection"
    );
    assert!(
        serves(&root, &smelt_engine::generation_certificate_key(&root)),
        "the certificate pointer survives collection (the no-op path probes it)"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_live_lease_protects_its_roots_until_it_drops() {
    // INV-10's control direction, the plan's own wording: the lease
    // protects; dropping the lease root is the planted mutation the
    // collection must detect — the record it guarded is collected.
    let root = scratch("lease");
    copy_fixture_into(&root);
    build(&root);
    let first = generation_certificate(&root).unwrap().unwrap();
    edit_liba(&root);
    build(&root);

    let mut holder = live_child();
    let pid = holder.id();
    let lease = Lease {
        pid,
        generation: 1,
        roots: vec![first.latest],
    };
    fs::create_dir_all(gc::leases_dir(&root)).unwrap();
    fs::write(lease_path(&root, pid), lease.encode()).unwrap();

    gc::run_with(&root, GcLimits::default()).unwrap();
    assert!(
        serves(&root, &first.latest),
        "the live lease protects the superseded answer it roots (INV-10)"
    );

    // Drop the lease root: the detector direction. The pid dies, the lease
    // is stale, and the next collection reaps the file and the record.
    let _ = holder.kill();
    let _ = holder.wait();
    let report = gc::run_with(&root, GcLimits::default()).unwrap();
    assert_eq!(
        report.leases_stale, 1,
        "the dead pid's lease is reaped: {report:?}"
    );
    assert!(
        !lease_path(&root, pid).exists(),
        "the reaped lease file is unlinked"
    );
    assert!(
        !serves(&root, &first.latest),
        "with the lease dropped, the guarded record is collected"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_stale_lease_is_reaped_and_refused_ones_never_guess() {
    let root = scratch("stale");
    copy_fixture_into(&root);
    build(&root);
    let first = generation_certificate(&root).unwrap().unwrap();
    edit_liba(&root);
    build(&root);

    // A dead pid: the lease is stale the moment gc scans it.
    let mut dead = live_child();
    let dead_pid = dead.id();
    let _ = dead.kill();
    let _ = dead.wait();
    let lease = Lease {
        pid: dead_pid,
        generation: 1,
        roots: vec![first.latest],
    };
    fs::create_dir_all(gc::leases_dir(&root)).unwrap();
    fs::write(lease_path(&root, dead_pid), lease.encode()).unwrap();

    // A refused lease: bytes that do not decode are reported, never
    // guessed at — they protect nothing and are named in the report. Its
    // writer is a live pid (a dead pid's file is stale whatever its
    // bytes say).
    let mut refuser = live_child();
    let refused_pid = refuser.id();
    fs::write(lease_path(&root, refused_pid), b"not a lease").unwrap();

    let report = gc::run_with(&root, GcLimits::default()).unwrap();
    assert_eq!(
        report.leases_stale, 1,
        "the dead pid's lease is reaped: {report:?}"
    );
    assert_eq!(
        report.leases_refused, 1,
        "the malformed lease is refused, never honored: {report:?}"
    );
    assert!(
        !lease_path(&root, dead_pid).exists(),
        "the stale lease file is unlinked"
    );
    assert!(
        lease_path(&root, refused_pid).exists(),
        "a refused lease is left for its writer to clean up"
    );
    assert!(
        !serves(&root, &first.latest),
        "the stale lease protected nothing: the record is collected"
    );
    let _ = refuser.kill();
    let _ = refuser.wait();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn retired_segments_unlink_after_grace() {
    let root = scratch("retired");
    copy_fixture_into(&root);
    build(&root);
    edit_liba(&root);
    build(&root);

    // The first collection retires the pre-collection tip segment.
    gc::run_with(&root, GcLimits::default()).unwrap();
    let retired: Vec<PathBuf> = fs::read_dir(root.join("target/smelt"))
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name();
            let name = name.to_string_lossy();
            name.starts_with("records.cas.retired-")
                .then(|| root.join("target/smelt").join(name.as_ref()))
        })
        .collect();
    assert!(
        !retired.is_empty(),
        "a collection retires the replaced segment file"
    );

    // Inside the grace period (D-05: 60 s) the retired segment waits.
    gc::run_with(&root, GcLimits::default()).unwrap();
    let still: Vec<PathBuf> = retired
        .iter()
        .filter(|path| path.exists())
        .cloned()
        .collect();
    assert_eq!(
        still.len(),
        retired.len(),
        "a retired segment stays through its grace period"
    );

    // Grace elapsed: the next gc unlinks them.
    let expired = GcLimits {
        grace: Duration::ZERO,
    };
    gc::run_with(&root, expired).unwrap();
    assert!(
        retired.iter().all(|path| !path.exists()),
        "retired segments unlink once their grace period elapses"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gc_never_blocks_a_concurrent_build() {
    let root = scratch("concurrent");
    copy_fixture_into(&root);
    build(&root);
    let superseded = generation_certificate(&root).unwrap().unwrap();
    edit_liba(&root);

    // The concurrent build runs through real workers while gc collects.
    let mut rebuilding = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg("build")
        .current_dir(&root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the concurrent build spawns");
    let started = std::time::Instant::now();
    let report = gc::run_with(&root, GcLimits::default());
    let gc_elapsed = started.elapsed();
    let answer = rebuilding.wait().expect("the concurrent build finishes");
    let stderr = rebuilding
        .stderr
        .take()
        .map(|mut pipe| {
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut pipe, &mut buf).ok();
            String::from_utf8_lossy(&buf).into_owned()
        })
        .unwrap_or_default();
    assert_eq!(
        answer.code(),
        Some(0),
        "the concurrent build succeeds while gc collects: {stderr}"
    );
    let gc_report = report.expect("gc succeeds beside the build");
    assert!(
        gc_report.roots >= 1,
        "the collection rooted through the certificate pointer at minimum"
    );
    assert!(
        gc_elapsed < Duration::from_secs(30),
        "gc answers promptly beside a running build: {gc_elapsed:?}"
    );
    let latest = generation_certificate(&root).unwrap().unwrap();
    assert!(
        serves(&root, &latest.latest),
        "the concurrent build's answer of record survives"
    );
    // The superseded record may survive this pass (the concurrent writer's
    // merge resurrects what its engine still holds — §2.2.1's protocol is
    // never-lose, not never-reclaim); a quiet collection after the build
    // settles reaps it.
    for _ in 0..2 {
        if !serves(&root, &superseded.latest) {
            break;
        }
        gc::run_with(&root, GcLimits::default()).unwrap();
    }
    assert!(
        !serves(&root, &superseded.latest),
        "a quiet collection after the concurrent build reaps the superseded record"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_command_answers_the_argv_surface_and_the_exit_contract() {
    // A root with no committed generation: gc reports honest zero work.
    let root = scratch("argv");
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg("gc")
        .current_dir(&root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "gc on an empty root succeeds");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("smelt gc"),
        "the report names the command: {text}"
    );

    // §2.1's exit contract: store corruption exits 3, never a wrong byte.
    copy_fixture_into(&root);
    build(&root);
    let records = root.join("target/smelt/records.cas");
    let honest = fs::read(&records).unwrap();
    fs::write(&records, vec![0_u8; honest.len()]).unwrap();
    let error = gc::run_with(&root, GcLimits::default()).unwrap_err();
    assert!(
        error.is_corruption(),
        "a torn store is reported as corruption: {error}"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg("gc")
        .current_dir(&root)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(3),
        "the CLI maps store corruption to exit 3 (§2.1)"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_build_report_names_the_answer_the_certificate_points_at() {
    // W112: the build report carries the committed generation and answer
    // key so the CLI can lease without re-opening the records store; both
    // must match the certificate and the checkout-answer read.
    let root = scratch("answer-key");
    copy_fixture_into(&root);
    let built = PathBuf::from(env!("CARGO_BIN_EXE_smelt"))
        .parent()
        .map(|dir| dir.join("smelt-driver"))
        .expect("the smelt binary names its target dir");
    let driver = root.join("smelt-driver");
    fs::copy(&built, &driver).expect("the driver binary copies");
    let request = smelt_engine::BuildRequest {
        root: root.clone(),
        workers: 1,
        driver: Some(driver),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    let report = smelt_engine::run_build(&request).expect("the build succeeds");
    let certificate = generation_certificate(&root).unwrap().unwrap();
    assert_eq!(
        report.answer_key, certificate.latest,
        "the report names the certificate's latest record"
    );
    let (generation, answer) = smelt_engine::checkout_answer(&root).unwrap().unwrap();
    assert_eq!(
        (generation, answer),
        (report.generation, report.answer_key),
        "the checkout answer matches the report"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_lease_guard_writes_at_answer_and_removes_at_exit() {
    // §2.2.6: the lease is `{ generation, roots }` under the writer's pid;
    // the guard is the answer-time write and the exit-time removal.
    let root = scratch("guard");
    let root_key = Key::of(b"the answer of record");
    let guard = gc::LeaseGuard::hold_at(&root, 7, vec![root_key]).unwrap();
    let path = lease_path(&root, std::process::id());
    assert!(path.exists(), "the guard writes the lease at answer time");
    let bytes = fs::read(&path).unwrap();
    let lease = Lease::decode(std::process::id(), &bytes).expect("the lease decodes");
    assert_eq!(lease.generation, 7, "the lease carries the generation");
    assert_eq!(lease.roots, vec![root_key], "the lease carries the roots");
    drop(guard);
    assert!(!path.exists(), "the guard removes the lease at exit");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn the_refused_command_is_real_after_w24() {
    // cli.rs refused `gc` with its roadmap row before W24; the row landed,
    // so the parser no longer names one and the dispatch runs the command.
    let command = smelt::parse(&[
        std::ffi::OsString::from("smelt"),
        std::ffi::OsString::from("gc"),
    ])
    .unwrap();
    assert_eq!(
        command.roadmap_row(),
        None,
        "`smelt gc` is real: no roadmap row owns it any more"
    );
}
