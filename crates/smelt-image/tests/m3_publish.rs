//! W17 acceptance (`docs/ARCHITECTURE.md` §5, Phase P3):
//!
//! > "**W17 · AArch64 patching + publish ordering on the real image · M ·
//! >  deps: W16.**
//! >  Deliverables: §2.5.3 encodings applied to real emitted code; icache
//! >  invalidate + single release store + membarrier; hot-patch DST
//! >  attached to the real image path.
//! >  Acceptance: `m3_publish.rs` — patch a running fixture's function,
//! >  reader threads acquire the new code, `StaleBinding` planted control
//! >  caught; patch ≤1 µs p99 (recorded).
//! >  Control: reorder store-before-icache ⇒ oracle catches (INV-09)."
//!
//! The evidence attaches to the W16 crate's real path: the patched
//! function and its replacement arrive through `link_crate_ingots` from a
//! real `FileStore`, the readers execute through the §2.5.4 GOT release
//! store of the Linux dual map, and the publish journal ([`Image`]'s
//! per-publish membarrier record) pins the ordering on every publish. The
//! `AArch64` words are verified on the bytes the real link wrote —
//! executing them is the `AArch64` lane's (§5 W18's macOS leg and the ARM
//! fixtures; reported not-run on the x86-64 lane per §0's environment
//! honesty, exactly like the plan's macOS deferrals).

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::path::Path;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::sync::{Arc, Mutex};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::time::Instant;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_cas::{
    FileStore, Ingot, IngotBuilder, Key, Reloc, RelocKind, Store, Tag, aarch64, sync_core_pipelines,
};
use smelt_cas::{
    Violation, planted_publish_reorder, planted_relayout_stale_publish, planted_sync_core_skip,
};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_image::{dev_image, link_crate_ingots};

/// The reader workload per thread: long enough that a patch lands mid-run,
/// short enough that the acceptance stays quick.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const READER_ITERATIONS: usize = 20_000;

/// The patch cycle the patcher runs while the readers execute.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const PATCH_CYCLE: usize = 50;

/// A real executable x86-64 body: `mov eax, imm32; ret` answering
/// `answer`, so a reader's observation identifies the exact version.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn version_ingot(symbol: u64, generation: u8) -> Ingot {
    let answer = 17_u32 + u32::from(generation) * 17;
    let key = Key::domain(
        "smelt image w17 publish",
        &[&symbol.to_le_bytes(), &generation.to_le_bytes()],
    );
    let mut code = Vec::with_capacity(6);
    code.push(0xB8); // mov eax, imm32
    code.extend_from_slice(&answer.to_le_bytes());
    code.push(0xC3); // ret
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&code);
    builder.rodata(&answer.to_le_bytes());
    builder.finish().expect("the version ingot builds")
}

/// Write one crate's two versions into a real `FileStore` under the §2.4.4
/// record shape, returning the store. The loader's index order is
/// increasing key order, and the two versions share one symbol, so they
/// load as two links into two fresh images (a re-link is a conflict by
/// §2.5.6).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn version_store(dir: &Path, name: &str, versions: &[Ingot]) -> FileStore {
    let mut store = FileStore::create(&dir.join("publish.cas")).expect("the store creates");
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

