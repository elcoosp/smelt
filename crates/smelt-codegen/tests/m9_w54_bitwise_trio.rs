//! W54 acceptance (`docs/ARCHITECTURE.md` §5, Phase P12) — the total
//! bitwise trio on the real MIR path, quoted from the plan order:
//!
//! > "**W54 · D-04 subset v3 — the total bitwise trio on the real MIR
//! >  path · M · smelt-codegen (forge.rs — the `:832` refuse arm
//! >  shrinks; BitXor already rides `Op::Xor` :816) + smelt-cas
//! >  (forge.rs)** ... Acceptance: BitAnd/BitOr/BitXor bodies emit ingots
//! >  through the real plugin (no panic edge — clean growth); differential
//! >  execution value-identical vs stock (operand sets incl. 0, all-ones,
//! >  alternating patterns); a corpus/fixture leaf using the bitwise trio
//! >  flips refused→covered (the coverage clause); INV-04 + build-twice
//! >  byte-identity + honest fallback for the rest."
//!
//! The FIRST RED the plan pins: a fixture body `a & b` / `a | b` through
//! the REAL plugin currently falls back at the refuse arm — the crate
//! carries no ingot index at all (the §2.4.5 whole-crate degradation), so
//! the coverage clause below is red before the emitter grows the
//! `BitAnd`/`BitOr` arms. The differential rides the W51 discipline (the
//! forged word equals the host's stock-semantics word, through the real
//! driver + loaded plugin + the W16 image link path) on the operand sets
//! the acceptance names: 0, all-ones, the alternating patterns, and the
//! generator's own magnitudes. The `AArch64` AND/ORR encodings are
//! byte-pinned at the `smelt_cas::forge` level only — feature-gated
//! not-run on this host (W18's standing lane), never executed here.

#![feature(rustc_private)]
extern crate rustc_driver as rustc_driver_impl;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{Body, CompileId, FileStore, Ingot, Inst, Key, Store, Tag, emit};
use smelt_driver::{BuildReport, BuildRequest, run_build};

/// The workspace target dir (the `m9_w51` convention).
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The `smelt-driver` binary, built on demand (the `m9_w51` convention).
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

/// The plugin dylib, always (re)built (the `m9_w51` convention).
fn plugin_dylib() -> PathBuf {
    let target = target_dir();
    let plugin = target.join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let root = target.parent().expect("target has a parent");
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-codegen"])
        .current_dir(root)
        .status()
        .expect("the plugin builds");
    assert!(built.success(), "the plugin dylib builds");
    plugin
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w54-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The bitwise crate's source: the trio's three bodies (the `&`/`|` arms
/// are the W54 growth; `^` already rides `Op::Xor`), word-valued with two
/// arriving args each — the differential drives them through
/// `call_x86_64_words`.
const BITWISE_LIB: &str = "pub fn band(a: u64, b: u64) -> u64 {\n    a & b\n}\n\n\
                           pub fn bor(a: u64, b: u64) -> u64 {\n    a | b\n}\n\n\
                           pub fn bxor(a: u64, b: u64) -> u64 {\n    a ^ b\n}\n";

/// The honest-fallback control: a body the D-04 subset still refuses —
/// the whole crate falls back and carries NO ingot index (the §2.4.5
/// degradation stays honest). The division control joined the subset
/// with W57 and the unary-neg control with W65, so the control is a
/// three-argument body (outside the two-register mini-ABI, `MAX_ARGS`).
const FALLBACK_LIB: &str = "pub fn hrefused(a: i64, b: i64, c: i64) -> i64 {\n    a + b + c\n}\n";

/// The two-crate-plus-two workspace: the fixture's liba/libb ride along
/// (their bodies stay covered), the bitwise crate carries the trio, the
/// fallback crate carries the refused body.
fn workspace_bitwise(name: &str) -> PathBuf {
    let dir = scratch(name);
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, &dir);
    for (crate_name, lib) in [("bitwise", BITWISE_LIB), ("fallbackcr", FALLBACK_LIB)] {
        let crate_dir = dir.join(crate_name);
        fs::create_dir_all(crate_dir.join("src")).expect("the added crate creates");
        fs::write(
            crate_dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
            ),
        )
        .expect("the manifest writes");
        fs::write(crate_dir.join("src/lib.rs"), lib).expect("the lib source writes");
    }
    let members = fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            "members = [\"liba\", \"libb\"]",
            "members = [\"liba\", \"libb\", \"bitwise\", \"fallbackcr\"]",
        ),
    )
    .expect("the workspace members update");
    let lock = fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    fs::write(
        dir.join("Cargo.lock"),
        format!(
            "{lock}\n[[package]]\nname = \"bitwise\"\nversion = \"0.1.0\"\n\n\
             [[package]]\nname = \"fallbackcr\"\nversion = \"0.1.0\"\n"
        ),
    )
    .expect("the lock updates");
    dir
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the copy root creates");
    for entry in fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}

