//! W59 acceptance (`docs/ARCHITECTURE.md` §5, Phase P14) — the mixed tier
//! on the driver's shared dev image (the hot tier):
//!
//! > "wire mixed units into the driver's shared dev image (the hot tier):
//! >  a MIXED unit's stock CG harvest links its covered ingots into the
//! >  cycle's shared image, writes the binding-table artifact beside the
//! >  rlib, and keeps the stock rlib as the artifact of record."
//!
//! The real seam rides the real coordinator (INV-07): the driver spawns the
//! workers, the workers load the real `-Zcodegen-backend` dylib, and one
//! mixed fixture crate — a covered body calling a refused body — builds
//! through the genuine path. The stock LLVM re-invocation still runs for
//! the refused bodies (the rlib stays the artifact of record), and after
//! the harvest the driver vouches the mixed telemetry (the mixed-emit
//! record names the live identity derivation, the partial ingot index
//! stands), links the covered ingots through the version-move mixed edge
//! into the cycle's shared image, and exports `lib<name>.ingot-link` as
//! an extra output of the unit's record.
//!
//! The planted controls: a warm no-op second build reuses the mixed unit
//! (no rebuild) and the mixed tier still resolves; a fully covered crate
//! still closes covered-done and a fully refused crate still emits no
//! index; a stale mixed record (the crate edited so its previous emit no
//! longer vouches) is not trusted — no link, no artifact.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{
    CrateIngotIndex, FileStore, Key, MixedEmitRecord, Store, Tag, crate_identity_key,
    crate_ingot_index_key, mixed_emit_key,
};
use smelt_driver::{BuildReport, BuildRequest, BuildSession, run_build};

/// The mixed fixture crate: `covered` is inside the D-04 subset (a call
/// plus a checked add) and calls `uncovered`, whose loop is refused per
/// body — the crate is mixed, never all-or-nothing.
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

/// The fully refused control crate: one body outside the subset
/// (three arriving arguments — the mini-ABI reserves two call-argument
/// registers).
const REFUSED_LIB: &str = "\
#[inline(never)]
pub fn only(a: u64, b: u64, c: u64) -> u64 {
    a + b + c
}
";

/// The crate names the fixtures plant.
const MIXED: &str = "mixedw59";
const COVERED: &str = "coveredw59";
const REFUSED: &str = "refusedw59";

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there (the `m2_sched_real` convention).
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The plugin dylib this workspace built: `crate-type = ["lib", "dylib"]`
/// produces `libsmelt_codegen.so` beside the other targets. Always
/// (re)built: cargo is a no-op when fresh.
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
    dir.push(format!(
        "smelt-driver-w59-mixed-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    // A child process resolves its cwd physically (macOS's /var →
    // /private/var), so probe the same spelling it commits under.
    fs::canonicalize(&dir).expect("the scratch dir resolves")
}

/// The panic-safe scratch cleanup: a failing assertion never leaves a
/// built scratch tree behind.
struct ScratchGuard(PathBuf);
impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The plan's dev-tier flags (§2.4.3's `-O0` tier, the `m9_covered_unit_artifact`
/// precedent): `-Cdebug-assertions=no` is what makes the fixture's arithmetic
/// bodies emit on the Forge core's unchecked word ops.
fn covered_flags() -> Vec<String> {
    vec!["-Cdebug-assertions=no".to_owned()]
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the destination dir creates");
    for entry in fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the fixture entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the entry types").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("the fixture file copies");
        }
    }
}

