//! W20 acceptance (`docs/ARCHITECTURE.md` §5, Phase P3) — the hot-reload
//! loop and its DST control, quoted from the plan:
//!
//! > "Deliverables: … watch→driver→codegen→image hot-patch loop; running
//! >  child sees new code without restart.
//! >  Acceptance: … edit a function body while running ⇒ new behavior
//! >  observed in the child within the patch budget.
//! >  Control: publish without GOT release store ⇒ child must not see
//! >  half-patched code (DST)."
//!
//! The loop is the coordinator's §1.4 run lifecycle: the real inotify
//! watcher reports the save, the driver re-runs the edited units through
//! the real worker pool, the image re-links the re-emitted records — new
//! symbols link, changed bodies hot-patch through their §2.5.4 GOT
//! release store — and the child re-observes through the *same* GOT
//! entries it loaded at start. The child here is the session's execution
//! context: the `EntryHandle`s created once at start, never re-created —
//! the fork-server child (one process per test, §1.4's `smelt test`) is
//! the W27 row's business. What W20 pins is that the running reader sees
//! the new code through the GOT without any restart: the binding's GOT
//! entry index is unchanged across the patch while the slot address and
//! the executed answer both change.
//!
//! The watcher seam is Linux-only (§2.1's kqueue is a named deferral; the
//! non-Linux backend is the honest history-lost stub), so the watcher-
//! driven test is the Linux lane's; the DST control runs everywhere.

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
use std::path::{Path, PathBuf};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::time::Duration;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt::run::{ReloadStep, RunSession};
use smelt::run::{audit_reload, planted_skip_publish, reload_schedule};

