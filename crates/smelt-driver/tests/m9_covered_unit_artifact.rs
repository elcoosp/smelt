//! W46 NOUN A acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — the
//! covered-unit stock-session elimination: the linked ingots become the
//! artifact of record, quoted from the plan order:
//!
//! > "when Forge covers EVERY body in a unit, eliminate the stock CG
//! >  re-invocation: link the emitted ingots as the artifact of record
//! >  (the W16 image link), gated on full-unit coverage telemetry (D-04);
//! >  partial coverage keeps the measured stock fallback"
//!
//! and from §2.4.5's own boundary clause, which this order supersedes for
//! covered units:
//!
//! > "Either way the stock rlib remains the artifact of record until W16
//! >  links ingots."
//!
//! The real seam is the one W16 landed and the build path never consumed:
//! the plugin attempt's `Tag::IngotIndex` (the D-04 coverage telemetry)
//! names the fully-covered emit in the records store, and the driver's
//! gate — after the attempt's fallback, before the §2.4.5 re-invocation —
//! links the emitted ingots through [`smelt_image::link_crate_ingots`]
//! into a real dev image and records the binding table as the unit's
//! artifact of record. A fully-covered fixture unit's build dispatches
//! ZERO stock CG sessions; the linked artifact is what a downstream
//! consumer reads (the test re-links it and executes a body — the W16
//! acceptance's own execution proof); the ingot artifact is byte-identical
//! across checkouts. Planted controls: a stock-bound dependent (an
//! uncovered crate downstream) keeps the covered unit's measured stock
//! re-invocation, and a stale ingot index (a crate that emitted before,
//! then grew an unsupported body) never passes the gate.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{FileStore, Store, Tag, crate_ingot_index_key};
use smelt_driver::{BuildReport, BuildRequest, run_build};
use smelt_image::{dev_image_for, link_crate_ingots};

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
        "smelt-driver-w46-covered-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    // A child process resolves its cwd physically (macOS's /var →
    // /private/var), so probe the same spelling it commits under.
    fs::canonicalize(&dir).expect("the scratch dir resolves")
}

/// The plan's covered-arm flags (§2.4.3's `-O0` tier, the m2 acceptance's
/// own precedent): the D-04 v1 subset's arithmetic is the Forge core's
/// unchecked word ops, so `-Cdebug-assertions=no` is what makes the
/// fixture's bodies emit.
fn covered_flags() -> Vec<String> {
    vec!["-Cdebug-assertions=no".to_owned()]
}

