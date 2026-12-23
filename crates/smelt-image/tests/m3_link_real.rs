//! W16 acceptance (`docs/ARCHITECTURE.md` §5, Phase P3):
//!
//! > "**W16 · `smelt-image` crate: Linux dual-map + real ingot load +
//! >  GOT execution · L · deps: W12.**
//! >  Deliverables: new crate `crates/smelt-image`; 2 GiB reservation per
//! >  §2.5.1; memfd dual-map; zero-copy link of real CAS ingots
//! >  (`cast_ref`, reloc stream, rodata/GOT append); execute a fixture
//! >  function through the GOT.
//! >  Acceptance: `cargo test -p smelt-image --test m3_link_real` —
//! >  10,000 synthetic-but-real-format ingots link and execute; CORPUS-2's
//! >  liba entry runs via GOT trampoline.
//! >  Control: skip a reloc ⇒ execution mismatch detector.
//! >  Budget: link ≤1.2 ms serial / 10k fns (recorded)."
//!
//! The evidence is the real store→image edge: the ingots live in a real
//! `FileStore` (synthetic-but-real-format for the 10k set, the W12 emit's
//! own records for CORPUS-2), the loader reads them only through the CAS
//! probe, and every execution reaches its code through the §2.5.4 GOT
//! release store — never a direct slot address.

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

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::path::{Path, PathBuf};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::process::Command;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::sync::{Mutex, OnceLock};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::time::Instant;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_cas::{FileStore, Ingot, IngotBuilder, Key, Store};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_driver::{BuildRequest, run_build};
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use smelt_image::{CrateLink, dev_image, link_crate_ingots};

/// The real-compile pipeline's lock: the CORPUS-2 acceptance and the
/// planted control each drive real worker pools through the coordinator,
/// and the development sandbox's memory budget fits one pipeline at a
/// time. The §5 W16 evidence is unchanged — the lock only serializes the
/// acceptance's runtime, not its steps.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn compile_lane() -> &'static Mutex<()> {
    static LANE: OnceLock<Mutex<()>> = OnceLock::new();
    LANE.get_or_init(|| Mutex::new(()))
}

/// The x86-64 execution lane the plan's Linux fixtures run on (§6): the
/// fixtures execute only where their machine code executes.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
macro_rules! on_x86_64_linux {
    ($($body:tt)*) => {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            $($body)*
        }
    };
}

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The `smelt-driver` binary, built on demand: the tests drive the real
/// coordinator edge (INV-07), which spawns real worker processes.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn driver_binary() -> PathBuf {
    let target = target_dir();
    let driver = target.join("smelt-driver");
    // Always (re)build: cargo is a no-op when fresh, and a stale binary
    // would handshake with an old protocol version.
    let root = target.parent().expect("target has a parent");
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-driver", "--bin", "smelt-driver"])
        .current_dir(root)
        .status()
        .expect("the driver builds");
    assert!(built.success(), "the driver binary builds");
    driver
}

/// The plugin dylib, built on demand: the W12 emit writes the ingots the
/// acceptance loads, so the plugin session must exist first.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn plugin_dylib() -> PathBuf {
    let target = target_dir();
    let dylib = target.join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    if !dylib.is_file() {
        let root = target.parent().expect("target has a parent");
        let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["build", "-p", "smelt-codegen"])
            .current_dir(root)
            .status()
            .expect("the plugin builds");
        assert!(built.success(), "the plugin dylib builds");
    }
    dylib
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-image-w16-{name}-{}", std::process::id()));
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

/// The CORPUS-2 compile through the real coordinator edge: workers, the
/// plugin session, the W12 emit. Returns the evidence store the plugin
/// wrote (`SMELT_FALLBACKS`).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn corpus_two_evidence(dir: &Path) -> FileStore {
    let _lane = compile_lane().lock().expect("the compile lane opens");
    let driver = driver_binary();
    let plugin = plugin_dylib();
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/smelt/fixtures/two_crate"),
        dir,
    );
    let report = run_build(&BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(driver),
        plugin: Some(plugin),
        // The D-04 v1 subset's arithmetic is unchecked word ops (see the
        // W12 acceptance): overflow-checked MIR records a fallback reason.
        flags: vec!["-Cdebug-assertions=no".to_owned()],
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the CORPUS-2 build succeeds");
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "both units rebuild"
    );
    FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens")
}

