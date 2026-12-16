//! M3 `smelt-image` sync-core publish-step acceptance tests.
//!
//! These pin the plan's §2.5.4 "Publish ordering (correctness core)", quoted
//! verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "Write code via the RW view → `sys_icache_invalidate` (macOS) /
//! >  `__builtin___clear_cache` (Linux) over the range → **one release store**
//! >  of the GOT entry (`atomic_store_explicit(got,new,memory_order_release)`).
//! >  Consumers load-acquire. New code is reached only through the GOT, so the
//! >  release store is the single publication point; no reader sees a
//! >  half-patched function.
//! >
//! >  On Linux also `membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,...)`
//! >  to sync other cores' pipelines."
//!
//! The last sentence is this file's acceptance criterion: on Linux, every
//! publish — link and hot-patch alike — issues the sync-core membarrier
//! between the icache clean and the release store, and the image journals
//! each publish's issue so the soundness oracle can hold every publish to it.
//! The planted control ([`planted_sync_core_skip`]) skips the step while the
//! kernel supports it and must be caught (§3.7: "If a mutation survives, the
//! test lacks teeth and is fixed before the feature lands").
//!
//! When the kernel refuses the membarrier (hardened hosts, pre-4.14 kernels),
//! the step degrades honestly: the publish still orders the icache clean
//! before the release store — the executing core's `dsb ish`/`isb` — and the
//! journal records the degradation, so the tests assert the journal against
//! the live availability probe rather than against a constant.

use smelt_cas::{
    Image, ImageOp, ImagePlan, Ingot, IngotBuilder, Key, Violation, drive_image,
    hot_patch_schedule, planted_sync_core_skip, sync_core_pipelines,
};

/// The symbol every fixture version binds, matching the image oracle's.
const SYMBOL: u64 = 0xD571;

/// A small plan: two versions of a six-byte function fit in one page each.
const PLAN: ImagePlan = ImagePlan {
    slots: 4096,
    rodata: 4096,
    got_entries: 4,
    data: 64,
    unwind: 4096,
};

/// A fixture version: `mov eax, version; ret` — the immediate identifies the
/// version a reader observed.
fn version_ingot(version: u32) -> Ingot {
    let imm = version.to_le_bytes();
    let key = Key::domain("smelt sync-core test", &[&imm]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.finish().expect("the version ingot must build")
}

/// The live availability of the §2.5.4 sync-core membarrier, probed once per
/// test process (`sync_core_pipelines` registers on first use).
fn availability() -> bool {
    sync_core_pipelines()
}

#[test]
fn every_honest_publish_journals_the_sync_core_step() {
    // Plan §2.5.4: "On Linux also `membarrier(
    // MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,...)` to sync other cores'
    // pipelines." A link and a hot patch are both publishes; each journals
    // whether the step was issued, and each must match the kernel's live
    // availability.
    let available = availability();
    let mut image = Image::in_memory(PLAN).expect("the RAM image must map");
    image
        .link(&version_ingot(1))
        .expect("the first link must bind");
    image
        .hot_patch(SYMBOL, &version_ingot(2))
        .expect("the hot patch must re-bind");
    let journal = image.publish_journal();
    assert_eq!(
        journal.len(),
        2,
        "each publish — link and hot-patch — journals one entry"
    );
    assert!(
        journal.iter().all(|issued| *issued == available),
        "every publish must issue the sync-core membarrier while the kernel \
         supports it (journal {journal:?}, available {available})"
    );
}

#[test]
fn the_soundness_oracle_holds_every_honest_publish_to_the_step() {
    // The §3.7 oracle drives the §2.5.4 schedule against a fresh image: an
    // honest image — one whose every publish issues the sync-core step while
    // the kernel supports it — reports zero violations.
    let report = drive_image(&hot_patch_schedule());
    assert!(
        report.violations.is_empty(),
        "an honest publish schedule must be clean, got {:?}",
        report.violations
    );
}

#[test]
fn a_publish_that_skips_the_sync_core_step_is_caught() {
    // §3.7 planted control: the lever hot-patches in the honest write →
    // publish order but skips the §2.5.4 sync-core membarrier. While the
    // kernel supports the call, the oracle must flag
    // [`Violation::SkippedSyncCore`] — other cores' pipelines may hold the
    // stale instructions for the entry the release store just published.
    let available = availability();
    let report = planted_sync_core_skip();
    assert_eq!(
        report.violations.contains(&Violation::SkippedSyncCore),
        available,
        "the skipped step must be caught while the membarrier is available \
         and only then (violations {:?}, available {available})",
        report.violations
    );
    // The ordering itself was honest — the reader must still observe the new
    // version; the missing step is a pipeline-sync bug, not a byte bug.
    assert!(
        !report.violations.contains(&Violation::WrongBytes),
        "the skipped-sync lever must not corrupt the published bytes"
    );
}

#[test]
fn the_oracle_flag_comes_only_from_the_unsynced_lever() {
    // The honest schedule driven alongside the planted one: the same oracle,
    // the same host — only the lever's skipped step differs, so the flag must
    // be attributable to the skipped step alone.
    let honest = drive_image(&[
        ImageOp::Link { version: 1 },
        ImageOp::Read { expect: 1 },
        ImageOp::HotPatch { version: 2 },
        ImageOp::Read { expect: 2 },
    ]);
    let planted = planted_sync_core_skip();
    let available = availability();
    assert!(
        !honest.violations.contains(&Violation::SkippedSyncCore),
        "the honest schedule must not be flagged"
    );
    assert_eq!(
        planted.violations.contains(&Violation::SkippedSyncCore),
        available,
        "the flag must come from the unsynced lever"
    );
}

#[test]
fn the_sync_core_probe_is_stable_per_process() {
    // The registration happens once per process (the uapi registers the
    // caller's membership once); every later call must agree with the first,
    // so callers cannot observe a flip from supported to unsupported.
    let first = sync_core_pipelines();
    let second = sync_core_pipelines();
    let third = sync_core_pipelines();
    assert_eq!(first, second, "the probe must be stable");
    assert_eq!(second, third, "the probe must stay stable");
}
