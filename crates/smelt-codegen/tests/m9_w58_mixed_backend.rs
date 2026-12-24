//! W58 acceptance (`docs/ARCHITECTURE.md` §5, Phase P14 — per-function
//! backend mixing, D-04 v6):
//!
//! > "Make backend mixing **per-function** behind a unified ABI contract:
//! >  Forge-tier for the hot patchable subset, LLVM (or Cranelift) for
//! >  everything else, linked through the GOT so cross-backend calls are
//! >  just indirect calls."
//!
//! The §2.4.5 per-crate clause is superseded for the mixed tier: one
//! unsupported body no longer falls the whole crate back — the covered
//! bodies still emit ingots and publish their partial index, the refused
//! bodies are recorded per body with their reasons in the `Tag::MixedEmit`
//! record, and the stock LLVM tier compiles the refused bodies (the
//! driver's measured re-invocation, the rlib stays the artifact of record
//! for downstream). The mixed link ([`link_crate_ingots_mixed`]) binds
//! the covered bodies and reserves every call target the Forge tier did
//! not define as a pending extern symbol; the executing process binds
//! those to the LLVM tier's code through `Image::bind_extern`, so a
//! covered Forge body calls an LLVM-compiled body through the GOT — the
//! unified ABI contract — and this test executes exactly that call.
//!
//! The fixture rides the REAL coordinator edge (INV-07): the driver
//! spawns the workers, the workers load the real `-Zcodegen-backend`
//! dylib at default dev flags. The LLVM-tier twin the covered body calls
//! is the test binary's own LLVM-compiled `w58_llvm_uncovered` — the
//! same algorithm as the fixture's refused body, compiled by stock LLVM.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see the W57 acceptance's note): this test
// binary links the driver's rustc sysroot dylibs through the dev
// dependency.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{FileStore, Ingot, Key, Store, Tag};
use smelt_image::{dev_image_for, host_isa, link_crate_ingots_mixed};

/// The mixed fixture crate: `covered` is inside the D-04 subset (a call
/// plus a checked add), `uncovered` carries a loop (a φ-needing back
/// edge — refused per body, never per crate).
const MIXED_LIB: &str = "\
#[inline(never)]
pub fn covered(a: u64, b: u64) -> u64 {
    uncovered(a, b) + 1
}

#[inline(never)]
pub fn uncovered(a: u64, b: u64) -> u64 {
    let mut total = 0u64;
    let mut i = 0u64;
    while i < b {
        total += a + i;
        i += 1;
    }
    total
}
";

/// The fully covered control crate: one body inside the subset.
const COVERED_LIB: &str = "\
#[inline(never)]
pub fn only(a: u64, b: u64) -> u64 {
    a + b
}
";

/// The fully refused control crate: one body outside the subset.
const REFUSED_LIB: &str = "\
#[inline(never)]
pub fn only(a: u64, b: u64, c: u64) -> u64 {
    a + b + c
}
";

/// The crate names the fixtures plant.
const MIXED: &str = "mixedw58";
const COVERED: &str = "coveredw58";
const REFUSED: &str = "refusedw58";

/// The LLVM-tier twin the covered ingot calls through the GOT: the same
/// algorithm as the fixture's refused `uncovered`, compiled by stock LLVM
/// into this test binary. `#[unsafe(no_mangle)]` is irrelevant to the
/// mixed link (the covered call names the hashed symbol id; the test
/// binds that id to this function's address).
#[unsafe(no_mangle)]
pub extern "C" fn w58_llvm_uncovered(a: u64, b: u64) -> u64 {
    let mut total = 0u64;
    let mut i = 0u64;
    while i < b {
        total += a + i;
        i += 1;
    }
    total
}

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The `smelt-driver` binary, built on demand: the tests drive the real
/// coordinator edge (INV-07), which spawns real worker processes.
fn driver_binary() -> PathBuf {
    let target = target_dir();
    let driver = target.join("smelt-driver");
    let root = target.parent().expect("target has a parent");
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-driver", "--bin", "smelt-driver"])
        .current_dir(root)
        .status()
        .expect("the driver builds");
    assert!(built.success(), "the driver binary builds");
    driver
}

/// The plugin dylib this package built.
fn plugin_dylib() -> PathBuf {
    target_dir().join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w58-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The two-crate workspace copy with a fixture crate planted beside
/// liba/libb: the real workspace the W51–W57 acceptance builds, so the
/// plugin attempt walks the genuine coordinator path.
fn workspace_with(name: &str, crate_name: &str, lib: &str) -> PathBuf {
    let dir = scratch(name);
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, &dir);
    std::fs::create_dir_all(dir.join(crate_name).join("src")).expect("the fixture crate creates");
    std::fs::write(
        dir.join(crate_name).join("Cargo.toml"),
        format!("[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("the manifest writes");
    std::fs::write(dir.join(crate_name).join("src").join("lib.rs"), lib)
        .expect("the lib source writes");
    let members = std::fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    std::fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            "members = [\"liba\", \"libb\"]",
            &format!("members = [\"liba\", \"libb\", \"{crate_name}\"]"),
        ),
    )
    .expect("the workspace members update");
    let lock = std::fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("{lock}\n[[package]]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\n"),
    )
    .expect("the lock updates");
    dir
}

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

