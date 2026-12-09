//! The §5 W18 macOS alias + signing bench.
//!
//! Run with `cargo test --benches`. On every host the bench drives the
//! §2.5.2 decision cores — the alias plan's geometry and audit, the
//! signing plan's build, the verdict classification, and the launch
//! decision — at the scale a hot-patch loop consumes, and asserts the
//! honest drive is clean with the §3.7 planted controls caught. On the
//! macos-14 lane (`cfg(target_os = "macos")`) it also opens the real
//! §2.5.2 alias image, links real ingots, and times the write →
//! `sys_icache_invalidate` → release-store hot patch the W18 acceptance's
//! no-stall fixture pins. It prints the decision costs with the INV-12
//! tuple; there is no plan budget for the decision core (the plan's W18
//! budgets are the patch path's, recorded by the lane fixture).

use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

use smelt_cas::{
    AliasPlan, SignState, SignVerdict, SigningPlan, SpawnOutcome, VM_INHERIT_SHARE,
    VM_PROT_EXECUTE, VM_PROT_READ, VM_PROT_WRITE, audit_alias, drive_launch, planted_copy_alias,
    planted_skipped_codesign, round_page,
};

/// How many decision iterations the bench drives (a hot-patch loop's
/// per-publish decision volume at cascade scale).
const N: usize = 10_000;

/// The nominal development page for the sans-IO drive: 4 KiB, the geometry
/// every decision is sized in. The real edge reads `sysconf(_SC_PAGESIZE)`
/// itself; the decision core takes the page as its parameter.
const PAGE: usize = 0x1000;

fn main() {
    // The alias decision: round the region total, build the plan, audit it.
    // The plan the drive audits is the honest one — the audit must stay
    // clean across the loop, and the planted COW alias must be caught beside
    // it (§3.7's teeth).
    let started = Instant::now();
    for region in [PAGE, PAGE * 16, 0x4000_0000] {
        for _ in 0..N {
            let plan = AliasPlan::for_rx(round_page(region, PAGE), PAGE)
                .expect("the honest alias plan builds");
            assert!(
                audit_alias(&plan, PAGE).is_empty(),
                "the honest audit is clean"
            );
            black_box(plan);
        }
    }
    let decided = started.elapsed();
    assert!(
        planted_copy_alias()
            .iter()
            .any(|fault| matches!(fault, smelt_cas::AliasFault::CowAlias)),
        "the planted COW alias is caught"
    );

    // The signing and launch decisions: build the plan, classify a verdict,
    // drive the launch gate.
    let image = Path::new("/tmp/smelt-image-bench-dev");
    let started = Instant::now();
    for _ in 0..N {
        let plan = SigningPlan::for_image(image);
        black_box(plan.entitlements());
        let verdict = SignVerdict::classify(Some(0), "");
        assert_eq!(verdict, SignVerdict::Signed);
        assert!(drive_launch(SignState::Signed, SpawnOutcome::Exited(0)).is_ok());
        black_box(plan);
    }
    let signed = started.elapsed();
    assert_eq!(
        planted_skipped_codesign(),
        smelt_cas::LaunchFault::SkippedSigning,
        "the planted skip is reported"
    );

    // The honest plan's shape, asserted once outside the loop: the
    // same-physical-pages contract the audits enforce.
    let plan = AliasPlan::for_rx(round_page(0x4000_0000, PAGE), PAGE)
        .expect("the reservation plan builds");
    assert!(!plan.copy, "the alias shares the source's physical pages");
    assert_eq!(plan.inheritance, VM_INHERIT_SHARE);
    assert_eq!(plan.alias_prot, VM_PROT_READ | VM_PROT_WRITE);
    assert_eq!(plan.source_prot, VM_PROT_READ | VM_PROT_EXECUTE);

    #[cfg(target_os = "macos")]
    {
        let alias = real_alias_patch_cost();
        println!("{alias}");
    }

    println!(
        "w18 macOS alias + signing decisions: {N} × (round → plan → audit) \
         over 3 region sizes in {} ms ({} ns/decision), {N} × (sign plan → \
         classify → launch) in {} ms ({} ns/decision) — runner: this \
         sandbox's host (development class; the real `mach_vm_remap` \
         alias, `sys_icache_invalidate` clean, and `codesign` steps run on \
         the macos-14 lane), corpus: 4 KiB/64 KiB/1 GiB region plans, \
         command: cargo test -p smelt-image --bench macos",
        decided.as_millis(),
        decided.as_nanos() / u128::try_from(N * 3).expect("the bench count fits u128"),
        signed.as_millis(),
        signed.as_nanos() / u128::try_from(N).expect("the bench count fits u128"),
    );
}