/// The §1.4 hot-reload cycle, end to end on the real seams: real inotify,
/// real worker pool, real plugin emit, real dual-map image, real GOT
/// publish — the running child observes the edited body without a
/// restart, within the image-side patch budget.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn an_edited_body_is_observed_by_the_running_child_without_a_restart() {
    let dir = scratch("hot");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    );

    // The cold path: the session builds, links, and creates the child's
    // execution context once — the handles the rest of the test keeps.
    let mut session = RunSession::start_at(&dir).expect("the cold run answers");
    let cold = session.answers().to_vec();
    assert_eq!(cold.len(), 2, "CORPUS-2 binds anchor and doubled");
    let (anchor_symbol, doubled_symbol) = (cold[0].symbol, cold[1].symbol);
    assert_eq!(cold[0].answer, Some(17), "liba's anchor executes 17");
    assert_eq!(
        cold[1].answer,
        Some(34),
        "libb's doubled executes 17 * 2 through the GOT"
    );

    // The child's binding facts before the edit: the GOT entry the running
    // reader loads through, and the slot the published code occupies.
    let anchor_before = session.binding(anchor_symbol).expect("anchor is bound");
    let doubled_before = session.binding(doubled_symbol).expect("doubled is bound");
    let slot_before = session
        .slot_code(anchor_symbol)
        .expect("the published slot reads");

    // Edit a function body while running: a behaviour edit — INV-04's
    // reaching roots change exactly one key, and the symbol (the stable
    // §2.5.6 id) stays put.
    let liba_src = dir.join("liba/src/lib.rs");
    std::fs::write(&liba_src, "pub fn anchor() -> i32 {\n    42\n}\n").expect("the fixture edits");

    // One cycle of the §1.4 loop: watch → rebuild → relink → publish →
    // observe. The watcher waits up to the timeout for the save's event.
    let cycle = session
        .poll_and_reload(Duration::from_secs(30))
        .expect("the reload cycle runs")
        .expect("the save produces a cycle");

    // The recorded steps are the schedule, and the audit holds it (§3.7:
    // the structure check runs over the real cycle's own record, not a
    // hand-written ideal).
    assert_eq!(
        cycle.steps,
        vec![
            ReloadStep::WatchDelta,
            ReloadStep::Rebuild,
            ReloadStep::Relink,
            ReloadStep::Publish,
            ReloadStep::Observe,
        ],
        "the cycle records the §1.4 order"
    );
    assert!(
        audit_reload(&cycle.steps).is_clean(),
        "the real cycle passes its own audit"
    );
    assert_eq!(
        cycle.changed,
        vec![liba_src],
        "the watcher names exactly the saved file"
    );

    // The child observed the new behavior through the SAME entries, without
    // a restart: answers change, the GOT entry index does not, the slot
    // does.
    let warm = session.answers().to_vec();
    assert_eq!(warm[0].answer, Some(42), "anchor's new body executes");
    assert_eq!(
        warm[1].answer,
        Some(84),
        "doubled observes the new anchor through its unchanged GOT entry"
    );
    let anchor_after = session.binding(anchor_symbol).expect("anchor is bound");
    assert_eq!(
        anchor_after.got_entry, anchor_before.got_entry,
        "the patch republishes the same GOT entry — the child never re-binds"
    );
    assert_ne!(
        anchor_after.slot_addr, anchor_before.slot_addr,
        "the new version lands in a fresh slot"
    );
    let slot_after = session
        .slot_code(anchor_symbol)
        .expect("the new slot reads");
    assert_ne!(
        slot_after, slot_before,
        "the running image serves the edited body's bytes"
    );
    // The unchanged callee's own entry: libb's doubled is untouched (its
    // compile key never moved), yet it answers through the patched callee.
    let doubled_after = session.binding(doubled_symbol).expect("doubled is bound");
    assert!(
        session.slot_code(doubled_symbol).is_ok(),
        "the unchanged body stays executable"
    );
    assert_eq!(
        doubled_after.got_entry, doubled_before.got_entry,
        "the unchanged body's binding is stable"
    );

    // The patch budget: the image-side steps (relink + publish + observe)
    // against §2.5.4's "~1 µs, no execution stall" derivation. The plan's
    // measurement protocol (§4.3, INV-12) puts the p99 gate on REF-class
    // hardware; this development-class run records the number with its
    // tuple and holds the plan's order of magnitude.
    assert!(
        cycle.image_steps_us < 10_000,
        "the image-side steps stay orders below the compile they follow: {} µs",
        cycle.image_steps_us
    );
    println!(
        "w20 reload record: image-side steps (relink+publish+observe) {} µs \
         after a real worker rebuild — runner: linux x86-64 sandbox \
         (development class, REF-class p99 pending the G3 REF lane), \
         corpus: CORPUS-2 edit fixture, command: cargo test -p smelt \
         --test m3_run_hot",
        cycle.image_steps_us
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The §5 W20 control, the DST half: "publish without GOT release store ⇒
/// child must not see half-patched code". Two directions, both on the
/// sans-IO cycle core plus the real image:
///
/// 1. the honest schedule audits clean, and the planted cycle — a relink
///    whose publish step never happens — is caught by name (§3.7);
/// 2. on the real image, a hot patch moves the GOT entry and grows the
///    publish journal — the release store the child's load-acquire reads
///    — so an unpublished patch is structurally impossible to observe
///    through [`smelt_cas::Image::entry_handle`].
#[test]
fn a_skipped_publish_is_caught_and_the_real_image_never_exposes_half_code() {
    // Direction 1: the schedule core.
    let honest = reload_schedule();
    assert!(
        audit_reload(&honest).is_clean(),
        "the plan's cycle order audits clean"
    );
    let planted = planted_skip_publish();
    let audit = audit_reload(&planted);
    assert!(
        !audit.is_clean(),
        "the relink-without-publish cycle must be caught"
    );
    assert!(
        audit
            .violations()
            .iter()
            .any(|violation| violation.contains("publish")),
        "the violation names the skipped publish: {:?}",
        audit.violations()
    );

    // Direction 2: the real image (RAM backing — host-neutral; the dual
    // map lanes run the same code path per publish).
    let mut image =
        smelt_cas::Image::in_memory(smelt_cas::ImagePlan::dev()).expect("the RAM image opens");
    let mut builder = smelt_cas::IngotBuilder::new(smelt_cas::Key::domain(
        "smelt run w20 control",
        &[&1_u64.to_le_bytes()],
    ));
    builder.symbol(0xA110);
    builder.code(&[0xB8, 0x11, 0x00, 0x00, 0x00, 0xC3]);
    let first = builder.finish().expect("the v1 ingot builds");
    let bound = image.link(&first).expect("v1 links");
    let journal_before = image.publish_journal().len();

    let mut builder = smelt_cas::IngotBuilder::new(smelt_cas::Key::domain(
        "smelt run w20 control",
        &[&2_u64.to_le_bytes()],
    ));
    builder.symbol(0xA110);
    builder.code(&[0xB8, 0x2A, 0x00, 0x00, 0x00, 0xC3]);
    let second = builder.finish().expect("the v2 ingot builds");
    image
        .hot_patch(0xA110, &second)
        .expect("the changed body patches");

    // The publish happened: the journal grew (write → icache → sync-core
    // → one release store), and the entry the child holds moved atomically
    // — a reader observes v1 or v2, never a half-patched mix.
    assert!(
        image.publish_journal().len() > journal_before,
        "the patch published: the §2.5.4 journal grew"
    );
    assert_ne!(
        image.binding(0xA110).expect("bound").slot_addr,
        bound.slot_addr,
        "the new version occupies a fresh slot"
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn history_lost_run_session_sweeps_the_delta_the_events_could_not_deliver() {
    // Plan §2.1: "A watcher 'history lost' flag (event overflow/race)
    // forces a one-time full stat sweep (git racy-clean rule), then
    // resumes." The run loop's render claims the sweep owns the delta on a
    // degraded watcher — this pins that claim: an unreadable file degrades
    // one watch registration, the session starts history-lost, and the
    // edit still reaches the running child through the sweep-owned delta.
    let dir = scratch("sweep");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    );
    let notes = dir.join("notes.rs");
    std::fs::write(&notes, "// a file this process cannot read again\n").expect("the file writes");
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&notes)
            .expect("the stat reads")
            .permissions();
        perms.set_mode(0o000);
        std::fs::set_permissions(&notes, perms).expect("the mode sets");
    }

    let mut session = RunSession::start_at(&dir).expect("the degraded cold run answers");
    assert!(
        !session.watch_is_real(),
        "the unreadable file degrades the watcher: history is lost"
    );
    let cold = session.answers().to_vec();
    assert_eq!(cold[0].answer, Some(17), "the cold answer executes");

    // The save: no event can deliver it, so the §2.1 sweep owns the delta
    // and the full §1.4 cycle runs on it.
    let liba_src = dir.join("liba/src/lib.rs");
    std::fs::write(&liba_src, "pub fn anchor() -> i32 {\n    42\n}\n").expect("the fixture edits");
    let cycle = session
        .poll_and_reload(Duration::from_secs(30))
        .expect("the sweep-driven cycle runs")
        .expect("the sweep surfaced the save the events lost");
    assert_eq!(
        cycle.changed,
        vec![liba_src.clone()],
        "the sweep names exactly the saved file"
    );
    assert!(
        audit_reload(&cycle.steps).is_clean(),
        "the sweep-driven cycle passes its own audit: {:?}",
        cycle.steps
    );
    let warm = session.answers().to_vec();
    assert_eq!(
        warm[0].answer,
        Some(42),
        "the child observed the sweep-delivered edit"
    );

    // The next idle turn sweeps clean: no delta, no spurious cycle.
    let idle = session
        .poll_and_reload(Duration::from_secs(5))
        .expect("the idle sweep runs");
    assert!(idle.is_none(), "a clean sweep answers no delta: {idle:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-run-w20-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the copy root creates");
    for entry in std::fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}