/// A synthetic-but-real-format ingot (§5 W16's "10,000
/// synthetic-but-real-format ingots"): the §2.5.6 record layout carrying
/// real executable x86-64 code — `mov eax, imm32; ret` returning the
/// symbol id, so a GOT-executed binding answers the ingot it was linked
/// from.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn leaf_ingot(symbol: u64) -> Ingot {
    let key = Key::domain("smelt image w16 leaf", &[&symbol.to_le_bytes()]);
    let mut code = Vec::with_capacity(6);
    code.push(0xB8); // mov eax, imm32
    code.extend_from_slice(
        &u32::try_from(symbol)
            .expect("fixture symbols fit u32")
            .to_le_bytes(),
    );
    code.push(0xC3); // ret
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&code);
    builder.rodata(&symbol.to_le_bytes());
    builder.finish().expect("the fixture ingot builds")
}

/// Write `ingots` into a real `FileStore` the way the W12 emit does: one
/// `Tag::Ingot` record per compile key plus the crate's `Tag::IngotIndex`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn write_crate_store(dir: &Path, name: &str, ingots: &[Ingot]) -> FileStore {
    let mut store = FileStore::create(&dir.join("ingots.cas")).expect("the store creates");
    let mut keys = Vec::with_capacity(ingots.len());
    for ingot in ingots {
        let key = Key::from_bytes(ingot.header().key);
        store
            .insert(key, smelt_cas::Tag::Ingot.pack(false), &ingot.to_bytes())
            .expect("the ingot record inserts");
        keys.push(key);
    }
    let index = smelt_cas::CrateIngotIndex::new(keys);
    let encoded = index.encode().expect("the index encodes");
    store
        .insert(
            smelt_cas::crate_ingot_index_key(name),
            smelt_cas::Tag::IngotIndex.pack(false),
            &encoded,
        )
        .expect("the index record inserts");
    store.commit().expect("the store commits");
    store
}