/// §5 W17: "patch a running fixture's function, reader threads acquire the
/// new code" — with the §2.5.4 ordering pinned by the publish journal, and
/// the patch budget recorded (INV-12).
// The §2.5.2 dual map is the Linux memfd two-mmap, and macOS with §5 W18's
// `mach_vm_remap` alias: the fixture executes only where its machine code executes,
// so the test is the §6 linux-x86-64 lane's (the repo's platform-gate
// convention, as in `m2_forge_real.rs`).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn readers_acquire_the_patched_version_through_the_got() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w17-readers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");

    // The fixture: the running version arrives through the real store
    // edge (one symbol, one record — a re-link of the same symbol is a
    // conflict by §2.5.6); the patch payload is the fresh compile of the
    // same symbol (a hot patch is a new version, not a re-link).
    let v0 = version_ingot(9, 0);
    let store = version_store(&dir, "readers", &[v0]);
    let patched = version_ingot(9, 1);
    let republished = version_ingot(9, 0);

    let mut image = dev_image().expect("the §2.5.1 dev reservation opens");
    let link = link_crate_ingots(&store, &mut image, "readers")
        .expect("the running version links through the real store edge");
    assert_eq!(link.bindings.len(), 1, "the running version indexed");

    // The versions share one symbol, so the index order links v0 first and
    // the patch path re-publishes the entry the readers hold.
    let symbol = link.bindings[0].binding.symbol;
    let handle = Arc::new(image.entry_handle(symbol).expect("the entry published"));

    // Four readers execute through the GOT with no lock (§2.5.4: "no
    // reader sees a half-patched function"), recording every observation.
    // Each reader signals readiness after its first observation — the
    // patcher must not start its cycle until all four are live, or a
    // loaded runner could finish the patch window before the readers
    // schedule (the acquisition evidence would be vacuous).
    let observations: Arc<Mutex<Vec<u32>>> = Arc::new(Mutex::new(Vec::new()));
    let ready = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..4 {
        let handle = Arc::clone(&handle);
        let observations = Arc::clone(&observations);
        let ready = Arc::clone(&ready);
        let stop = Arc::clone(&stop);
        readers.push(std::thread::spawn(move || {
            let mut seen_here = 0_usize;
            loop {
                let answer = handle.call_x86_64();
                observations
                    .lock()
                    .expect("the observation log opens")
                    .push(answer);
                seen_here += 1;
                if seen_here == 1 {
                    ready.fetch_add(1, Ordering::Release);
                }
                if stop.load(Ordering::Acquire) && seen_here >= READER_ITERATIONS {
                    break;
                }
            }
        }));
    }

    // Wait for the readers to be live, then re-publish the entry between
    // the two versions while they run — the running fixture's function is
    // patched.
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while ready.load(Ordering::Acquire) < 4 {
        assert!(
            Instant::now() < deadline,
            "the readers never came up under load"
        );
        std::thread::yield_now();
    }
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
    // The readers must span the patch window: hold them open until the
    // patcher is done (each keeps executing past the stop flag to its
    // minimum count, so the last cycles still have live readers).
    stop.store(true, Ordering::Release);

    for reader in readers {
        reader.join().expect("the reader thread survives");
    }
    let seen = observations.lock().expect("the observation log opens");
    let saw_v0 = seen.contains(&17);
    let saw_v1 = seen.contains(&34);
    assert!(
        seen.iter().all(|answer| *answer == 17 || *answer == 34),
        "every observation is one of the published versions (INV-09)"
    );
    assert!(
        saw_v0 && saw_v1,
        "the readers acquired the patched code mid-run: saw_v0={saw_v0} saw_v1={saw_v1}"
    );

    // The §2.5.4 ordering pinned on the real path: every publish's journal
    // entry reports the membarrier issued while the kernel supports it.
    let journal = image.publish_journal();
    assert_eq!(journal.len(), 1 + PATCH_CYCLE * 2, "one entry per publish");
    if sync_core_pipelines() {
        assert!(
            journal.iter().all(|issued| *issued),
            "every publish issued the sync-core membarrier while the kernel \
             supports it"
        );
    }

    // The patch budget (§5 W17: "patch ≤1 µs p99 (recorded)"): the p99 of
    // the patch cycle, printed with the INV-12 tuple. The sandbox is
    // development class (R6): the REF-class gate is G3.
    patch_costs.sort_unstable();
    let p50 = patch_costs[patch_costs.len() / 2];
    let p99 = patch_costs[patch_costs.len() * 99 / 100];
    println!(
        "w17 patch budget: {PATCH_CYCLE} hot-patch cycles, p50 {} µs p99 {} µs \
         against the ≤1 µs derivation (the publish path includes the \
         sync-core membarrier the kernel supports) — runner: linux x86-64 \
         sandbox (development class, REF-class gate pending G3), corpus: \
         single-symbol dual-version fixture, command: cargo test \
         -p smelt-image --test m3_publish",
        p50.as_nanos() / 1_000,
        p99.as_nanos() / 1_000
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// §5 W17: "§2.5.3 encodings applied to real emitted code" — the `AArch64`
/// GOT trampoline the real link writes at an `AdrpLdrGot` call site is
/// exactly the plan's `adrp(x16,pc,got_addr) + ldr(x16,x16,imm) + blr(x16)`
/// composition at the real pc and real GOT address (the returning-call
/// form: the callee's `RET` must return past the call — the m2_forge /
/// m3_image_runtime / m3_relayout pins carry the same word). The x86-64 `RipRel`
/// leg executes through the same link (`m3_link_real.rs`); executing these
/// words is the `AArch64` lane's, not-run on this host.
// The §2.5.2 dual map is the Linux memfd two-mmap, and macOS with §5 W18's
// `mach_vm_remap` alias: the fixture executes only where its machine code executes,
// so the test is the §6 linux-x86-64 lane's (the repo's platform-gate
// convention, as in `m2_forge_real.rs`).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_trampolines_the_real_link_writes_match_the_plan_encodings() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w17-encodings-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");

    // The callee and the caller arrive through the real store edge: the
    // caller carries one `AdrpLdrGot` relocation naming the callee's
    // symbol (§2.5.6's cross-function form), its code holds the 12-byte
    // span the forge reserves.
    let mut store = FileStore::create(&dir.join("encodings.cas")).expect("the store creates");
    let callee_key = Key::domain("smelt image w17 callee", &[&7_u64.to_le_bytes()]);
    let mut callee = IngotBuilder::new(callee_key);
    callee.symbol(7);
    callee.code(&[0xC3]);
    let callee = callee.finish().expect("the callee builds");
    let entry_key = Key::domain("smelt image w17 caller", &[&1_u64.to_le_bytes()]);
    let mut entry = IngotBuilder::new(entry_key);
    entry.symbol(1);
    entry.code(&[0x90; 12]);
    entry.reloc(Reloc::new(0, RelocKind::AdrpLdrGot, 7));
    let site = entry.finish().expect("the trampoline site builds");
    let index = smelt_cas::CrateIngotIndex::new(vec![callee_key, entry_key]);
    let encoded = index.encode().expect("the index encodes");
    for ingot in [&callee, &site] {
        store
            .insert(
                Key::from_bytes(ingot.header().key),
                Tag::Ingot.pack(false),
                &ingot.to_bytes(),
            )
            .expect("the record inserts");
    }
    store
        .insert(
            smelt_cas::crate_ingot_index_key("encodings"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index inserts");
    store.commit().expect("the store commits");

    let mut image = dev_image().expect("the §2.5.1 dev reservation opens");
    let link =
        link_crate_ingots(&store, &mut image, "encodings").expect("the encoding fixture links");
    let caller_binding = &link.bindings[1].binding;
    assert_eq!(caller_binding.symbol, 1, "the caller is the second link");

    // The words the real link wrote at the reserved span. The trampoline
    // targets the *callee's* GOT entry (§2.5.1 invariant 1: calls reach
    // their target through the entry the hot patch re-publishes), not the
    // caller's own — the callee bound first, so its entry is 0.
    let span = image
        .code_at(caller_binding.slot_addr, caller_binding.code_len)
        .expect("the caller slot reads");
    let pc = caller_binding.slot_addr;
    let callee_entry = link.bindings[0].binding.got_entry;
    let got_addr = image.layout().got_base
        + u64::try_from(callee_entry).expect("the entry fits u64")
            * u64::try_from(smelt_cas::GOT_ENTRY_BYTES).expect("the entry width fits u64");
    let expected = [
        aarch64::adrp(16, pc, got_addr),
        aarch64::ldr(
            16,
            16,
            u32::try_from((got_addr & 0xFFF) / 8).expect("the imm fits"),
        ),
        aarch64::blr(16),
    ];
    for (index, word) in expected.iter().enumerate() {
        let expected_word = *word;
        let bytes = &span[index * 4..index * 4 + 4];
        let written = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        assert_eq!(
            written, expected_word,
            "trampoline word {index} at pc {pc:#x}: the real link wrote \
             {written:#010x}, the §2.5.3 composition is {expected_word:#010x}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// §5 W17's controls, pinned beside the real path: the reordered publish
/// (store before icache), the skipped sync-core step, and the stale
/// relayout publish each surface their oracle violation (INV-09's "skip
/// icache or store out of order ⇒ oracle catches"; the acceptance's
/// `StaleBinding` control).
#[test]
fn the_planted_publishing_bugs_are_caught() {
    let reordered = planted_publish_reorder();
    assert!(
        reordered
            .violations
            .iter()
            .any(|violation| matches!(violation, Violation::WrongBytes)),
        "the store-before-icache reorder must surface WrongBytes (INV-09)"
    );

    // The skipped sync-core step is only a violation where the kernel
    // carries the call: on macOS the step is not available and an honest
    // publish journals its absence.
    if smelt_cas::sync_core_pipelines() {
        let unsynced = planted_sync_core_skip();
        assert!(
            unsynced
                .violations
                .iter()
                .any(|violation| matches!(violation, Violation::SkippedSyncCore)),
            "the skipped sync-core step must surface SkippedSyncCore"
        );
    }

    let stale = planted_relayout_stale_publish();
    assert!(
        stale
            .violations
            .iter()
            .any(|violation| matches!(violation, Violation::StaleBinding)),
        "the relayout publish skip must surface StaleBinding"
    );
}