/// The default dev flags: the checked edges are ON.
fn build(root: &Path, driver: &Path, plugin: &Path) -> smelt_driver::BuildReport {
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: Some(plugin.to_path_buf()),
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the build succeeds")
}

/// The per-crate ingot index a covered session wrote, decoded from the
/// evidence store.
fn crate_ingots(store: &FileStore, name: &str) -> Vec<(Key, Ingot)> {
    let (_, bytes) = store
        .get(&smelt_cas::crate_ingot_index_key(name))
        .expect("the evidence store probes")
        .unwrap_or_else(|| panic!("`{name}` carries an ingot index (Forge emitted)"));
    let index = smelt_cas::CrateIngotIndex::decode(&bytes).expect("the ingot index decodes");
    index
        .keys()
        .iter()
        .map(|key| {
            let (tag, bytes) = store
                .get(key)
                .expect("the evidence store probes")
                .unwrap_or_else(|| panic!("an indexed ingot is missing from the store"));
            assert!(
                matches!(smelt_cas::Tag::unpack(tag), Some((Tag::Ingot, _))),
                "the record at an ingot key is an ingot"
            );
            let ingot = Ingot::from_bytes(&bytes).expect("the ingot decodes");
            assert_eq!(
                ingot.header().key,
                *key.as_bytes(),
                "the ingot's header key matches the key it is stored under (INV-01)"
            );
            (*key, ingot)
        })
        .collect()
}

/// The stable symbol id of one body owner (the `SYMBOL_LABEL` seam).
fn symbol_of(qualified: &str) -> u64 {
    let folded = Key::domain(smelt_codegen::forge::SYMBOL_LABEL, &[qualified.as_bytes()]);
    let raw: [u8; 8] = folded.as_bytes()[..8]
        .try_into()
        .expect("a 32-byte key has an 8-byte prefix");
    u64::from_le_bytes(raw)
}

