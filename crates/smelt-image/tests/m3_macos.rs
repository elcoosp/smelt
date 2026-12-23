//! W18 acceptance (`docs/ARCHITECTURE.md` §5, Phase P3):
//!
//! > "**W18 · macOS `mach_vm_remap` + signing/entitlements · L · deps: W16 ·
//! >  NOT-STARTED.**
//! >  Deliverables: RW alias via `mach_vm_remap`; `sys_icache_invalidate`;
//! >  ad-hoc codesign with `dev.plist` (§2.5.2 steps); AMFI refusal reported
//! >  honestly; macOS CI lane executes the fixture.
//! >  Acceptance: `m3_macos.rs` green on the macos-14 lane; hot-patch while
//! >  another thread executes (no stall).
//! >  Control: skip codesign ⇒ spawn failure must be reported, not silently
//! >  copied."
//!
//! The fixture executes where its seam lives: the whole file is cfg-gated
//! to the macos-14 lane (§6) that runs the full gates, because the real
//! `mach_vm_remap` alias, the `sys_icache_invalidate` clean, and the
//! ad-hoc `codesign` invocation are that lane's edges — the same
//! platform-gate convention the W16/W17/W19 fixtures follow. The sans-IO
//! half of the order (the alias plan's same-physical-pages contract, the
//! signing steps' argv shapes, the honest AMFI classification, and the
//! plan's own skip-codesign control) is pinned on every host by
//! `crates/smelt-cas/tests/m3_macos_plan.rs`.
//!
//! The bodies are real `AArch64` machine code (`mov w0, imm16; ret`, the
//! leaf form), so every observation identifies the exact published
//! version through the §2.5.4 GOT release store.

#![cfg(target_os = "macos")]
// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this test
// binary links the driver's rustc sysroot dylibs through the dev
// dependency.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use smelt_cas::{
    AliasFault, FileStore, Ingot, IngotBuilder, Key, SignState, SignVerdict, SigningPlan,
    SpawnOutcome, Store, Tag, drive_launch, planted_copy_alias, planted_skipped_codesign,
    run_signing,
};
use smelt_image::{dev_image, link_crate_ingots};

/// The reader workload per thread: long enough that a patch lands mid-run,
/// short enough that the acceptance stays quick.
const READER_ITERATIONS: usize = 20_000;

/// The patch cycle the patcher runs while the readers execute.
const PATCH_CYCLE: usize = 25;

/// A real executable `AArch64` body: `mov w0, imm16; ret` answering
/// `answer` (MOVZ `w0` = `0x5280_0000 | imm << 5`; RET = `0xD65F_03C0`),
/// so a reader's observation identifies the exact version.
fn version_ingot(symbol: u64, generation: u8) -> Ingot {
    let answer = 17_u32 + u32::from(generation) * 17;
    assert!(
        answer <= 0xFFFF,
        "the fixture answer fits the MOVZ immediate"
    );
    let key = Key::domain(
        "smelt image w18 macos",
        &[&symbol.to_le_bytes(), &generation.to_le_bytes()],
    );
    let mut code = Vec::with_capacity(8);
    code.extend_from_slice(&(0x5280_0000_u32 | (answer << 5)).to_le_bytes());
    code.extend_from_slice(&0xD65F_03C0_u32.to_le_bytes());
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&code);
    builder.rodata(&answer.to_le_bytes());
    builder.finish().expect("the version ingot builds")
}

/// The answer a `version_ingot` body returns.
fn answer_of(generation: u8) -> u32 {
    17 + u32::from(generation) * 17
}