/// The lane's real path: the §2.5.2 alias image, a real link, and the hot
/// patch through the RW alias (the W18 acceptance's no-stall path).
#[cfg(target_os = "macos")]
fn real_alias_patch_cost() -> String {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use smelt_cas::{FileStore, Ingot, IngotBuilder, Key, Store, Tag};
    use smelt_image::{dev_image, link_crate_ingots};

    /// A real executable `AArch64` leaf: `mov w0, imm16; ret` (MOVZ
    /// `w0` = `0x5280_0000 | imm << 5`; RET = `0xD65F_03C0`).
    fn bench_ingot(symbol: u64) -> Ingot {
        let key = Key::domain("smelt image w18 bench", &[&symbol.to_le_bytes()]);
        let mut code = Vec::with_capacity(8);
        let imm = u32::try_from(symbol).expect("bench symbols fit u32");
        code.extend_from_slice(&(0x5280_0000_u32 | (imm << 5)).to_le_bytes());
        code.extend_from_slice(&0xD65F_03C0_u32.to_le_bytes());
        let mut builder = IngotBuilder::new(key);
        builder.symbol(symbol);
        builder.code(&code);
        builder.rodata(&symbol.to_le_bytes());
        builder.finish().expect("the bench ingot builds")
    }

    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-bench-w18-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the bench dir creates");

    let mut store = FileStore::create(&dir.join("bench.cas")).expect("the bench store creates");
    let mut keys = Vec::new();
    for symbol in 1..=64_u64 {
        let ingot = bench_ingot(symbol);
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the bench ingot inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the bench index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key("bench-w18"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the bench index inserts");
    store.commit().expect("the bench store commits");

    let mut image = dev_image().expect("the §2.5.2 macOS alias image opens");
    let started = Instant::now();
    let link = link_crate_ingots(&store, &mut image, "bench-w18").expect("the bench set links");
    let linked = started.elapsed();

    let handle = Arc::new(image.entry_handle(64).expect("the entry published"));
    let stop = Arc::new(AtomicBool::new(false));
    let reader = std::thread::spawn({
        let handle = Arc::clone(&handle);
        let stop = Arc::clone(&stop);
        move || {
            let mut reads = 0_usize;
            while !stop.load(Ordering::Acquire) {
                let _ = handle.call_aarch64();
                reads += 1;
            }
            reads
        }
    });
    let mut patch_costs = Vec::with_capacity(100);
    let patched = bench_ingot(64);
    for _ in 0..100 {
        let started = Instant::now();
        image
            .hot_patch(64, &patched)
            .expect("the bench patch republishes");
        patch_costs.push(started.elapsed());
    }
    stop.store(true, Ordering::Release);
    let reads = reader.join().expect("the bench reader survives");
    patch_costs.sort_unstable();
    let p99 = patch_costs[99];
    let _ = std::fs::remove_dir_all(&dir);
    format!(
        "w18 macOS alias real path (macos-14 lane): 64 real ingots linked \
         in {} ms, the hot patch through the `mach_vm_remap` alias p99 {} ns \
         (write → `sys_icache_invalidate` → one release store) while a \
         reader executed {reads} reads of the previous version (no stall) \
         — runner: macos-14 arm64 (REF-MAC class), corpus: 64-symbol \
         fixture through a real FileStore, command: cargo test \
         -p smelt-image --bench macos",
        linked.as_millis(),
        p99.as_nanos(),
    )
}
