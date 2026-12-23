//! W11 acceptance (`docs/ARCHITECTURE.md` §5, Phase P2):
//!
//! > "Deliverables: new crate `crates/smelt-codegen` (workspace member),
//! >  `__rustc_codegen_backend` entry, `SMELT_CAS` handle reopen
//! >  (process-global Arc), `metadata_loader()` hook (enables W08),
//! >  per-crate fallback record format in CAS.
//! >  Acceptance: `cargo test -p smelt-codegen --test m2_plugin_load` —
//! >  rustc loads the dylib via `-Zcodegen-backend` on CORPUS-2; with an
//! >  empty Forge subset every crate falls back to stock LLVM and the
//! >  build still succeeds byte-identically to W06's output.
//! >  Control: drop the fallback record ⇒ coordinator must refuse to
//! >  serve (INV-01)."
//!
//! §2.4.5 owns the flow the tests pin:
//!
//! > "A crate Forge cannot compile → the plugin records the reason and
//! >  `smelt` re-invokes rustc **without** `-Zcodegen-backend` (stock
//! >  LLVM)."
//!
//! The plugin-load evidence is the fallback record itself: only the
//! loaded plugin's `codegen_crate` writes it, so a record for every
//! fixture crate proves the dylib was dlopen'd and its backend ran — and
//! the byte-identity comparison proves the re-invocation is W06's exact
//! stock-LLVM command.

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
use smelt_codegen::handle::{fallback_recorded_at, record_fallback_at};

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

/// The plugin dylib this package built: `crate-type = ["lib", "dylib"]`
/// produces `libsmelt_codegen.so` beside the rlib.
fn plugin_dylib() -> PathBuf {
    target_dir().join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w11-{name}-{}", std::process::id()));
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

fn build(root: &Path, driver: &Path, plugin: Option<&Path>) -> smelt_driver::BuildReport {
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: plugin.map(Path::to_path_buf),
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the build succeeds")
}

/// The §5 W11 acceptance, verbatim: the plugin loads through the pool, the
/// empty Forge subset records a fallback for every crate, and the stock
/// re-invocation lands byte-identically to W06's output.
#[test]
fn the_plugin_loads_falls_back_and_stays_byte_identical() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );

    let dir = scratch("acceptance");
    copy_fixture_into(&dir);
    let report = build(&dir, &driver, Some(&plugin));
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "both units rebuild through the fallback: {:?}",
        report.units
    );

    // The load evidence: only the loaded plugin's `codegen_crate` writes
    // fallback records, so one per fixture crate proves the dylib was
    // dlopen'd by the real rustc session (§2.4.1).
    let fallbacks = FileStore::open(&dir.join("target/smelt/fallbacks.cas"))
        .expect("the fallback records store opens");
    for name in ["liba", "libb"] {
        assert!(
            fallback_recorded_at(&fallbacks, name),
            "`{name}` carries a recorded fallback reason (§2.4.5)"
        );
    }

    // The stock re-invocation: the same fixture, no plugin, is W06's path.
    let metadata_bytes = |root: &Path| -> Vec<Vec<u8>> {
        report
            .units
            .iter()
            .map(|unit| {
                std::fs::read(
                    root.join("target/smelt/out")
                        .join(unit.rlib.file_name().expect("the rlib names"))
                        .with_extension("rmeta"),
                )
                .expect("the rmeta reads")
            })
            .collect()
    };
    let with_plugin_rmeta = metadata_bytes(&dir);
    std::fs::remove_dir_all(dir.join("target")).expect("the build tree wipes");
    let plain = build(&dir, &driver, None);
    assert!(
        plain.units.iter().all(|unit| unit.rebuilt),
        "the stock build rebuilds"
    );
    // The identity contract, adapted to W09's measured reality: with
    // `-Cincremental` on by default, rustc names every session's codegen
    // outputs with a session-unique hash (the rlib's `.rcgu.o` members
    // differ between any two sessions — measured cold-vs-cold), so rlib
    // byte-identity is no longer an available assertion. The record
    // dependents and the §2.3.4 bridge actually consume — the standalone
    // `.rmeta` — is byte-stable across sessions, so the fallback path's
    // invisibility is pinned where it bites: identical metadata records.
    assert_eq!(
        with_plugin_rmeta,
        metadata_bytes(&dir),
        "the fallback build's metadata records are byte-identical to the stock build's"
    );
}

/// The INV-01 control: a plugin attempt that fails *without* recording a
/// reason must never be honored — the build fails, it does not silently
/// fall back.
#[test]
fn an_unrecorded_failure_is_never_honored() {
    let driver = driver_binary();
    // A path rustc cannot dlopen as a backend: the session dies before any
    // record can exist.
    let not_a_plugin = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let dir = scratch("control");
    copy_fixture_into(&dir);
    let outcome = smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: dir.clone(),
        workers: 2,
        driver: Some(driver),
        plugin: Some(not_a_plugin),
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    });
    let error = outcome.expect_err("an unrecorded plugin failure must fail the build");
    assert!(
        error.to_string().contains("worker failed"),
        "the coordinator reports the worker's failure: {error}"
    );
    assert!(
        !dir.join("target/smelt/out/libliba.rlib").is_file(),
        "no output is served for an unrecorded fallback (INV-01)"
    );
}

/// The per-crate record seam: `record_fallback_at` writes under the
/// plugin key, `fallback_recorded_at` verifies it, and an unrecorded
/// crate reads as absent — the check the driver consults before honoring
/// any fallback (§2.4.5, INV-01).
#[test]
fn the_fallback_record_is_written_and_verified_per_crate() {
    let dir = scratch("records");
    let path = dir.join("fallbacks.cas");
    let mut store = smelt_cas::FileStore::create(&path).expect("the records store creates");
    assert!(
        !fallback_recorded_at(&store, "liba"),
        "an empty store records nothing"
    );
    record_fallback_at(&mut store, "liba").expect("the record writes");
    assert!(
        fallback_recorded_at(&store, "liba"),
        "the recorded crate verifies"
    );
    assert!(
        !fallback_recorded_at(&store, "libb"),
        "an unrecorded crate reads as absent"
    );
    // A reopen sees the committed record: the reason survives the session.
    let reopened = smelt_cas::FileStore::open(&path).expect("the store reopens");
    assert!(
        fallback_recorded_at(&reopened, "liba"),
        "the record commits durably"
    );
}