/// The two-crate workspace copy with the three W59 fixture crates planted
/// beside liba/libb (the `m9_w58_mixed_backend` workspace shape).
fn workspace_with_fixtures(dir: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above smelt")
        .join("crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
    let mut members = Vec::new();
    for (name, lib) in [
        (MIXED, MIXED_LIB),
        (COVERED, COVERED_LIB),
        (REFUSED, REFUSED_LIB),
    ] {
        let crate_dir = dir.join(name);
        fs::create_dir_all(crate_dir.join("src")).expect("the fixture crate creates");
        fs::write(
            crate_dir.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .expect("the manifest writes");
        fs::write(crate_dir.join("src").join("lib.rs"), lib).expect("the lib source writes");
        members.push(format!("\"{name}\""));
    }
    let manifest = fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    fs::write(
        dir.join("Cargo.toml"),
        manifest.replace(
            "members = [\"liba\", \"libb\"]",
            &format!("members = [\"liba\", \"libb\", {}]", members.join(", ")),
        ),
    )
    .expect("the workspace members update");
    let lock = fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    let mut added = lock;
    for name in [MIXED, COVERED, REFUSED] {
        let _ = writeln!(
            added,
            "\n[[package]]\nname = \"{name}\"\nversion = \"0.1.0\""
        );
    }
    fs::write(dir.join("Cargo.lock"), added).expect("the lock updates");
}

fn request(dir: &Path, plugin: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"))),
        plugin: Some(plugin.to_path_buf()),
        flags: covered_flags(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// The stock rlib path the read-list and reuse machinery name.
fn rlib_path(dir: &Path, name: &str) -> PathBuf {
    dir.join("target/smelt/out").join(format!("lib{name}.rlib"))
}

/// The extra binding-table output the mixed link exports beside the rlib.
fn ingot_link_path(dir: &Path, name: &str) -> PathBuf {
    dir.join("target/smelt/out")
        .join(format!("lib{name}.ingot-link"))
}

/// The evidence store every attempt writes beside the arena.
fn evidence(dir: &Path) -> FileStore {
    FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens")
}

/// The dispatched stock CG runs one unit's trace carries.
fn dispatched_cg_runs_for<'a>(
    report: &'a BuildReport,
    name: &'a str,
) -> Vec<&'a smelt_driver::SchedRun> {
    report
        .trace
        .runs
        .iter()
        .filter(|run| run.phase == smelt_cas::Phase::Cg && run.dispatched && run.name == name)
        .collect()
}

/// The `ingot_link` phase count one cycle recorded (`None` when the cycle
/// never touched the edge).
fn ingot_links(report: &BuildReport) -> u64 {
    report
        .phases
        .iter()
        .find(|row| row.phase == "ingot_link")
        .map_or(0, |row| row.count)
}

/// The artifact's binding keys, decoded and checked against the store's
/// partial ingot index: the mixed link bound exactly the covered set.
fn assert_artifact_matches_index(dir: &Path, name: &str) -> BTreeSet<Key> {
    let artifact = ingot_link_path(dir, name);
    assert!(
        artifact.is_file(),
        "the ingot-link artifact landed: {}",
        artifact.display()
    );
    let bytes = fs::read(&artifact).expect("the artifact reads");
    let decoded =
        smelt_image::decode_crate_link(&bytes).expect("the artifact binding table decodes");
    let store = evidence(dir);
    let index = CrateIngotIndex::decode(
        &store
            .get(&crate_ingot_index_key(name))
            .expect("the evidence store probes")
            .expect("the mixed crate carries a partial ingot index")
            .1,
    )
    .expect("the partial ingot index decodes");
    let indexed: BTreeSet<Key> = index.keys().iter().copied().collect();
    let bound: BTreeSet<Key> = decoded.bindings.iter().map(|b| b.key).collect();
    assert_eq!(
        indexed, bound,
        "the mixed artifact binds exactly the covered ingot set"
    );
    indexed
}

/// The core leg: the mixed crate builds through the real driver + plugin,
/// its stock rlib lands as the artifact of record, and the covered ingot
/// set is linked into the cycle's shared image with the binding-table
/// artifact beside it.
#[test]
fn the_mixed_unit_links_its_covered_ingots_beside_the_stock_rlib() {
    let plugin = plugin_dylib();
    let dir = scratch("mixed");
    let _guard = ScratchGuard(dir.clone());
    workspace_with_fixtures(&dir);

    let report = run_build(&request(&dir, &plugin)).expect("the mixed build succeeds");

    let unit = report
        .units
        .iter()
        .find(|unit| unit.name == MIXED)
        .expect("the mixed unit answers");
    let rlib = rlib_path(&dir, MIXED);
    assert_eq!(
        unit.rlib, rlib,
        "the stock rlib stays the mixed unit's artifact of record"
    );
    assert!(rlib.is_file(), "the stock rlib landed: {rlib:?}");
    assert_eq!(
        Key::of(&fs::read(&rlib).expect("the rlib reads")),
        unit.output_key,
        "the rlib content-keys into the record"
    );
    assert_eq!(
        dispatched_cg_runs_for(&report, MIXED).len(),
        1,
        "the mixed unit's stock CG re-invocation still dispatched"
    );
    let bound = assert_artifact_matches_index(&dir, MIXED);
    assert!(
        !bound.is_empty(),
        "the mixed crate covered at least one body"
    );

    // The mixed telemetry the gate vouched: the record names the live
    // identity derivation, carries covered and refused bodies, and the
    // partial index stands beside it.
    let store = evidence(&dir);
    let (tag, bytes) = store
        .get(&mixed_emit_key(MIXED))
        .expect("the evidence store probes")
        .expect("the mixed crate carries a mixed-emit record");
    assert!(
        matches!(Tag::unpack(tag), Some((Tag::MixedEmit, _))),
        "the record carries the mixed-emit tag"
    );
    let mixed = MixedEmitRecord::decode(&bytes).expect("the mixed-emit record decodes");
    assert!(mixed.covered() >= 1, "the record names a covered body");
    assert!(
        !mixed.refused().is_empty(),
        "the record names a refused body"
    );
    let identity = store
        .get(&crate_identity_key(MIXED))
        .expect("the evidence store probes")
        .expect("the mixed crate carries its live identity record");
    assert_eq!(
        Key::of(&identity.1).as_bytes(),
        &mixed.identity(),
        "the mixed record names the live identity derivation"
    );
}

/// The warm no-op leg: the second build reuses every unit (no rebuild),
/// and the mixed tier still resolves. In the resident session the live
/// image rides (zero re-links); a fresh session re-links the recorded
/// mixed set into its own image (the binding table still stands).
#[test]
fn a_warm_no_op_reuses_the_mixed_unit_and_the_mixed_tier_still_resolves() {
    let plugin = plugin_dylib();
    let dir = scratch("warm");
    let _guard = ScratchGuard(dir.clone());
    workspace_with_fixtures(&dir);

    let mut session = BuildSession::begin(&request(&dir, &plugin)).expect("the session opens");
    let cold = session
        .build(&request(&dir, &plugin))
        .expect("the cold mixed build succeeds");
    assert!(
        cold.units.iter().all(|unit| unit.rebuilt),
        "the cold cycle rebuilds every unit"
    );
    let cold_bound = assert_artifact_matches_index(&dir, MIXED);
    let cold_artifact = fs::read(ingot_link_path(&dir, MIXED)).expect("the artifact reads");

    let warm = session
        .build(&request(&dir, &plugin))
        .expect("the warm no-op build succeeds");
    let rebuilt: Vec<&str> = warm
        .units
        .iter()
        .filter(|unit| unit.rebuilt)
        .map(|unit| unit.name.as_str())
        .collect();
    assert!(
        rebuilt.is_empty(),
        "the warm no-op cycle reuses every unit: {rebuilt:?}"
    );
    assert_eq!(
        ingot_links(&warm),
        0,
        "the resident cycle rides the live image without re-linking"
    );
    let warm_artifact = fs::read(ingot_link_path(&dir, MIXED)).expect("the artifact reads");
    assert_eq!(
        cold_artifact, warm_artifact,
        "the mixed binding table is byte-identical across cycles"
    );
    assert_eq!(
        warm.units
            .iter()
            .find(|unit| unit.name == MIXED)
            .expect("the mixed unit answers")
            .rlib,
        rlib_path(&dir, MIXED),
        "the reused mixed unit keeps the stock rlib as its artifact of record"
    );
    assert!(rlib_path(&dir, MIXED).is_file(), "the stock rlib stands");
    session.shutdown().expect("the session drains");

    // A fresh session maps a fresh image: the no-op reuse carries the
    // recorded mixed tier into it through the real mixed link edge.
    let fresh = run_build(&request(&dir, &plugin)).expect("the fresh no-op build succeeds");
    assert!(
        fresh.units.iter().all(|unit| !unit.rebuilt),
        "the fresh no-op cycle reuses every unit"
    );
    assert!(
        ingot_links(&fresh) >= 1,
        "the fresh cycle re-links the mixed unit's ingots into its image"
    );
    assert_eq!(
        assert_artifact_matches_index(&dir, MIXED),
        cold_bound,
        "the mixed tier still binds the same covered set"
    );
}

/// The regression control: a fully covered crate still closes covered-done
/// (the ingot link is its artifact of record, zero stock CG sessions) and
/// a fully refused crate still emits no ingot index, its stock rlib the
/// only artifact of record.
#[test]
fn fully_covered_and_fully_refused_crates_keep_their_tiers() {
    let plugin = plugin_dylib();
    let dir = scratch("tiers");
    let _guard = ScratchGuard(dir.clone());
    workspace_with_fixtures(&dir);

    let report = run_build(&request(&dir, &plugin)).expect("the tier-control build succeeds");

    let covered = report
        .units
        .iter()
        .find(|unit| unit.name == COVERED)
        .expect("the covered unit answers");
    assert_eq!(
        covered.rlib,
        ingot_link_path(&dir, COVERED),
        "the fully covered crate closes covered-done"
    );
    assert!(
        ingot_link_path(&dir, COVERED).is_file(),
        "the covered artifact of record landed"
    );
    assert!(
        dispatched_cg_runs_for(&report, COVERED).is_empty(),
        "the fully covered crate dispatches zero stock CG sessions"
    );

    let refused = report
        .units
        .iter()
        .find(|unit| unit.name == REFUSED)
        .expect("the refused unit answers");
    assert_eq!(
        refused.rlib,
        rlib_path(&dir, REFUSED),
        "the fully refused crate keeps its stock rlib as the artifact of record"
    );
    assert!(rlib_path(&dir, REFUSED).is_file(), "the stock rlib landed");
    assert!(
        !ingot_link_path(&dir, REFUSED).exists(),
        "the fully refused crate exports no binding table"
    );
    assert_eq!(
        dispatched_cg_runs_for(&report, REFUSED).len(),
        1,
        "the fully refused crate runs its stock CG session"
    );
    let store = evidence(&dir);
    assert!(
        store
            .get(&crate_ingot_index_key(REFUSED))
            .expect("the evidence store probes")
            .is_none(),
        "the fully refused crate emits no ingot index"
    );
}

/// The planted INV-01 control: a stale mixed record is never trusted. The
/// crate emitted mixed on the first build; its covered body is then
/// rewritten as a loop (fully refused), so the attempt writes a new
/// identity and leaves the old mixed record and old index in the store.
/// The vouch sees the identity mismatch and the driver links nothing —
/// the stock rlib stays the only artifact of record.
#[test]
fn a_stale_mixed_record_is_not_trusted() {
    let plugin = plugin_dylib();
    let dir = scratch("stale");
    let _guard = ScratchGuard(dir.clone());
    workspace_with_fixtures(&dir);

    let first = run_build(&request(&dir, &plugin)).expect("the first build succeeds");
    assert_eq!(
        dispatched_cg_runs_for(&first, MIXED).len(),
        1,
        "the precondition holds: the mixed unit ran stock CG"
    );
    assert!(
        ingot_link_path(&dir, MIXED).is_file(),
        "the precondition holds: the first build exported the mixed artifact"
    );
    let old_identity = evidence(&dir)
        .get(&crate_identity_key(MIXED))
        .expect("the evidence store probes")
        .expect("the identity record stands")
        .1;
    let old_identity_key = Key::of(&old_identity);

    // The edit: the covered body becomes a loop too, so this attempt emits
    // nothing and writes no mixed record — the previous record survives
    // beside the new identity derivation.
    fs::write(
        dir.join(MIXED).join("src/lib.rs"),
        "\
#[inline(never)]
pub fn covered(a: u64, b: u64) -> u64 {
    let mut total = 0u64;
    let mut i = 0u64;
    while i < b {
        total += a + i;
        i += 1;
    }
    total
}
",
    )
    .expect("the stale edit writes");

    let second = run_build(&request(&dir, &plugin)).expect("the edited build succeeds");
    assert_eq!(
        dispatched_cg_runs_for(&second, MIXED).len(),
        1,
        "the stale mixed unit takes the stock CG path"
    );
    let rlib = rlib_path(&dir, MIXED);
    assert!(rlib.is_file(), "the stock rlib is the artifact of record");
    assert!(
        !ingot_link_path(&dir, MIXED).exists(),
        "a stale mixed record never exports a binding table"
    );
    let store = evidence(&dir);
    let survived = store
        .get(&mixed_emit_key(MIXED))
        .expect("the evidence store probes")
        .expect("the old mixed record survives the refused attempt");
    assert!(
        matches!(Tag::unpack(survived.0), Some((Tag::MixedEmit, _))),
        "the surviving record is the old mixed-emit record"
    );
    let new_identity = store
        .get(&crate_identity_key(MIXED))
        .expect("the evidence store probes")
        .expect("the new identity record stands");
    assert_ne!(
        Key::of(&new_identity.1),
        old_identity_key,
        "the edit moved the live identity derivation"
    );
    let old_mixed =
        MixedEmitRecord::decode(&survived.1).expect("the surviving mixed record decodes");
    assert_ne!(
        Key::of(&new_identity.1).as_bytes(),
        &old_mixed.identity(),
        "the surviving mixed record names the old derivation only"
    );
}
