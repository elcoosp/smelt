//! Sync-core publish-step bench.
//!
//! Run with `cargo bench` or `cargo test --benches`. §2.5.4 adds a step to
//! every publish — "On Linux also `membarrier(
//! MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,...)` to sync other cores'
//! pipelines", between the icache clean and the release store — and the
//! interesting number is what that step costs against the plan's patch
//! budget ("Patch budget: 3–10 `u32` stores (~10 ns) + icache over ≤64 B
//! (~0.5–1 µs) + one release store ≈ **~1 µs**"). The bench times the
//! membarrier per issue and a link-plus-hot-patch pair's full publish
//! sequence, then asserts the honest drive is clean while the planted skip
//! is caught, so `cargo test --benches` is green.

use std::hint::black_box;
use std::time::Instant;

use smelt_cas::{
    Image, ImagePlan, Ingot, IngotBuilder, Key, Violation, drive_image, hot_patch_schedule,
    planted_sync_core_skip, sync_core_pipelines,
};

/// The symbol the publish-cost fixture binds, matching the image oracle's.
const SYMBOL: u64 = 0xD571;

/// Hot patches the publish-cost sequence drives; each takes a fresh slot at
/// the 64-byte granule, so 512 patches need 64 KiB of slots.
const PATCHES: u32 = 512;

/// Membarrier issues the per-issue cost averages over; the call is a single
/// syscall, so this many samples keep the mean well past the clock's noise.
const ISSUES: usize = 2_000;

/// A fixture version: `mov eax, version; ret`.
fn fixture(version: u32) -> Ingot {
    let imm = version.to_le_bytes();
    let key = Key::domain("smelt sync-core bench", &[&imm]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(SYMBOL);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.finish().expect("bench ingot must build")
}

fn main() {
    // The oracle holds the honest schedule to the step and catches the
    // planted skip — the bench's correctness half, green under
    // `cargo test --benches`.
    let honest = drive_image(&hot_patch_schedule());
    assert!(
        honest.violations.is_empty(),
        "the honest publish schedule must be clean, got {:?}",
        honest.violations
    );
    let planted = planted_sync_core_skip();
    let available = sync_core_pipelines();
    assert_eq!(
        planted.violations.contains(&Violation::SkippedSyncCore),
        available,
        "the skipped sync step must be caught while the membarrier is \
         available and only then"
    );
    println!(
        "sync-core membarrier available: {available}; honest drive clean, planted skip caught"
    );

    // Per-issue cost of the §2.5.4 step itself.
    let start = Instant::now();
    for _ in 0..ISSUES {
        black_box(sync_core_pipelines());
    }
    let issues = u32::try_from(ISSUES).expect("the issue count fits u32");
    println!(
        "membarrier per issue: {:?} (over {ISSUES} issues)",
        start.elapsed() / issues
    );

    // Full publish-sequence cost: one link plus PATCHES hot patches, every
    // publish paying the sync-core step, journaled per publish.
    let plan = ImagePlan {
        slots: PATCHES as usize * 128,
        rodata: 4096,
        got_entries: 8,
        data: 64,
        unwind: 8192,
    };
    let mut image = Image::in_memory(plan).expect("the bench image must map");
    image.link(&fixture(1)).expect("the bench link must bind");
    let start = Instant::now();
    for version in 2..=PATCHES {
        let binding = image
            .hot_patch(SYMBOL, &fixture(version))
            .expect("the bench hot patch must re-bind");
        black_box(binding);
    }
    let elapsed = start.elapsed();
    let patches = PATCHES - 1;
    println!(
        "publish sequence: {patches} hot patches in {elapsed:?} ({:?}/patch, sync-core step included)",
        elapsed / patches
    );
    let journal = image.publish_journal();
    assert_eq!(
        journal.len(),
        usize::try_from(PATCHES).expect("the patch count fits usize"),
        "one journal entry per publish"
    );
    assert!(
        journal.iter().all(|issued| *issued == available),
        "every bench publish must journal the step as available"
    );
}
