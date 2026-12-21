//! W09 acceptance at the driver level: incremental on RAM, enabled by
//! default, with the session-recycling invariant holding across sessions
//! of one worker process.
//!
//! The row's §5 acceptance, quoted from `docs/ARCHITECTURE.md` (W09):
//!
//! > "Acceptance: `cargo test -p smelt-driver --test m2_incremental` —
//! >  warm second session reuses the dep-graph (red-green counters), no
//! >  hang under a 30 s watchdog; INV-08 test green."
//!
//! The test drives the two-crate fixture through the real pool with ONE
//! worker (`workers: 1`), so every real compile session rides the same
//! resident process — §2.3.1's INV-08 scenario ("fresh arenas per crate;
//! `GlobalCtxt` and arenas dropped before the next entrypoint call") is
//! the loop's structure, and the test is the two-sessions-plus evidence
//! the plan asks for. The red-green counters are the dep-graph's own
//! work-product decision, observed honestly from the outside: a warm
//! session whose inputs are unchanged reuses the cached object file
//! (green — same path, same bytes, untouched mtime), while a body edit
//! recomputes it (red — new bytes).

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use smelt_driver::{BuildRequest, run_build};

/// The plan's watchdog (§5 W09): "no hang under a 30 s watchdog". Every
/// build phase runs on its own thread behind a 30 s receive deadline — a
/// session that hangs fails the test naming the watchdog instead of
/// stalling the harness.
const WATCHDOG: Duration = Duration::from_secs(30);

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "smelt-driver-m2-incr-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// The stock request. `plugin: None` is the pool's AUTO-LOCATE (the W37
/// default-attempt: `request.plugin.or_else(plugin_beside(driver))`), and
/// since W51 grew the D-04 subset the fixture's plain-arithmetic bodies
/// EMIT covered — the auto-located plugin closes every unit covered-done
/// and the stock CG session this test's premise reads (the work products
/// under `incremental_root/stock`) never runs. The §5 W09 acceptance is
/// the STOCK incremental store's red-green behavior, so the request pins
/// it honestly: a copy of the driver binary in a directory with no dylib
/// beside it (the `bounds.rs::stock_driver_copy` precedent) makes the
/// locator's `plugin_beside` miss and the build rides stock.
fn stock_driver(dir: &Path) -> PathBuf {
    let copy = dir.join("stock-driver-bin").join("smelt-driver");
    fs::create_dir_all(copy.parent().expect("the copy dir exists"))
        .expect("the stock-driver copy dir creates");
    if !copy.is_file() {
        fs::copy(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver")), &copy)
            .expect("the driver binary copies");
    }
    copy
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 1,
        driver: Some(stock_driver(dir)),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// One build phase behind the plan's watchdog: the deadline is the
/// assertion, the result its payload.
fn watched(request: BuildRequest, phase: &'static str) -> smelt_driver::BuildReport {
    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let report = run_build(&request).expect("the build succeeds");
        sender
            .send(report)
            .expect("the watchdog harness is still listening");
    });
    let report = receiver.recv_timeout(WATCHDOG).unwrap_or_else(|_| {
        panic!(
            "{phase} hung past the plan's 30 s watchdog (§5 W09): the \
             incremental session never answered"
        )
    });
    let _ = worker.join();
    report
}

/// The dep-graph work products one unit left behind in the engine's
/// stock store (`stock/` — the worker subdivides the coordinator's root
/// per config kind, `plugin/` for §2.4.5 attempts): the object files
/// rustc caches in the unit's incremental directory, as (path, bytes,
/// mtime) — the triple a green session must preserve and a red session
/// must recompute.
fn work_products(root: &Path, unit: &str) -> Vec<(PathBuf, Vec<u8>, u64)> {
    let incremental = smelt_driver::incremental_root(root).join("stock");
    let mut products = Vec::new();
    let Ok(crate_dirs) = fs::read_dir(&incremental) else {
        return products;
    };
    for crate_dir in crate_dirs {
        let crate_dir = crate_dir.unwrap();
        if !crate_dir.file_name().to_string_lossy().starts_with(unit) {
            continue;
        }
        // rustc's layout: `<crate>-<hash>/s-<session>-final/<cgu>.o` — the
        // session directory itself carries the `final` suffix.
        for session_dir in fs::read_dir(crate_dir.path()).unwrap() {
            let session_dir = session_dir.unwrap().path();
            let Ok(objects) = fs::read_dir(&session_dir) else {
                continue;
            };
            for object in objects {
                let object = object.unwrap().path();
                if object.extension().is_none_or(|ext| ext != "o") {
                    continue;
                }
                let bytes = fs::read(&object).unwrap();
                let mtime = u64::try_from(
                    fs::metadata(&object)
                        .unwrap()
                        .modified()
                        .unwrap()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos(),
                )
                .unwrap_or(u64::MAX);
                products.push((object, bytes, mtime));
            }
        }
    }
    products.sort_by(|left, right| left.0.cmp(&right.0));
    products
}