/// The mixed covert evidence: the covered body emits, the refused body is
/// recorded per body, and the stock LLVM tier compiles the refused body.
#[test]
fn a_mixed_crate_emits_the_covered_bodies_and_records_the_refused_ones() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );
    let dir = workspace_with("mixed", MIXED, MIXED_LIB);
    let report = build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");

    // The covered body alone is indexed: the refused body is not.
    let ingots = crate_ingots(&evidence, MIXED);
    assert_eq!(
        ingots.len(),
        1,
        "the mixed crate indexes its covered body alone"
    );
    let covered_symbol = symbol_of(&format!("{MIXED}::covered"));
    let refused_symbol = symbol_of(&format!("{MIXED}::uncovered"));
    assert_eq!(
        ingots[0].1.header().symbol,
        covered_symbol,
        "the indexed ingot is the covered body"
    );

    // The mixed-emit telemetry: identity-keyed, one refusal, its reason.
    let mixed = smelt_codegen::handle::mixed_emit_at(&evidence, MIXED)
        .expect("the mixed-emit record reads")
        .expect("the mixed crate carries its mixed-emit record");
    assert_eq!(mixed.covered(), 1, "one covered body");
    assert_eq!(mixed.refused().len(), 1, "one refused body");
    assert_eq!(
        mixed.refused()[0].symbol,
        refused_symbol,
        "the refused body's symbol is recorded"
    );
    assert!(
        mixed.refused()[0].reason.contains("loop back edge"),
        "the refusal reason names the loop: {}",
        mixed.refused()[0].reason
    );
    let identity = evidence
        .get(&smelt_cas::crate_identity_key(MIXED))
        .expect("the identity record probes")
        .expect("the identity record landed");
    assert_eq!(
        mixed.identity(),
        *Key::of(&identity.1).as_bytes(),
        "the mixed record vouches against the live identity derivation"
    );
    assert!(
        evidence
            .get(&smelt_cas::covered_emit_key(MIXED))
            .expect("the evidence store probes")
            .is_none(),
        "a mixed crate never carries the full-coverage vouch"
    );

    // The stock LLVM tier compiled the crate: the rlib is the artifact of
    // record and the trace carries a dispatched CG run for the unit.
    let rlib = dir
        .join("target/smelt/out")
        .join(format!("lib{MIXED}.rlib"));
    assert!(rlib.is_file(), "the LLVM tier's rlib landed: {rlib:?}");
    let dispatched: Vec<_> = report
        .trace
        .runs
        .iter()
        .filter(|run| run.phase == smelt_cas::Phase::Cg && run.dispatched)
        .collect();
    assert!(
        dispatched.iter().any(|run| run.name == MIXED),
        "the stock CG re-invocation ran for the mixed crate: {dispatched:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The unified ABI contract in execution: the covered Forge body's call
/// to the refused body is a GOT-indirect call that the mixed link
/// reserves as a pending extern symbol; binding that symbol to the
/// LLVM-compiled twin (`w58_llvm_uncovered`) and entering the covered
/// ingot runs Forge code calling LLVM code through the GOT — the value
/// is the stock algorithm's answer.
#[test]
fn the_mixed_link_executes_a_covered_body_calling_the_llvm_tier_through_the_got() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("execute", MIXED, MIXED_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, MIXED);
    let covered_symbol = symbol_of(&format!("{MIXED}::covered"));
    let refused_symbol = symbol_of(&format!("{MIXED}::uncovered"));

    // The covered body's call site names the refused symbol through the
    // GOT-indirect relocation the mixed link resolves to a pending extern.
    let covered = &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == covered_symbol)
        .expect("the covered body is indexed")
        .1;
    assert!(
        covered.relocs().iter().any(|reloc| {
            reloc.target == refused_symbol
                && reloc
                    .kind_enum()
                    .is_some_and(smelt_cas::RelocKind::is_got_call)
        }),
        "the covered body's call to the refused body is a GOT-routed call relocation: {:?} (refused {refused_symbol:#x})",
        covered.relocs()
    );

    let mut image = dev_image_for(host_isa()).expect("the dev image maps");
    let mixed = link_crate_ingots_mixed(&evidence, &mut image, MIXED)
        .expect("the mixed link binds the covered body and reserves the extern");
    assert_eq!(
        mixed.externs,
        vec![refused_symbol],
        "the refused body is the one pending extern symbol"
    );
    let covered_binding = mixed
        .link
        .bindings
        .iter()
        .find(|binding| binding.binding.symbol == covered_symbol)
        .expect("the covered body is bound");
    assert_eq!(
        covered_binding.binding.symbol, covered_symbol,
        "the bound body is the covered ingot"
    );

    // The LLVM tier's address for the refused symbol: this test binary's
    // own LLVM-compiled twin.
    let llvm_address = w58_llvm_uncovered as *const () as usize as u64;
    image
        .bind_extern(refused_symbol, llvm_address)
        .expect("the LLVM-tier address publishes through the reserved GOT entry");

    let handle = image
        .entry_handle(covered_symbol)
        .expect("the covered body published through the GOT");
    let answered = if cfg!(target_arch = "aarch64") {
        handle.call_aarch64_words(3, 4)
    } else {
        handle.call_x86_64_words(3, 4)
    };
    // covered(3, 4) = uncovered(3, 4) + 1 = (3+0)+(3+1)+(3+2)+(3+3) + 1.
    assert_eq!(
        answered, 19,
        "the covered Forge body called the LLVM-compiled body through the GOT"
    );
    assert_eq!(
        w58_llvm_uncovered(3, 4) + 1,
        answered,
        "the mixed answer equals the stock LLVM algorithm's"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The regression controls: a fully covered crate keeps the W46 covered
/// gate (no stock CG, `CoveredEmit`, no `MixedEmit`), and a fully refused
/// crate keeps the whole-crate fallback (no index, no `MixedEmit`).
#[test]
fn the_full_coverage_and_full_refusal_tiers_are_unchanged() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let covered_dir = workspace_with("covered", COVERED, COVERED_LIB);
    let covered_report = build(&covered_dir, &driver, &plugin);
    let covered_store =
        FileStore::open(&covered_dir.join("target/smelt/fallbacks.cas")).expect("store opens");
    assert!(
        covered_store
            .get(&smelt_cas::covered_emit_key(COVERED))
            .expect("the evidence store probes")
            .is_some(),
        "a fully covered crate keeps its covered-emit vouch"
    );
    assert!(
        smelt_codegen::handle::mixed_emit_at(&covered_store, COVERED)
            .expect("the evidence store reads")
            .is_none(),
        "a fully covered crate writes no mixed-emit record"
    );
    let covered_cg: Vec<_> = covered_report
        .trace
        .runs
        .iter()
        .filter(|run| run.phase == smelt_cas::Phase::Cg && run.dispatched && run.name == COVERED)
        .collect();
    assert!(
        covered_cg.is_empty(),
        "the covered gate still eliminates the stock CG session: {covered_cg:?}"
    );

    let refused_dir = workspace_with("refused", REFUSED, REFUSED_LIB);
    build(&refused_dir, &driver, &plugin);
    let refused_store =
        FileStore::open(&refused_dir.join("target/smelt/fallbacks.cas")).expect("store opens");
    assert!(
        refused_store
            .get(&smelt_cas::crate_ingot_index_key(REFUSED))
            .expect("the evidence store probes")
            .is_none(),
        "a fully refused crate emits no ingot index"
    );
    assert!(
        smelt_codegen::handle::mixed_emit_at(&refused_store, REFUSED)
            .expect("the evidence store reads")
            .is_none(),
        "a fully refused crate writes no mixed-emit record"
    );
    let refused_rlib = refused_dir
        .join("target/smelt/out")
        .join(format!("lib{REFUSED}.rlib"));
    assert!(
        refused_rlib.is_file(),
        "the fully refused crate keeps the whole-crate stock fallback: {refused_rlib:?}"
    );
    let _ = std::fs::remove_dir_all(&covered_dir);
    let _ = std::fs::remove_dir_all(&refused_dir);
}