/// Write one crate's ingot set into a real `FileStore` under the §2.4.4
/// record shape: one `Tag::Ingot` per compile key plus the crate index.
fn fixture_store(dir: &Path, name: &str, versions: &[Ingot]) -> FileStore {
    let mut store = FileStore::create(&dir.join("w18.cas")).expect("the store creates");
    let mut keys = Vec::with_capacity(versions.len());
    for ingot in versions {
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the version record inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key(name),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
    store
}

fn scratch_dir(label: &str) -> std::path::PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w18-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The §2.5.2 macOS dual map is real: the alias image opens, the loader
/// links a real crate's ingot set through the §2.5.6 record stream, and
/// every body executes its own answer through the §2.5.4 GOT release
/// store (the W16 acceptance's macOS leg, "execute a fixture function
/// through the GOT").
#[test]
fn the_macos_alias_image_links_and_executes_through_the_got() {
    let dir = scratch_dir("link");
    let symbols: Vec<Ingot> = (1..=4).map(|symbol| version_ingot(symbol, 0)).collect();
    let store = fixture_store(&dir, "w18-link", &symbols);

    let mut image = dev_image().expect("the §2.5.2 macOS alias image opens");
    let link = link_crate_ingots(&store, &mut image, "w18-link")
        .expect("the crate links through the real store edge");
    assert_eq!(link.bindings.len(), 4, "every indexed record bound");

    for bound in &link.bindings {
        let handle = image
            .entry_handle(bound.binding.symbol)
            .expect("the entry published");
        assert_eq!(
            handle.call_aarch64(),
            answer_of(0),
            "the body executes its own answer through the GOT"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// §5 W18: "hot-patch while another thread executes (no stall)" — readers
/// execute through the GOT with no lock while the patcher re-publishes the
/// entry through the RW alias, the readers acquire the patched code
/// mid-run, every observation is one of the published versions (INV-09),
/// and the readers demonstrably keep progressing across the patch window.
#[test]
fn a_hot_patch_reaches_running_readers_with_no_stall() {
    let dir = scratch_dir("readers");
    let v0 = version_ingot(9, 0);
    let store = fixture_store(&dir, "w18-readers", &[v0]);
    let patched = version_ingot(9, 1);
    let republished = version_ingot(9, 0);

    let mut image = dev_image().expect("the §2.5.2 macOS alias image opens");
    let link = link_crate_ingots(&store, &mut image, "w18-readers")
        .expect("the running version links through the real store edge");
    assert_eq!(link.bindings.len(), 1, "the running version indexed");

    let symbol = link.bindings[0].binding.symbol;
    let handle = Arc::new(image.entry_handle(symbol).expect("the entry published"));

    // Two readers execute through the GOT with no lock, recording every
    // observation and ticking a progress counter the patcher samples —
    // the no-stall evidence (a stop-the-world would show a frozen counter).
    let observations: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
    let ready = Arc::new(AtomicUsize::new(0));
    let ticks = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..2 {
        let handle = Arc::clone(&handle);
        let observations = Arc::clone(&observations);
        let ready = Arc::clone(&ready);
        let ticks = Arc::clone(&ticks);
        let stop = Arc::clone(&stop);
        readers.push(std::thread::spawn(move || {
            let mut seen_here = 0_usize;
            loop {
                let answer = handle.call_aarch64();
                observations
                    .lock()
                    .expect("the observation log opens")
                    .push(answer);
                seen_here += 1;
                ticks.fetch_add(1, Ordering::Release);
                if seen_here == 1 {
                    ready.fetch_add(1, Ordering::Release);
                }
                if stop.load(Ordering::Acquire) && seen_here >= READER_ITERATIONS {
                    break;
                }
            }
        }));
    }

    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while ready.load(Ordering::Acquire) < 2 {
        assert!(
            Instant::now() < deadline,
            "the readers never came up under load"
        );
        std::thread::yield_now();
    }

    // Re-publish the entry between the two versions while the readers
    // execute through the alias image, sampling the readers' progress
    // across the patch window.
    let ticks_before = ticks.load(Ordering::Acquire);
    let mut patch_costs = Vec::with_capacity(PATCH_CYCLE * 2);
    for _ in 0..PATCH_CYCLE {
        let started = Instant::now();
        image.hot_patch(symbol, &patched).expect("v1 republishes");
        patch_costs.push(started.elapsed());
        let started = Instant::now();
        image
            .hot_patch(symbol, &republished)
            .expect("v0 republishes");
        patch_costs.push(started.elapsed());
    }
    let ticks_during = ticks.load(Ordering::Acquire) - ticks_before;
    stop.store(true, Ordering::Release);

    for reader in readers {
        reader.join().expect("the reader thread survives");
    }
    let seen = observations.lock().expect("the observation log opens");
    let saw_v0 = seen.contains(&answer_of(0));
    let saw_v1 = seen.contains(&answer_of(1));
    assert!(
        seen.iter()
            .all(|answer| *answer == answer_of(0) || *answer == answer_of(1)),
        "every observation is one of the published versions (INV-09)"
    );
    assert!(
        saw_v0 && saw_v1,
        "the readers acquired the patched code mid-run: saw_v0={saw_v0} saw_v1={saw_v1}"
    );
    assert!(
        ticks_during > 0,
        "the readers kept executing across the patch window (no stall)"
    );

    assert_publish_journal(&image);

    patch_costs.sort_unstable();
    let p50 = patch_costs[patch_costs.len() / 2];
    let p99 = patch_costs[patch_costs.len() * 99 / 100];
    println!(
        "w18 macOS alias patch: {PATCH_CYCLE} hot-patch cycles through the \
         mach_vm_remap alias, p50 {} µs p99 {} µs (the publish path's \
         icache clean is `sys_icache_invalidate`) — runner: macos-14 arm64 \
         (REF-MAC class), corpus: single-symbol dual-version fixture, \
         command: cargo test -p smelt-image --test m3_macos",
        p50.as_nanos() / 1_000,
        p99.as_nanos() / 1_000
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The §2.5.4 ordering on the real path: every publish journals its
/// sync-core step exactly as available on the lane (macOS orders through
/// `sys_icache_invalidate`; the membarrier is Linux's, so the honest
/// journal entry is the icache-clean-only one).
fn assert_publish_journal(image: &smelt_cas::Image) {
    let journal = image.publish_journal();
    assert_eq!(journal.len(), 1 + PATCH_CYCLE * 2, "one entry per publish");
    if smelt_cas::sync_core_pipelines() {
        assert!(
            journal.iter().all(|issued| *issued),
            "every publish issued the sync-core membarrier while the kernel \
             supports it"
        );
    }
}

/// The §2.5.2 signing steps on the lane: the ad-hoc sign invocation and
/// the `codesign -dv` verification run against a written dev image and
/// report [`SignVerdict::Signed`], and the plan's own control — "skip
/// codesign ⇒ spawn failure must be reported, not silently copied" — is
/// the launch oracle's verdict.
#[test]
fn the_signing_steps_sign_and_verify_the_written_dev_image() {
    let dir = scratch_dir("sign");
    let image_path = dir.join("smelt-image-dev");
    std::fs::write(&image_path, b"smelt dev image bytes").expect("the dev image writes");

    let plan = SigningPlan::for_image(&image_path);
    let verdict = run_signing(&plan).expect("the signing steps run");
    assert_eq!(
        verdict,
        SignVerdict::Signed,
        "the ad-hoc signed dev image verifies"
    );
    assert!(
        plan.plist_path().exists(),
        "the entitlements document was written beside the image"
    );

    // A signed launch runs; the planted skip is reported, never silently
    // run (the W18 control).
    assert!(drive_launch(SignState::Signed, SpawnOutcome::Exited(0)).is_ok());
    assert_eq!(
        planted_skipped_codesign(),
        smelt_cas::LaunchFault::SkippedSigning,
        "the skipped signing is the reported fault"
    );
    assert!(
        drive_launch(SignState::Skipped, SpawnOutcome::Exited(0)).is_err(),
        "a skipped signing never launches cleanly"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The honest-degradation contract on the lane: an AMFI refusal is
/// classified and reported (R3), never a silent fallback to copy-exec,
/// and the alias audit catches the copy-on-write alias that would hide a
/// hot patch from its readers (§3.7's control).
#[test]
fn the_planted_refusal_and_cow_alias_are_caught() {
    assert_eq!(
        SignVerdict::classify(
            Some(1),
            "code signature in /tmp/smelt-image-dev not valid for use in process"
        ),
        SignVerdict::AmfiRefused,
        "the AMFI refusal is named"
    );
    assert_eq!(
        drive_launch(SignState::AmfiRefused, SpawnOutcome::Killed(9)),
        Err(smelt_cas::LaunchFault::AmfiRefusedSpawn),
        "the refused image is reported, never silently retried"
    );
    assert!(
        planted_copy_alias()
            .iter()
            .any(|fault| matches!(fault, AliasFault::CowAlias)),
        "the COW-alias control is caught"
    );
}