/// Remove the scratch tree and the RAM incremental root even on failure:
/// the test owns both lifecycles.
struct ScratchGuard(PathBuf);

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
        let _ = fs::remove_dir_all(smelt_driver::incremental_root(&self.0));
    }
}

/// The §5 W09 acceptance, verbatim: the warm second session reuses the
/// dep-graph (green — every cached object preserved byte-for-byte at its
/// mtime), a body edit recomputes it (red — new bytes), and no phase
/// hangs past the 30 s watchdog. All three sessions ride one worker
/// process (`workers: 1`), so INV-08's session recycling is what let
/// them all answer.
#[test]
fn a_warm_second_session_reuses_the_dep_graph_without_hanging() {
    let dir = scratch("warm");
    let _guard = ScratchGuard(dir.clone());
    copy_fixture_into(&dir);

    // Session 1 — the cold build: both units compile, and rustc caches
    // their work products in the per-root RAM incremental directory.
    let first = watched(request(&dir), "the cold build");
    assert!(first.units.iter().all(|unit| unit.rebuilt));
    let cold = work_products(&dir, "liba");
    assert!(
        !cold.is_empty(),
        "the cold session cached work products in the incremental dir"
    );

    // Session 2 — warm: the unit's rlib is gone (the coordinator's
    // staleness must reschedule it) but the sources and the dep-graph
    // stand, so rustc re-opens the loaded graph and answers green: every
    // cached object survives at its path, bytes, and mtime.
    let liba_rlib = first
        .units
        .iter()
        .find(|unit| unit.name == "liba")
        .expect("liba scheduled")
        .rlib
        .clone();
    fs::remove_file(&liba_rlib).unwrap();
    let second = watched(request(&dir), "the warm build");
    let liba_second = second
        .units
        .iter()
        .find(|unit| unit.name == "liba")
        .expect("the missing output reschedules liba");
    assert!(liba_second.rebuilt, "the deleted rlib forces the session");
    let warm = work_products(&dir, "liba");
    assert_eq!(
        warm.len(),
        cold.len(),
        "the warm session preserves every work product"
    );
    for (cold_product, warm_product) in cold.iter().zip(warm.iter()) {
        assert_eq!(
            cold_product.2,
            warm_product.2,
            "a green work product is reused, not rewritten: {}",
            cold_product.0.display()
        );
        assert_eq!(cold_product.1, warm_product.1, "the bytes are the cache");
    }
    assert!(liba_rlib.is_file(), "the warm session restored the rlib");

    // Session 3 — red: a body edit (same items, same signatures) must
    // recompute liba's code, and only its own dep-graph entry goes red.
    fs::write(
        dir.join("liba/src/lib.rs"),
        "pub fn anchor() -> i32 {\n    18\n}\n",
    )
    .unwrap();
    let third = watched(request(&dir), "the edited build");
    assert!(
        third
            .units
            .iter()
            .find(|unit| unit.name == "liba")
            .expect("liba scheduled")
            .rebuilt,
        "the edited body rebuilds liba"
    );
    let red = work_products(&dir, "liba");
    assert_eq!(red.len(), warm.len(), "the same work products exist");
    let recomputed = warm
        .iter()
        .zip(red.iter())
        .filter(|(before, after)| before.1 != after.1)
        .count();
    assert!(
        recomputed >= 1,
        "the body edit recomputed liba's code (the red counter)"
    );
}

/// §2.3.5 (D-07, with the measured deviation the module docs carry): the
/// incremental store is per build root — beside its outputs, so it shares
/// their filesystem — and one root always names the same store while two
/// checkouts never share one.
#[test]
fn the_incremental_store_is_per_root_and_beside_the_outputs() {
    let first = PathBuf::from("/tmp/smelt-incr-root-a");
    let second = PathBuf::from("/tmp/smelt-incr-root-b");
    let first_root = smelt_driver::incremental_root(&first);
    let second_root = smelt_driver::incremental_root(&second);
    assert_ne!(
        first_root, second_root,
        "two roots never share a dep-graph store"
    );
    assert_eq!(
        first_root,
        smelt_driver::incremental_root(&first),
        "one root always names the same store"
    );
    assert_eq!(
        first_root,
        first.join("target/smelt/incremental"),
        "the store sits beside the outputs it feeds"
    );
}
