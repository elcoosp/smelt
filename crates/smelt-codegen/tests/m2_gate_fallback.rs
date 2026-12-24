//! W15 acceptance (`docs/ARCHITECTURE.md` §5, Phase P2) — the row-M2 gate
//! harness's fallback-fires stage, quoted from the plan:
//!
//! > "fallback-fires test with planted unsupported item"
//!
//! and its mechanism clause, §2.4.5:
//!
//! > "A crate Forge cannot compile → the plugin records the reason and
//! >  `smelt` re-invokes rustc **without** `-Zcodegen-backend` (stock
//! >  LLVM)."
//!
//! The plant is D-04's own boundary: an inline-asm body is outside the
//! v1 subset (`smelt-codegen/src/forge.rs` refuses it with its reason).
//! Since W58 the coverage boundary is the **body** (D-04 v6): `libb`'s
//! covered `doubled` body still emits and joins the partial index, the
//! planted body is refused per body with its recorded reason in the
//! `Tag::MixedEmit` record, and the stock LLVM tier re-invokes for it
//! (the recorded fallback + the stock rlib) — while its covered sibling
//! `liba`, compiled by the same pipeline in the same build, still emits
//! its W12 ingot index. That contrast is the proof that the fallback
//! fired for the *planted reason* and not for an environment accident.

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

use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::FileStore;
use smelt_codegen::handle::{fallback_recorded_at, ingot_index_at, mixed_emit_at};
use smelt_driver::{BuildRequest, run_build};

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The `smelt-driver` binary, built on demand: the test drives the real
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

/// The plugin dylib this package built: `crate-type = ["lib", "dylib"]`
/// produces `libsmelt_codegen.so` beside the rlib.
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
    dir.push(format!("smelt-codegen-w15-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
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

fn build(root: &Path, driver: &Path, plugin: &Path) -> smelt_driver::BuildReport {
    run_build(&BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: Some(plugin.to_path_buf()),
        // The W12 acceptance's own flag convention: the D-04 v1 subset's
        // arithmetic is the Forge core's unchecked word ops, so the dev
        // tier's overflow-check instrumentation (a `*` compiles to
        // `MulWithOverflow` with checks on) stays out of the way — the
        // only refusal reason this stage must see is the plant.
        flags: vec!["-Coverflow-checks=off".to_owned()],
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the planted build succeeds through the fallback")
}

/// The §5 W15 fallback-fires acceptance, under the W58 per-body boundary:
/// the planted unsupported item is refused per body — recorded reason,
/// mixed record, stock artifact — while the crate's covered body still
/// emits and the covered sibling crate's emit is untouched.
#[test]
fn a_planted_unsupported_item_falls_back_per_body_with_the_recorded_reason() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = scratch("planted");
    copy_fixture_into(&dir);

    // The plant: `libb` keeps a covered body (the covered anchor the
    // fixture ships) and gains one body outside the D-04 v1 subset —
    // inline asm, the reason `forge.rs` names first in its refusal table.
    // Per-crate granularity (D-04) means this one item demotes `libb`'s
    // CG, never `liba`'s.
    std::fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 3\n}\n\n\
         pub fn planted() -> i32 {\n    // The W15 plant: inline asm is outside the \
         D-04 v1 subset (§2.4.5).\n    unsafe { std::arch::asm!(\"nop\") };\n    \
         liba::anchor()\n}\n",
    )
    .expect("the plant writes");

    let report = build(&dir, &driver, &plugin);

    // The build survives: the fallback fired and stock rustc produced the
    // artifact of record for the demoted crate (§2.4.5).
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "both units rebuild through their own CG path: {:?}",
        report.units
    );
    for unit in &report.units {
        assert!(
            dir.join("target/smelt/out")
                .join(unit.rlib.file_name().expect("the rlib names"))
                .is_file(),
            "`{}`'s stock rlib exists after the fallback",
            unit.name
        );
    }

    // The evidence store: `libb` carries the recorded fallback the driver
    // consulted before honoring the re-invocation (INV-01), and — the
    // W58 per-body distinction — a mixed-emit record naming the planted
    // body's symbol and its inline-asm reason, beside a partial ingot
    // index holding the covered `doubled` body alone. `liba`, covered and
    // compiled by the same pipeline in the same build, carries its W12
    // ingot index.
    let fallbacks =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the records store opens");
    assert!(
        fallback_recorded_at(&fallbacks, "libb"),
        "the planted crate's fallback is recorded (§2.4.5)"
    );
    let planted_symbol = smelt_cas::Key::domain(
        smelt_codegen::forge::SYMBOL_LABEL,
        &[b"libb::planted".as_slice()],
    );
    let planted_symbol = u64::from_le_bytes(
        planted_symbol.as_bytes()[..8]
            .try_into()
            .expect("the symbol fold has an 8-byte prefix"),
    );
    let mixed = mixed_emit_at(&fallbacks, "libb")
        .expect("libb's mixed-emit probe reads")
        .expect("the mixed plant records the per-body refusal");
    assert!(
        mixed
            .refused()
            .iter()
            .any(|body| { body.symbol == planted_symbol && body.reason.contains("inline asm") }),
        "the refused body's symbol and reason are recorded: {:?}",
        mixed.refused()
    );
    let partial_index = ingot_index_at(&fallbacks, "libb")
        .expect("libb's index probe reads")
        .expect("the covered body of the mixed crate still emits its ingot index");
    assert!(
        !partial_index.keys().is_empty(),
        "the covered `doubled` body still emits"
    );
    let planted_indexed = partial_index.keys().iter().any(|key| {
        use smelt_cas::Store as _;
        let (_, bytes) = fallbacks
            .get(key)
            .expect("the index's ingot probes")
            .expect("every indexed ingot is in the store");
        smelt_cas::Ingot::from_bytes(&bytes)
            .expect("the indexed ingot decodes")
            .header()
            .symbol
            == planted_symbol
    });
    assert!(
        !planted_indexed,
        "the refused planted body never joins the index"
    );
    let covered_index = ingot_index_at(&fallbacks, "liba")
        .expect("liba's index probe reads")
        .expect("the covered sibling crate still emits its ingot index");
    assert!(
        !covered_index.keys().is_empty(),
        "the covered crate's index carries its bodies' compile keys"
    );

    std::fs::remove_dir_all(&dir).expect("the scratch cleans");
}

/// The control that keeps the contrast honest: the same fixture *without*
/// the plant emits indexes for both crates — so the index absence above
/// is the plant's effect, not the pipeline's default (§3.7: a control
/// beside every check).
#[test]
fn the_unplanted_fixture_emits_indexes_for_both_crates() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = scratch("control");
    copy_fixture_into(&dir);
    let _report = build(&dir, &driver, &plugin);
    let fallbacks =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the records store opens");
    for name in ["liba", "libb"] {
        let index = ingot_index_at(&fallbacks, name)
            .expect("the index probe reads")
            .expect("the covered fixture emits an ingot index for every crate");
        assert!(
            !index.keys().is_empty(),
            "`{name}`'s covered bodies all emit"
        );
    }
    std::fs::remove_dir_all(&dir).expect("the scratch cleans");
}
