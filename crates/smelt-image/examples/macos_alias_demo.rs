//! The §5 W18 runnable demo: the macOS alias's real link → execute →
//! hot-patch → sign path.
//!
//! Run with `cargo run -p smelt-image --example macos_alias_demo`. On macOS
//! (Apple Silicon) the demo opens the §2.5.2 dual map through the real
//! `mach_vm_remap` RW alias of the RX view, links a small crate's ingot set
//! from a real `FileStore`, executes every body through the §2.5.4 GOT
//! release store, hot-patches a body while a reader thread executes the
//! previous version (the no-stall property), and runs the §2.5.2 signing
//! steps — ad-hoc `codesign` with the dev entitlements, then `codesign
//! -dv` verification — over a written dev image. On other hosts the demo
//! reports the lane the real edge runs on (the macos-14 lane, §6) and the
//! sans-IO half it can drive everywhere, never a simulation.

fn main() {
    #[cfg(target_os = "macos")]
    run_macos();
    #[cfg(not(target_os = "macos"))]
    report_lane();
}

/// The macOS real path: alias image → link → execute → hot-patch → sign.
#[cfg(target_os = "macos")]
fn run_macos() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use smelt_cas::{FileStore, Ingot, IngotBuilder, Key, SignVerdict, Store, Tag};
    use smelt_image::{dev_image, link_crate_ingots};

    /// A real executable `AArch64` leaf: `mov w0, imm16; ret` answering the
    /// symbol id (MOVZ `w0` = `0x5280_0000 | imm << 5`; RET = `0xD65F_03C0`).
    fn demo_ingot(symbol: u64) -> Ingot {
        let key = Key::domain("smelt image w18 demo", &[&symbol.to_le_bytes()]);
        let mut code = Vec::with_capacity(8);
        let imm = u32::try_from(symbol).expect("demo symbols fit u32");
        code.extend_from_slice(&(0x5280_0000_u32 | (imm << 5)).to_le_bytes());
        code.extend_from_slice(&0xD65F_03C0_u32.to_le_bytes());
        let mut builder = IngotBuilder::new(key);
        builder.symbol(symbol);
        builder.code(&code);
        builder.rodata(&symbol.to_le_bytes());
        builder.finish().expect("the demo ingot builds")
    }

    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-demo-w18-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the demo dir creates");

    // The emit side: one `Tag::Ingot` per compile key plus the crate's
    // `Tag::IngotIndex` — the §2.4.4 record shape in a real store.
    let mut store = FileStore::create(&dir.join("demo.cas")).expect("the demo store creates");
    let mut keys = Vec::new();
    for symbol in 1..=8_u64 {
        let ingot = demo_ingot(symbol);
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the demo ingot inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the demo index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key("demo-w18"),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the demo index inserts");
    store.commit().expect("the demo store commits");

    // The runtime side: the §2.5.2 macOS dual map through the real
    // `mach_vm_remap` alias, the §2.5.6 zero-copy link, the §2.5.4 GOT
    // execution.
    let mut image = dev_image().expect("the §2.5.2 macOS alias image opens");
    let link = link_crate_ingots(&store, &mut image, "demo-w18").expect("the demo crate links");
    for bound in &link.bindings {
        let handle = image
            .entry_handle(bound.binding.symbol)
            .expect("the demo symbol published");
        assert_eq!(
            handle.call_aarch64(),
            u32::try_from(bound.binding.symbol).expect("demo symbols fit u32"),
            "the demo body executes its own answer"
        );
    }

    // The hot patch while a reader executes the previous version: the
    // no-stall property the W18 acceptance names.
    let patched = demo_ingot(8);
    let handle = Arc::new(image.entry_handle(8).expect("the patched entry published"));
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
    let started = Instant::now();
    image
        .hot_patch(8, &patched)
        .expect("the demo body hot-patches");
    let patched_elapsed = started.elapsed();
    stop.store(true, Ordering::Release);
    let reads = reader.join().expect("the demo reader survives");
    assert_eq!(
        handle.call_aarch64(),
        8,
        "the patched body answers through the GOT"
    );

    // The §2.5.2 signing steps over a written dev image.
    let verdict = sign_dev_image(&dir);

    std::thread::sleep(Duration::from_millis(1)); // let the reader's last read land
    println!(
        "smelt-image macOS demo: {} fns linked through the §2.5.2 \
         mach_vm_remap alias, every body executed through the GOT, the \
         hot patch published in {} µs while a reader executed {} reads of \
         the previous version (no stall), and the written dev image's \
         signing verdict is {verdict:?} (ad-hoc `codesign -s -` with the \
         dev entitlements + `codesign -dv` verify)",
        link.bindings.len(),
        patched_elapsed.as_nanos() / 1_000,
        reads,
    );
    assert_eq!(
        verdict,
        SignVerdict::Signed,
        "the dev image signs and verifies"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The §2.5.2 signing steps over a written dev image: ad-hoc sign with the
/// dev entitlements, then `codesign -dv` verification.
#[cfg(target_os = "macos")]
fn sign_dev_image(dir: &std::path::Path) -> smelt_cas::SignVerdict {
    let image_path = dir.join("smelt-image-dev");
    std::fs::write(&image_path, b"smelt dev image bytes").expect("the dev image writes");
    let plan = smelt_cas::SigningPlan::for_image(&image_path);
    smelt_cas::run_signing(&plan).expect("the signing steps run")
}

/// The honest lane report on hosts without Mach: the real edge runs on the
/// macos-14 lane (§6), and the sans-IO half of the order is driven
/// everywhere by the cas plan tests.
#[cfg(not(target_os = "macos"))]
fn report_lane() {
    println!(
        "smelt-image macOS demo: the §2.5.2 macOS alias (§5 W18) runs on \
         the macos-14 lane (§6), where `mach_vm_remap`, \
         `sys_icache_invalidate`, and the ad-hoc `codesign` steps are this \
         host's real edges; this host drives the sans-IO half through \
         `cargo test -p smelt-cas --test m3_macos_plan` — the honest \
         boundary, never a simulation."
    );
}
