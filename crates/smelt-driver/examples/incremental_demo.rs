//! W09 demo: incremental on by default, warm dep-graph reuse end to end.
//!
//! The demo builds the workspace's two-crate fixture (`crates/smelt/
//! fixtures/two_crate`) through real worker processes three times: the
//! cold build fills the per-root incremental store, a warm build forces
//! liba's session to re-open the loaded dep-graph after its rlib was
//! removed (every cached work product is reused — the object files keep
//! their bytes and mtimes), and an edited build recomputes liba's code
//! (the red side of the red-green decision).
//!
//! The real acceptance lives in `tests/m2_incremental.rs`; this demo runs
//! the same surface as a consumer would:
//!
//! ```sh
//! cargo run -p smelt-driver --example incremental_demo
//! ```

// The load-bearing `extern crate` block (see `crates/smelt/src/main.rs`):
// this example links the driver's rustc sysroot dylibs through the crate.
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

use smelt_driver::{BuildRequest, incremental_root, run_build};

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there, so `BuildRequest::plugin: None` finds the
/// backend automatically.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// Build the driver binary on demand (cargo is a no-op when fresh), so
/// the demo drives the current build's real seams.
fn build_targets() {
    let root = target_dir()
        .parent()
        .expect("target has a parent")
        .to_path_buf();
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-driver", "--bin", "smelt-driver"].as_slice())
        .current_dir(&root)
        .status()
        .expect("cargo runs");
    assert!(built.success(), "building smelt-driver");
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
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

/// The work products one unit's stock store holds: (path, bytes, mtime)
/// triples under `incremental/stock/<crate>-*/s-*-final/*.o`.
fn work_products(root: &Path, unit: &str) -> Vec<(PathBuf, Vec<u8>, u64)> {
    let store = incremental_root(root).join("stock");
    let mut products = Vec::new();
    let Ok(crate_dirs) = fs::read_dir(&store) else {
        return products;
    };
    for crate_dir in crate_dirs {
        let crate_dir = crate_dir.expect("the crate dir reads");
        if !crate_dir.file_name().to_string_lossy().starts_with(unit) {
            continue;
        }
        for session_dir in fs::read_dir(crate_dir.path()).expect("the crate dir lists") {
            let session_dir = session_dir.expect("the session dir reads").path();
            let Ok(objects) = fs::read_dir(&session_dir) else {
                continue;
            };
            for object in objects {
                let object = object.expect("the object reads").path();
                if object.extension().is_none_or(|ext| ext != "o") {
                    continue;
                }
                let bytes = fs::read(&object).expect("the object bytes read");
                let mtime = u64::try_from(
                    fs::metadata(&object)
                        .expect("the object stats")
                        .modified()
                        .expect("the mtime reads")
                        .duration_since(std::time::UNIX_EPOCH)
                        .expect("the mtime is post-epoch")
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    build_targets();

    let dir = std::env::temp_dir().join(format!("smelt-driver-w09-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    copy_fixture_into(&dir);

    let request = BuildRequest {
        root: dir.clone(),
        workers: 1, // one resident worker: every session rides the same loop (INV-08)
        driver: Some(target_dir().join("smelt-driver")),
        plugin: None, // located beside the driver binary when built
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };

    println!("cold build {}", dir.display());
    let report = run_build(&request)?;
    for unit in &report.units {
        println!(
            "  {} {} [{}]",
            unit.package,
            unit.name,
            if unit.rebuilt { "rebuilt" } else { "reused" }
        );
    }
    let cold = work_products(&dir, "liba");
    println!(
        "  the store at {} holds {} liba work product(s)",
        incremental_root(&dir).join("stock").display(),
        cold.len()
    );

    // The warm build: liba's rlib is removed, so the coordinator must
    // reschedule it, but the sources and the dep-graph stand — rustc
    // re-opens the loaded graph and answers green, reusing every cached
    // work product at its bytes and mtime.
    let liba_rlib = dir.join("target/smelt/out/libliba.rlib");
    fs::remove_file(&liba_rlib)?;
    println!("warm build (liba's rlib removed; the dep-graph stands)");
    let report = run_build(&request)?;
    for unit in &report.units {
        println!(
            "  {} {} [{}]",
            unit.package,
            unit.name,
            if unit.rebuilt { "rebuilt" } else { "reused" }
        );
    }
    let warm = work_products(&dir, "liba");
    let reused = cold
        .iter()
        .zip(warm.iter())
        .filter(|(before, after)| before.2 == after.2 && before.1 == after.1)
        .count();
    println!(
        "  {reused}/{} work product(s) reused at their bytes and mtime (the green counter)",
        warm.len()
    );
    assert_eq!(cold.len(), warm.len(), "the warm build preserves the store");
    assert!(
        reused == cold.len() && reused > 0,
        "a warm session with unchanged inputs reuses every work product"
    );

    // The edited build: a body edit (same items, same signatures) must
    // recompute liba's code — the red counter.
    fs::write(
        dir.join("liba/src/lib.rs"),
        "pub fn anchor() -> i32 {\n    18\n}\n",
    )?;
    println!("edited build (liba's body changed)");
    let report = run_build(&request)?;
    for unit in &report.units {
        println!(
            "  {} {} [{}]",
            unit.package,
            unit.name,
            if unit.rebuilt { "rebuilt" } else { "reused" }
        );
    }
    let red = work_products(&dir, "liba");
    let recomputed = warm
        .iter()
        .zip(red.iter())
        .filter(|(before, after)| before.1 != after.1)
        .count();
    println!("  {recomputed} work product(s) recomputed (the red counter)");
    assert!(recomputed > 0, "a body edit recomputes liba's code");

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(incremental_root(&dir));
    Ok(())
}