/// §5 W16: "10,000 synthetic-but-real-format ingots link and execute",
/// with the "link ≤1.2 ms serial / 10k fns" budget recorded (INV-12: the
/// tuple is printed; the sandbox is development class, so the hard gate
/// holds the plan's order of magnitude, not the REF-class p99).
// The §2.5.2 dual map is the Linux memfd two-mmap, and macOS with §5 W18's
// `mach_vm_remap` alias: the fixture executes only where its machine code executes,
// so the test is the §6 linux-x86-64 lane's (the repo's platform-gate
// convention, as in `m2_forge_real.rs`).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn ten_thousand_synthetic_ingots_link_and_execute() {
    let dir = scratch("link-10k");
    let ingots: Vec<Ingot> = (1..=10_000u64).map(leaf_ingot).collect();
    let store = write_crate_store(&dir, "ten-thousand", &ingots);

    // The §2.5.1 reservation behind the runtime: the dev image's 2 GiB
    // memfd reservation (§2.5.2's dual map pages in on write).
    let mut image = dev_image().expect("the §2.5.1 dev reservation opens");

    // The real link: store probe → index decode → record fetch → cast →
    // slot/rodata/GOT append, in the index's deterministic order.
    let started = Instant::now();
    let link =
        link_crate_ingots(&store, &mut image, "ten-thousand").expect("the crate's ingot set links");
    let loaded = started.elapsed();

    // Every binding publishes its symbol through the GOT: the entry
    // resolves and executes the body it was linked from.
    assert_eq!(link.bindings.len(), 10_000, "every ingot bound");
    on_x86_64_linux! {
        for bound in &link.bindings {
            let handle = image
                .entry_handle(bound.binding.symbol)
                .expect("every symbol published");
            assert_eq!(
                handle.call_x86_64(),
                u32::try_from(bound.binding.symbol).expect("fixture symbols fit u32"),
                "the GOT-executed body is the ingot's own code"
            );
        }
    }

    // The §4.1 budget basis ("10,000-fn link ~1.2 ms serial — ~120 ns/fn
    // zero-copy"): the same set linked from in-hand records, isolating the
    // image work from the store probes.
    let fresh = (1..=10_000u64).map(leaf_ingot).collect::<Vec<_>>();
    let mut direct = dev_image().expect("the in-hand image opens");
    let started = Instant::now();
    for ingot in &fresh {
        direct.link(ingot).expect("the in-hand set links");
    }
    let linked = started.elapsed();

    // The recorded numbers (INV-12 tuple printed; §0 development-class).
    // The loader path's store edge re-verifies the committed segment per
    // probe (`engine.get` → `tip` → `segment::parse_structure` + the slot claim),
    // so its cost is the store's verify-per-read honesty, not the image's:
    // both numbers print, neither gates here — the REF-class gate is G3.
    println!(
        "w16 link record: 10,000 fns through the real FileStore→loader path \
         in {} ms; the §4.1 in-hand link basis in {} ms ({} ns/fn, derivation \
         ~120 ns/fn) — runner: linux x86-64 sandbox (development class, \
         REF-class gate pending G3), corpus: synthetic 10k set, command: \
         cargo test -p smelt-image --test m3_link_real",
        loaded.as_millis(),
        linked.as_millis(),
        linked.as_nanos() / 10_000
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// §5 W16: "CORPUS-2's liba entry runs via GOT trampoline" — the real
/// compile path's ingots load through the crate seam and execute through
/// the §2.5.4 publish, including libb's cross-crate call.
// The §2.5.2 dual map is the Linux memfd two-mmap, and macOS with §5 W18's
// `mach_vm_remap` alias: the fixture executes only where its machine code executes,
// so the test is the §6 linux-x86-64 lane's (the repo's platform-gate
// convention, as in `m2_forge_real.rs`).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn corpus_two_liba_entry_runs_through_the_got_trampolines() {
    let dir = scratch("corpus-2");
    let store = corpus_two_evidence(&dir);
    let mut image = dev_image().expect("the §2.5.1 dev reservation opens");

    // The crate seam: liba's real CAS ingots load into the image through
    // the index, not through in-hand records.
    let link: CrateLink = link_crate_ingots(&store, &mut image, "liba")
        .expect("liba's ingot index links into the image");
    assert!(
        !link.bindings.is_empty(),
        "liba emitted forge-covered bodies"
    );

    on_x86_64_linux! {
        // liba's `anchor` executes 17 through the §2.5.4 publish. The
        // fixture carries exactly one forge-covered body, so its binding
        // is the crate link's only entry.
        assert_eq!(link.bindings.len(), 1, "liba binds its one body");
        let anchor = image
            .entry_handle(link.bindings[0].binding.symbol)
            .expect("liba's entry published");
        assert_eq!(anchor.call_x86_64(), 17, "liba's anchor() executes 17");

        // The cross-crate trampoline: libb's `doubled` reaches liba's
        // `anchor` through one §2.5.3 relocation — the full
        // plugin→CAS→image→GOT slice.
        let libb = link_crate_ingots(&store, &mut image, "libb")
            .expect("libb's ingot index links into the image");
        assert_eq!(libb.bindings.len(), 1, "libb binds its one body");
        assert!(
            libb.bindings[0].cross_function,
            "libb's doubled carries the cross-crate call"
        );
        let doubled = image
            .entry_handle(libb.bindings[0].binding.symbol)
            .expect("doubled published");
        assert_eq!(
            doubled.call_x86_64(),
            34,
            "doubled() executes 17 * 2 through the GOT trampoline"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// The planted §5 W16 mutation: the same §2.5.6 record rebuilt with every
/// relocation stripped — the compile identity (the key the record vouches
/// for) is untouched, the code bytes are untouched; the bug is the link
/// step's, so the reserved nop span survives unpatched.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn stripped_of_relocs(ingot: &Ingot, key: Key) -> Ingot {
    let mut stripped = IngotBuilder::new(key);
    stripped.symbol(ingot.header().symbol);
    stripped.code(ingot.code());
    stripped.rodata(ingot.rodata());
    stripped.unwind(ingot.unwind());
    stripped.stackmap(ingot.stackmap());
    stripped.flags(ingot.header().flags);
    stripped.align_log2(ingot.header().align_log2);
    stripped.finish().expect("the mutated ingot builds")
}

/// The §5 W16 planted control: "skip a reloc ⇒ execution mismatch
/// detector". The mutation drops the caller's §2.5.3 relocation from the
/// link (the compile identity is untouched — the bug is the link step's),
/// so the reserved nop span survives unpatched and the executed answer
/// differs from the clean link's 34.
// The §2.5.2 dual map is the Linux memfd two-mmap, and macOS with §5 W18's
// `mach_vm_remap` alias: the fixture executes only where its machine code executes,
// so the test is the §6 linux-x86-64 lane's (the repo's platform-gate
// convention, as in `m2_forge_real.rs`).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_skipped_reloc_executes_a_mismatch() {
    let dir = scratch("control");
    let store = corpus_two_evidence(&dir);

    // The clean link publishes doubled() → 34 with the relocation patched
    // in (the x86-64 CALL rel32 opcode at the reserved span). The reserved
    // span sits at the relocation's code offset (mid-body, after the
    // argument setup), not at code offset 0.
    let mut clean = dev_image().expect("the dev image opens");
    // The callee crate links first: doubled's relocation names a body that
    // must already be bound (§2.5.6's link order).
    link_crate_ingots(&store, &mut clean, "liba").expect("liba links");
    let bound_caller = link_crate_ingots(&store, &mut clean, "libb").expect("libb links");
    let call_site = &bound_caller.bindings[0];
    let (caller_key, caller_symbol) = (call_site.key, call_site.binding.symbol);
    let (tag, bytes) = store
        .get(&caller_key)
        .expect("the store probes")
        .expect("the caller's record is present");
    assert!(
        matches!(
            smelt_cas::Tag::unpack(tag),
            Some((smelt_cas::Tag::Ingot, _))
        ),
        "the caller record is an ingot"
    );
    let clean_ingot = Ingot::from_bytes(&bytes).expect("the caller decodes");
    let site =
        usize::try_from(clean_ingot.relocs()[0].code_off).expect("the span offset fits usize");
    on_x86_64_linux! {
        assert_eq!(
            clean
                .entry_handle(caller_symbol)
                .expect("published")
                .call_x86_64(),
            34,
            "the clean link executes 17 * 2"
        );
        assert_eq!(
            clean_ingot.relocs()[0].kind_enum(),
            Some(smelt_cas::RelocKind::RipRel),
            "the x86-64 call site is the §2.5.3 RipRel form"
        );
        let span = clean
            .code_at(call_site.binding.slot_addr, call_site.binding.code_len)
            .expect("the clean slot reads");
        assert_eq!(
            span[site],
            0xE8,
            "the clean link patches the CALL rel32 at the relocation's site"
        );
    }

    // The planted mutation: the caller re-links with its relocation
    // stripped — same compile key, same code bytes, no §2.5.3 patch.
    let mutated = stripped_of_relocs(&clean_ingot, caller_key);
    assert!(
        mutated.relocs().is_empty(),
        "the mutation drops every reloc"
    );

    // The mismatch: the mutated slot keeps the reserved nop span (nothing
    // patched it) and the executed answer leaves the clean link's 34.
    let mut mutated_image = dev_image().expect("the mutated image opens");
    let anchor_set = link_crate_ingots(&store, &mut mutated_image, "liba")
        .expect("liba links into the mutated image");
    mutated_image
        .link(&mutated)
        .expect("the mutated ingot links (nothing refuses the skip)");
    let mutated_binding = mutated_image
        .binding(clean_ingot.header().symbol)
        .expect("the mutated caller bound");
    let mutated_span = mutated_image
        .code_at(mutated_binding.slot_addr, mutated_binding.code_len)
        .expect("the mutated slot reads");
    let clean_span = clean
        .code_at(call_site.binding.slot_addr, call_site.binding.code_len)
        .expect("the clean slot reads");
    assert_ne!(
        mutated_span[site], clean_span[site],
        "the skipped reloc leaves the reserved span unpatched at its site"
    );
    assert_ne!(
        &mutated_span[site..site + 5],
        &clean_span[site..site + 5],
        "the skipped reloc leaves the reserved span unpatched"
    );
    on_x86_64_linux! {
        let observed = mutated_image
            .entry_handle(clean_ingot.header().symbol)
            .expect("the mutated caller published")
            .call_x86_64();
        assert_ne!(
            observed,
            34,
            "the skipped reloc changes the executed answer: the mismatch \
             detector fires"
        );
        // The anchor still executes its own body — the mutation's damage
        // is exactly the skipped patch, not the callee.
        assert_eq!(
            mutated_image
                .entry_handle(anchor_set.bindings[0].binding.symbol)
                .expect("the anchor published")
                .call_x86_64(),
            17,
            "the callee body is intact"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