/// The DEFAULT dev flags, two workers, the plugin attempt live (the
/// `m9_w51` convention).
fn build(root: &Path, driver: &Path, plugin: &Path) -> BuildReport {
    run_build(&BuildRequest {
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

/// The per-crate ingot index one session wrote; `None` is the honest
/// whole-crate fallback shape (the crate carried a body the subset
/// refuses — the index simply is not there).
fn crate_ingots(store: &FileStore, name: &str) -> Option<Vec<Ingot>> {
    let (_, bytes) = store
        .get(&smelt_cas::crate_ingot_index_key(name))
        .expect("the evidence store probes")?;
    let index = smelt_cas::CrateIngotIndex::decode(&bytes).expect("the ingot index decodes");
    Some(
        index
            .keys()
            .iter()
            .map(|key| {
                let (tag, bytes) = store
                    .get(key)
                    .expect("the evidence store probes")
                    .unwrap_or_else(|| panic!("an indexed ingot is missing from the store"));
                assert!(
                    matches!(Tag::unpack(tag), Some((Tag::Ingot, _))),
                    "the record at an ingot key is an ingot"
                );
                let ingot = Ingot::from_bytes(&bytes).expect("the ingot decodes");
                assert_eq!(
                    ingot.header().key,
                    *key.as_bytes(),
                    "the ingot's header key matches the key it is stored under (INV-01)"
                );
                ingot
            })
            .collect(),
    )
}

/// Decode one compiled arm body into its instruction words (one A64
/// instruction = four bytes; the pin bodies carry no trailing bytes).
fn arm_words(compiled: &Ingot) -> Vec<u32> {
    let (words, _rest) = compiled.code().as_chunks::<4>();
    words.iter().map(|word| u32::from_le_bytes(*word)).collect()
}

/// A body owner's crate-qualified path.
type BodyName = &'static str;

/// The stock comparator word for one body.
type StockWord = fn(u64, u64) -> u64;

/// The `AArch64` pin's fixture compile identity (the `m2_forge` convention:
/// 32 stable bytes a caller derives).
fn w54_pin_id() -> CompileId {
    let mut raw = [0_u8; 32];
    raw[0] = 0x54;
    CompileId::from_bytes(raw)
}

/// The stable symbol id of one body owner (the `SYMBOL_LABEL` seam).
fn symbol_of(qualified: &str) -> u64 {
    let folded = Key::domain(smelt_codegen::forge::SYMBOL_LABEL, &[qualified.as_bytes()]);
    let raw: [u8; 8] = folded.as_bytes()[..8]
        .try_into()
        .expect("a 32-byte key has an 8-byte prefix");
    u64::from_le_bytes(raw)
}

/// Execute one linked body with the mini-ABI's two word arguments on the
/// host's lane.
fn call_words(handle: &smelt_cas::EntryHandle, a: u64, b: u64) -> u64 {
    if cfg!(target_arch = "aarch64") {
        handle.call_aarch64_words(a, b)
    } else {
        handle.call_x86_64_words(a, b)
    }
}

/// The W54 acceptance: the trio's coverage clause (refused→covered), the
/// differential value-identical vs stock on the acceptance's operand sets,
/// the honest fallback for the refused body, and build-twice byte-identity
/// (INV-03 at the store level). The `AArch64` AND/ORR words pin below,
/// feature-gated not-run on the executing lane.
#[test]
fn the_bitwise_trio_flips_refused_to_covered_and_executes_value_identically() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );

    let dir = workspace_bitwise("trio");
    let report = build(&dir, &driver, &plugin);
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "a fresh build rebuilds every unit"
    );

    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");

    // The coverage clause: the bitwise crate's trio EMITS — the refuse arm
    // no longer claims `&`/`|` (at the pre-W54 tree this whole crate fell
    // back and carried no index — the plan's named FIRST RED).
    let bitwise = crate_ingots(&evidence, "bitwise")
        .unwrap_or_else(|| panic!("the bitwise crate covered: the trio emits ingots"));
    assert_eq!(
        bitwise.len(),
        3,
        "the trio's three bodies are the crate's index"
    );

    // The honest fallback for the rest: the three-argument body still
    // refuses, the whole crate falls back, and NO index lies about it.
    assert!(
        crate_ingots(&evidence, "fallbackcr").is_none(),
        "the refused three-argument body keeps the honest whole-crate fallback"
    );

    // The differential: the trio through the W16 image link path answers
    // the host's stock word on the acceptance's operand sets — 0, the
    // all-ones word, the alternating patterns, and the generator's own
    // magnitudes.
    let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
        .expect("the dual-map image opens")
        .with_isa(smelt_image::host_isa());
    for ingot in &bitwise {
        image
            .link(ingot)
            .unwrap_or_else(|error| panic!("the trio's ingot links: {error:?}"));
    }
    let operands: [(u64, u64); 6] = [
        (0, 0x0123_4567_89AB_CDEF),
        (u64::MAX, 0x0123_4567_89AB_CDEF),
        (0xAAAA_AAAA_AAAA_AAAA, 0x5555_5555_5555_5555),
        (41, 37),
        (5, 6),
        (0x8000_0000_0000_0000, 0x8000_0000_0000_0000),
    ];
    let stocks: [(BodyName, StockWord); 3] = [
        ("bitwise::band", |a: u64, b: u64| a & b),
        ("bitwise::bor", |a: u64, b: u64| a | b),
        ("bitwise::bxor", |a: u64, b: u64| a ^ b),
    ];
    for (body, stock) in stocks {
        let handle = image
            .entry_handle(symbol_of(body))
            .unwrap_or_else(|error| panic!("{body}'s entry resolves: {error:?}"));
        for (a, b) in operands {
            let got = call_words(&handle, a, b);
            assert_eq!(
                got,
                stock(a, b),
                "the forged {body} answers the stock word on ({a:#x}, {b:#x})"
            );
        }
    }

    // Build-twice byte-identity: the warm no-op re-answers reuse, and the
    // store's trio bytes read identical (INV-03 at the store level).
    let before: Vec<(Key, Vec<u8>)> = bitwise
        .iter()
        .map(|ingot| (Key::from_bytes(ingot.header().key), ingot.to_bytes()))
        .collect();
    let warm = build(&dir, &driver, &plugin);
    assert!(warm.already_built, "the second build is a no-op");
    let evidence2 =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the store reopens");
    let after = crate_ingots(&evidence2, "bitwise")
        .unwrap_or_else(|| panic!("the warm store still carries the trio's index"));
    for (key, bytes) in &before {
        let warm_ingot = after
            .iter()
            .find(|ingot| Key::from_bytes(ingot.header().key) == *key)
            .unwrap_or_else(|| panic!("the warm store carries the ingot at {key:?}"));
        assert_eq!(
            &warm_ingot.to_bytes(),
            bytes,
            "the trio's ingot bytes are identical across the builds"
        );
    }

    the_arm_encodings_pin_byte_exact();
    let _ = fs::remove_dir_all(&dir);
}