/// The two-crate fixture (the W12/W14 precedent, copied by content):
/// `liba::anchor` and `libb::doubled` both lower under the covered tier,
/// and `libb` depends on `liba` — the two-unit closure the gate skips
/// end to end when every body is covered.
fn copy_fixture_into(dir: &Path) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above smelt")
        .join("crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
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

/// The stock-bound planted dependent: `libb` grows a body outside the v1
/// subset (three arriving arguments — the mini-ABI reserves two
/// call-argument registers, the m2 control's shape), so `libb` refuses
/// Forge entirely while `liba` still emits. `libb`'s stock CG is what
/// keeps `liba`'s rlib a live consumer demand.
fn plant_stock_bound_dependent(dir: &Path) {
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn triple(a: u64, b: u64, c: u64) -> u64 {\n    a + b + c\n}\n",
    )
    .expect("the stock-bound body writes");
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

/// The ingot-link artifact of record's path: the covered unit's primary
/// output, beside where its stock rlib would have landed.
fn ingot_link_path(dir: &Path, name: &str) -> PathBuf {
    dir.join("target/smelt/out")
        .join(format!("lib{name}.ingot-link"))
}

/// The dispatched stock CG runs a build's trace carries: the §2.4.5
/// re-invocations the gate must eliminate for covered units.
fn dispatched_cg_runs(report: &BuildReport) -> Vec<&smelt_driver::SchedRun> {
    report
        .trace
        .runs
        .iter()
        .filter(|run| run.phase == smelt_cas::Phase::Cg && run.dispatched)
        .collect()
}

/// The evidence store every attempt writes beside the arena.
fn evidence(dir: &Path) -> FileStore {
    FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens")
}

/// The INV-12 tuple context every measured or structural claim in this
/// file rides (dev class gates nothing).
fn print_inv12(context: &str) {
    println!(
        "W46 covered-unit record ({context}) | commit {} | runner class dev (2-core \
         linux-x86_64 sandbox) | fixture two_crate + planted controls | command cargo \
         test -p smelt-driver --test m9_covered_unit_artifact | plan target: the §4.1 \
         warm-edit order — dev-class numbers gate nothing (INV-12)",
        option_env!("SMELT_GIT_COMMIT").unwrap_or("local (uncommitted)")
    );
}

/// The NOUN A core leg: a fully-covered two-unit closure builds with ZERO
/// stock CG sessions, and each unit's artifact of record is the linked
/// ingot binding table the gate exported — not a stock rlib.
#[test]
fn a_fully_covered_unit_links_its_ingots_as_the_artifact_of_record_without_a_stock_cg_session() {
    let plugin = plugin_dylib();
    let dir = scratch("gate");
    copy_fixture_into(&dir);

    let report = run_build(&request(&dir, &plugin)).expect("the covered build succeeds");
    print_inv12("the covered gate closes both units");

    let cg = dispatched_cg_runs(&report);
    assert!(
        cg.is_empty(),
        "a fully covered closure dispatches zero stock CG sessions: {cg:?}"
    );
    for unit in &report.units {
        let artifact = ingot_link_path(&dir, &unit.name);
        assert_eq!(
            unit.rlib, artifact,
            "the covered unit's artifact of record is the ingot link"
        );
        assert!(
            artifact.is_file(),
            "the ingot-link artifact landed: {artifact:?}"
        );
        let bytes = fs::read(&artifact).expect("the artifact reads");
        assert_eq!(
            smelt_cas::Key::of(&bytes),
            unit.output_key,
            "the artifact of record content-keys into the record"
        );
    }

    // The coverage telemetry the gate vouched: every unit carries this
    // attempt's full-coverage emit record (the identity the index belongs
    // to) and its ingot index.
    let store = evidence(&dir);
    for name in ["liba", "libb"] {
        let index = store
            .get(&crate_ingot_index_key(name))
            .expect("the evidence store probes")
            .expect("the fully covered crate carries its ingot index");
        assert!(
            matches!(Tag::unpack(index.0), Some((Tag::IngotIndex, _))),
            "the index record carries the ingot-index tag"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The downstream-consumer leg: the ingot artifact is what a consumer
/// reads — the artifact's binding table names exactly the indexed ingot
/// set, and the real W16 link over the same store executes a body (the
/// m3 precedent's execution proof) without any stock rlib in the picture.
#[test]
fn the_linked_ingot_artifact_is_what_downstream_consumers_read_and_execute() {
    let plugin = plugin_dylib();
    let dir = scratch("consumer");
    copy_fixture_into(&dir);

    let report = run_build(&request(&dir, &plugin)).expect("the covered build succeeds");
    assert!(
        dispatched_cg_runs(&report).is_empty(),
        "the precondition holds: zero stock CG sessions"
    );

    // The artifact decodes against the store's index: every binding names
    // an indexed ingot key, no invention.
    let artifact_bytes = fs::read(ingot_link_path(&dir, "liba")).expect("the artifact reads");
    let decoded = smelt_image::decode_crate_link(&artifact_bytes)
        .expect("the artifact binding table decodes");
    let store = evidence(&dir);
    let index = smelt_cas::CrateIngotIndex::decode(
        &store
            .get(&crate_ingot_index_key("liba"))
            .expect("the store probes")
            .expect("the index exists")
            .1,
    )
    .expect("the index decodes");
    let indexed: std::collections::BTreeSet<_> = index.keys().iter().collect();
    let bound: std::collections::BTreeSet<_> = decoded.bindings.iter().map(|b| &b.key).collect();
    assert_eq!(
        indexed, bound,
        "the artifact binds exactly the indexed ingot set"
    );

    // The consumer edge: the same store links into a fresh dev image and
    // the published body executes — the artifact of record is real code,
    // reachable without a stock rlib.
    let mut image = dev_image_for(smelt_image::host_isa()).expect("the dev image maps");
    let link = link_crate_ingots(&store, &mut image, "liba").expect("the consumer link binds");
    let anchor = link
        .bindings
        .iter()
        .find(|bound| decoded.bindings.iter().any(|b| b.key == bound.key))
        .expect("the linked set covers the artifact's bindings");
    let handle = image
        .entry_handle(anchor.binding.symbol)
        .expect("the body's entry resolves");
    let answered = handle.call_x86_64();
    assert_eq!(
        answered, 17,
        "liba::anchor executes through the linked artifact of record"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The planted §2.4.5 control: partial coverage keeps the measured stock
/// fallback — and a covered unit whose downstream is stock-bound keeps its
/// own re-invocation (its rlib is a live consumer demand), so the build
/// still answers with every stock rlib in the chain.
#[test]
fn a_partial_coverage_closure_keeps_the_measured_stock_fallback() {
    let plugin = plugin_dylib();
    let dir = scratch("partial");
    copy_fixture_into(&dir);
    plant_stock_bound_dependent(&dir);

    let report = run_build(&request(&dir, &plugin)).expect("the mixed build succeeds");
    print_inv12("the stock-bound dependent keeps its re-invocation");

    let cg = dispatched_cg_runs(&report);
    assert!(
        cg.len() == 2,
        "liba (covered but stock-bound downstream) and libb (uncovered) both \
         re-invoke stock: {cg:?}"
    );
    for name in ["liba", "libb"] {
        let rlib = dir.join("target/smelt/out").join(format!("lib{name}.rlib"));
        assert!(rlib.is_file(), "the stock rlib of record landed: {rlib:?}");
    }
    // liba still emitted: the telemetry is present, the gate merely kept
    // the stock fallback for the downstream's sake.
    let store = evidence(&dir);
    assert!(
        store
            .get(&crate_ingot_index_key("liba"))
            .expect("the store probes")
            .is_some(),
        "the covered member still emitted its ingots"
    );
    assert!(
        store
            .get(&crate_ingot_index_key("libb"))
            .expect("the store probes")
            .is_none(),
        "the stock-bound member emitted no ingots"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The planted INV-01 control: a stale ingot index never passes the gate.
/// The crate emitted under its old body; the body then grew past the v1
/// subset — this attempt's identity disagrees with the recorded emit, so
/// the gate keeps the stock re-invocation instead of serving the old
/// code as the artifact of record.
#[test]
fn a_stale_ingot_index_never_passes_the_gate() {
    let plugin = plugin_dylib();
    let dir = scratch("stale");
    copy_fixture_into(&dir);

    let first = run_build(&request(&dir, &plugin)).expect("the covered build succeeds");
    assert!(
        dispatched_cg_runs(&first).is_empty(),
        "the first build is fully covered: zero stock CG sessions"
    );
    let stale_artifact = fs::read(ingot_link_path(&dir, "liba")).expect("the artifact reads");

    plant_stock_bound_dependent(&dir);
    let second = run_build(&request(&dir, &plugin)).expect("the edited build succeeds");

    let cg = dispatched_cg_runs(&second);
    assert!(
        cg.len() == 2,
        "the stale index keeps the stock re-invocation for both units: {cg:?}"
    );
    let rlib = dir.join("target/smelt/out").join("libliba.rlib");
    assert!(rlib.is_file(), "the fresh stock rlib of record landed");
    let artifact = fs::read(ingot_link_path(&dir, "liba")).unwrap_or_default();
    assert_ne!(
        artifact, stale_artifact,
        "the stale artifact is not what the gate would have served"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The W37/W41 identity precedent, now for the ingot artifact: two
/// checkouts of the same fixture derive byte-identical ingot-link
/// artifacts — the binding table is a pure function of the emitted ingot
/// set and the image layout.
#[test]
fn cross_checkout_byte_identity_holds_for_the_ingot_artifact() {
    let plugin = plugin_dylib();
    let first = scratch("checkout-a");
    let second = scratch("checkout-b");
    copy_fixture_into(&first);
    copy_fixture_into(&second);

    let one = run_build(&request(&first, &plugin)).expect("the first checkout builds");
    let two = run_build(&request(&second, &plugin)).expect("the second checkout builds");
    assert!(
        dispatched_cg_runs(&one).is_empty() && dispatched_cg_runs(&two).is_empty(),
        "both checkouts build covered"
    );

    let one_bytes = fs::read(ingot_link_path(&first, "liba")).expect("the first artifact reads");
    let two_bytes = fs::read(ingot_link_path(&second, "liba")).expect("the second artifact reads");
    assert_eq!(
        one_bytes, two_bytes,
        "the ingot artifact is byte-identical across checkouts"
    );
    let _ = fs::remove_dir_all(&first);
    let _ = fs::remove_dir_all(&second);
}

/// The warm cycle: the covered closure's reuse gate vouches the ingot
/// artifact by content — the second cycle answers as a no-op without a
/// single dispatch, the same contract the stock rlib path honors.
#[test]
fn the_covered_closure_no_ops_warm_over_the_ingot_artifact() {
    let plugin = plugin_dylib();
    let dir = scratch("warm");
    copy_fixture_into(&dir);

    let mut session = smelt_driver::BuildSession::begin(&request(&dir, &plugin))
        .expect("the resident session opens");
    let first = session
        .build(&request(&dir, &plugin))
        .expect("the cold cycle");
    assert!(
        dispatched_cg_runs(&first).is_empty(),
        "the cold cycle builds covered"
    );

    let second = session
        .build(&request(&dir, &plugin))
        .expect("the warm cycle");
    assert!(
        second.already_built || second.units.iter().all(|unit| !unit.rebuilt),
        "the covered closure no-ops warm: {:?}",
        second.units
    );
    session.shutdown().expect("the session shuts down");
    let _ = fs::remove_dir_all(&dir);
}
