//! W13 acceptance (`docs/ARCHITECTURE.md` §5, Phase P2):
//!
//! > "**W13 · Forge `-O2` pass pipeline on real MIR · M · deps: W12 ·**
//! >  Deliverables: inline, mem2reg, CSE/GVN, LICM, BCE over the same SSA;
//! >  tier flag in `compile_key`.
//! >  Acceptance: `m2_forge_o2.rs` — release-tier output byte-identical
//! >  across runs; pass pipeline preserves semantics on the subset corpus
//! >  (differential vs `-O0` execution).
//! >  Control: disable BCE on a bounds-checked fixture ⇒ differential
//! >  mismatch."
//!
//! The release tier is the session's `-Copt-level` (§2.4.3: `-O2` is the
//! release tier): the backend lowers the same live MIR into the same Forge
//! SSA, runs the plan's pass pipeline over it in the plan's order, and
//! emits through the cas `-O0` encoders with the tier folded into the
//! §2.4.2 compile key. The BCE control's fixture shape (an indexed place)
//! is outside the D-04 v1 subset — its bounds checks record a fallback
//! reason before any Check can exist — so the pass-level planted controls
//! ([`smelt_cas::planted_wrong_order`], [`smelt_cas::planted_skipped_pass`])
//! carry that tooth at the core, and the live differential here pins the
//! semantics on the subset corpus. The gap is reported in the PR body.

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

use smelt_cas::{FileStore, Ingot, Key, Store};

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
    dir.push(format!("smelt-codegen-w13-{name}-{}", std::process::id()));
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

/// The session flags of one tier (§2.4.3): the dev tier's `-O0` keeps the
/// D-04 v1 subset's unchecked word arithmetic, the release tier's `-O2`
/// drives the pass pipeline.
fn tier_flags(release: bool) -> Vec<String> {
    let mut flags = vec!["-Cdebug-assertions=no".to_owned()];
    if release {
        flags.push("-Copt-level=2".to_owned());
    }
    flags
}

fn build_with(
    root: &Path,
    driver: &Path,
    plugin: &Path,
    release: bool,
) -> smelt_driver::BuildReport {
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: Some(plugin.to_path_buf()),
        flags: tier_flags(release),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the build succeeds")
}

/// The per-crate ingot index a session wrote, with every indexed ingot
/// decoded from the same evidence store.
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
            let (_, bytes) = store
                .get(key)
                .expect("the evidence store probes")
                .unwrap_or_else(|| panic!("an indexed ingot is missing from the store"));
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

/// The §5 W13 acceptance: the release tier emits through the pass
/// pipeline, its records are byte-identical across runs, its keys carry
/// the tier flag (a dev-tier derivation of the same content keys
/// differently), and the pipeline preserves semantics — the release-tier
/// code executes exactly what the dev-tier code executes.
#[test]
fn the_release_tier_runs_the_pipeline_and_preserves_semantics() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );

    // The dev tier: the W12 path, no pipeline.
    let dev = scratch("dev");
    copy_fixture_into(&dev);
    build_with(&dev, &driver, &plugin, false);
    let dev_store =
        FileStore::open(&dev.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let leaf_dev = crate_ingots(&dev_store, "liba");
    let caller_dev = crate_ingots(&dev_store, "libb");

    // The release tier: the same content through the pass pipeline.
    let release = scratch("release");
    copy_fixture_into(&release);
    build_with(&release, &driver, &plugin, true);
    let release_store = FileStore::open(&release.join("target/smelt/fallbacks.cas"))
        .expect("the evidence store opens");
    let leaf_release = crate_ingots(&release_store, "liba");
    let caller_release = crate_ingots(&release_store, "libb");

    // The tier flag is in the compile key (§2.4.2): the same body's
    // identity-derived keys differ between the tiers — an ingot from one
    // tier can never be served as another's.
    let dev_keys: Vec<&Key> = leaf_dev.iter().map(|(key, _)| key).collect();
    let release_keys: Vec<&Key> = leaf_release.iter().map(|(key, _)| key).collect();
    assert_eq!(
        dev_keys.len(),
        release_keys.len(),
        "the same body owners emit at both tiers"
    );
    for (dev_key, release_key) in dev_keys.iter().zip(release_keys.iter()) {
        assert_ne!(
            *dev_key, *release_key,
            "the tier flag separates the tiers' keys (§2.4.2)"
        );
    }

    // The pipeline transformed the release-tier code: the plan's passes
    // fire over the lowered SSA (the duplicate padding words CSE merges,
    // if nothing else), so the code bytes differ from the dev tier's
    // while the §2.5.3 cross-crate call survives.
    let dev_doubled = &caller_dev[0].1;
    let release_doubled = &caller_release[0].1;
    assert_ne!(
        dev_doubled.code(),
        release_doubled.code(),
        "the pass pipeline transformed the release-tier code (§2.4.3)"
    );
    assert_eq!(
        release_doubled.relocs().len(),
        dev_doubled.relocs().len(),
        "the cross-crate call survives the pipeline"
    );

    // The differential (§5 W13): the release-tier output executes exactly
    // what the dev-tier output executes — 17 from `anchor`, 34 from
    // `doubled` — through the cas image (the interim encoder-level
    // execution test).
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let execute = |liba: &[(Key, Ingot)], libb: &[(Key, Ingot)], tier: &str| {
            let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
                .expect("the dual-map W^X image opens on Linux");
            let mut ordered: Vec<&Ingot> =
                liba.iter().chain(libb).map(|(_, ingot)| ingot).collect();
            ordered.sort_by_key(|ingot| usize::from(!ingot.relocs().is_empty()));
            for ingot in &ordered {
                image
                    .link(ingot)
                    .expect("every emitted ingot links into the image");
            }
            let caller = ordered
                .iter()
                .copied()
                .find(|ingot| !ingot.relocs().is_empty())
                .expect("the cross-crate caller is in the set");
            let entry = image
                .entry_handle(caller.header().symbol)
                .expect("the caller published through the GOT");
            assert_eq!(
                entry.call_x86_64(),
                34,
                "`{tier}`-tier doubled() executes 17 * 2 (differential: the pipeline \
                 preserved semantics)"
            );
        };
        execute(&leaf_dev, &caller_dev, "dev");
        execute(&leaf_release, &caller_release, "release");
    }
    let _ = std::fs::remove_dir_all(&dev);
    let _ = std::fs::remove_dir_all(&release);
}

/// §3.6 invariant 3, over the release tier: two fresh release builds of
/// the same content emit byte-identical ingots under the same keys.
#[test]
fn release_build_twice_emits_byte_identical_ingots() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let first = scratch("release-first");
    copy_fixture_into(&first);
    build_with(&first, &driver, &plugin, true);
    let first_store = FileStore::open(&first.join("target/smelt/fallbacks.cas"))
        .expect("the evidence store opens");
    let first_ingots = crate_ingots(&first_store, "libb");

    let second = scratch("release-second");
    copy_fixture_into(&second);
    build_with(&second, &driver, &plugin, true);
    let second_store = FileStore::open(&second.join("target/smelt/fallbacks.cas"))
        .expect("the evidence store opens");
    let second_ingots = crate_ingots(&second_store, "libb");

    assert_eq!(
        first_ingots, second_ingots,
        "two release derivations of the same content emit the same records (INV-03)"
    );
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}
