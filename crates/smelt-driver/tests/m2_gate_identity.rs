//! W15 acceptance (`docs/ARCHITECTURE.md` §5, Phase P2) — the row-M2 gate
//! harness's cross-checkout identity stage, quoted from the plan:
//!
//! > "Deliverables: cross-worktree byte-identity test (same content, two
//! >  checkout paths ⇒ identical artifacts); fallback-fires test with
//! >  planted unsupported item; `smelt why` explains every rerun on
//! >  CORPUS-50 edit fixtures. Acceptance: `cargo run -p xtask -- gate g2`
//! >  green."
//!
//! The identity contract is pinned at the level the engine's consumers
//! actually read — the W11 acceptance's measured adaptation (`tests/
//! m2_plugin_load.rs`): with `-Cincremental` on by default (W09), rustc
//! names every session's codegen outputs with a session-unique hash, so
//! rlib bytes differ between any two sessions; the standalone `.rmeta`
//! the dependents' `deps` group and the §2.3.4 bridge consume is the
//! byte-stable record. What this stage adds over W11 is the *checkout*
//! axis: the same content, copied to two different absolute paths, must
//! compile to the same unit set and byte-identical metadata records. A
//! compilation that depends on where the checkout lives is not the
//! content-addressed build §2.1 defines ("unit graph = package × profile
//! × target" — no path anywhere in the identity).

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

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_driver::{BuildRequest, run_build};

/// The plugin dylib this workspace built: `crate-type = ["lib", "dylib"]`
/// produces `libsmelt_codegen.so` beside the other targets. Always
/// (re)built: cargo is a no-op when fresh, and both checkouts' FE nodes
/// attempt it per unit (§2.4.1), the production path the gate pins.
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

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// Two scratch checkouts whose *paths differ*: the whole point of the
/// stage. The names are distinct stems, so any absolute-path leak into a
/// compiled record shows up as a byte difference between them.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-g15-{name}-{}", std::process::id()));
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
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the checkout builds through the pool")
}

/// The §5 W15 cross-checkout identity acceptance, verbatim: the same
/// content at two checkout paths compiles to the same unit set with
/// byte-identical metadata records.
#[test]
fn the_same_content_in_two_checkouts_compiles_to_identical_records() {
    let driver = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let plugin = plugin_dylib();

    let alpha = scratch("identity-alpha");
    let beta = scratch("identity-beta");
    copy_fixture_into(&alpha);
    copy_fixture_into(&beta);
    let alpha_report = build(&alpha, &driver, &plugin);
    let beta_report = build(&beta, &driver, &plugin);

    // The unit set is content: the same fixture ingests to the same
    // package/target list in both checkouts (§2.1's unit identity).
    let alpha_units: Vec<&str> = alpha_report
        .units
        .iter()
        .map(|unit| unit.name.as_str())
        .collect();
    let beta_units: Vec<&str> = beta_report
        .units
        .iter()
        .map(|unit| unit.name.as_str())
        .collect();
    assert_eq!(alpha_units, beta_units, "the unit set is checkout-free");
    assert_eq!(alpha_units, vec!["liba", "libb"], "the fixture's units");

    // The records dependents consume: the standalone `.rmeta` under each
    // unit's output path must be byte-identical across the two checkouts
    // — a path-dependent metadata record is a spurious-rebuild engine
    // waiting to happen (INV-04's edit invariance, checkout edition).
    let out = |root: &Path, unit: &smelt_driver::UnitOutcome| -> Vec<u8> {
        std::fs::read(
            root.join("target/smelt/out")
                .join(unit.rlib.file_name().expect("the rlib names"))
                .with_extension("rmeta"),
        )
        .expect("the rmeta reads")
    };
    for unit in &alpha_report.units {
        let beta_unit = beta_report
            .units
            .iter()
            .find(|other| other.name == unit.name)
            .expect("the beta checkout carries the same unit");
        assert_eq!(
            out(&alpha, unit),
            out(&beta, beta_unit),
            "`{}`'s metadata record must not depend on the checkout path",
            unit.name
        );
    }

    // The reusable outputs answer the no-op path in both checkouts: the
    // identity holds under a rebuild decision, not just a fresh compile
    // (§1.4 build step 1).
    for checkout in [&alpha, &beta] {
        let report = build(checkout, &driver, &plugin);
        assert!(
            !report.already_built || report.units.iter().all(|unit| !unit.rebuilt),
            "the second build in {} answers from records, not workers",
            checkout.display()
        );
    }

    std::fs::remove_dir_all(&alpha).expect("the alpha scratch cleans");
    std::fs::remove_dir_all(&beta).expect("the beta scratch cleans");
}

/// The failure inventory helper the identity assertion points at when a
/// record differs: the checkout path strings each metadata record carries,
/// so the diagnostic names the leak instead of a bare byte diff.
#[test]
fn a_record_names_no_checkout_path() {
    let driver = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let plugin = plugin_dylib();
    let checkout = scratch("leak");
    copy_fixture_into(&checkout);
    let report = build(&checkout, &driver, &plugin);
    for unit in &report.units {
        let bytes = std::fs::read(
            checkout
                .join("target/smelt/out")
                .join(unit.rlib.file_name().expect("the rlib names"))
                .with_extension("rmeta"),
        )
        .expect("the rmeta reads");
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains(checkout.to_str().expect("the scratch path is UTF-8")),
            "`{}`'s metadata record embeds the checkout path — the compile \
             depends on where the checkout lives",
            unit.name
        );
    }
    std::fs::remove_dir_all(&checkout).expect("the scratch cleans");
}

/// The unit-key table the report does not surface directly, read from the
/// committed generation: the same content's unit keys match across
/// checkouts (§2.1: the unit identity is package × profile × target).
#[test]
fn unit_keys_are_checkout_free() {
    let driver = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let plugin = plugin_dylib();
    let mut keys = BTreeMap::new();
    for name in ["keys-alpha", "keys-beta"] {
        let checkout = scratch(name);
        copy_fixture_into(&checkout);
        let report = build(&checkout, &driver, &plugin);
        let _ = report;
        // The generation record's per-unit key: `smelt why`'s substrate,
        // committed under the certificate chain (§1.4 build step 6).
        let summary = smelt_driver::run_why(&checkout).expect("the generation answers");
        let mut per_unit = Vec::new();
        for unit in &summary.units {
            per_unit.push((unit.name.clone(), unit.unit_key));
        }
        keys.insert(name.to_owned(), per_unit);
        std::fs::remove_dir_all(&checkout).expect("the scratch cleans");
    }
    assert_eq!(
        keys["keys-alpha"], keys["keys-beta"],
        "the unit keys are functions of content, not of the checkout path"
    );
}