/// The `AArch64` AND/ORR words (feature-gated not-run on this host): the
/// encodings exist and are pinned byte-exact at the core level. Never
/// executed here (W18's standing lane).
fn the_arm_encodings_pin_byte_exact() {
    // The AArch64 AND/ORR words (feature-gated not-run on this host): the
    // encodings exist and are pinned byte-exact at the core level —
    // AND Xd, Xa, Xb = `0x8A000000 | Rb<<16 | Ra<<5 | Rd`; ORR the
    // `0xAA000000` twin. The two prologue words move the arriving args
    // (x0/x1) into their allocated registers first (x2/x3, the
    // `aarch64_reg` map), so the op word sits at index 2 with the dst in
    // x4. Never executed here (W18's standing lane).
    let mut body = Body::new(2);
    body.push(Inst::and(0, 0, 1));
    body.push(Inst::ret(0, 2));
    let compiled = emit(
        &body,
        &w54_pin_id(),
        smelt_cas::Tier::Dev,
        0x5E17,
        smelt_cas::Target::LinuxArm64,
        smelt_cas::Panic::Unwind,
        smelt_cas::Producer::new(1),
    )
    .expect("the arm pin compiles");
    let words = arm_words(&compiled);
    assert_eq!(
        words[0],
        0xAA00_0000 | (31 << 5) | 2,
        "the prologue moves arg0 out of x0 into x2"
    );
    assert_eq!(
        words[2],
        0x8A00_0000 | (3 << 16) | (2 << 5) | 4,
        "AND x4, x2, x3: the shifted-register form"
    );
    let mut body_or = Body::new(2);
    body_or.push(Inst::or(0, 0, 1));
    body_or.push(Inst::ret(0, 2));
    let compiled_or = emit(
        &body_or,
        &w54_pin_id(),
        smelt_cas::Tier::Dev,
        0x5E17,
        smelt_cas::Target::LinuxArm64,
        smelt_cas::Panic::Unwind,
        smelt_cas::Producer::new(1),
    )
    .expect("the arm pin compiles");
    let words_or = arm_words(&compiled_or);
    assert_eq!(
        words_or[2],
        0xAA00_0000 | (3 << 16) | (2 << 5) | 4,
        "ORR x4, x2, x3: the shifted-register form"
    );
}
