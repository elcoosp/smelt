//! W32 demo: the build-script execution half (§3.2) end to end.
//!
//! The demo builds the workspace's `m7_build_script` fixture
//! (`crates/smelt-driver/fixtures/m7_build_script`) — a `genreader` crate
//! whose `build.rs` writes a generated `gen.rs` and a `stamp.txt` echoing a
//! declared `input.txt`. The driver compiles that script with real `rustc`,
//! spawns it as a real sandboxed process, keys the run through
//! `smelt_cas::drive_rerun`, stores the `OUT_DIR` in the CAS, and joins the
//! `OUT_DIR` digest into the reader's key. A second build reuses the cached
//! run without re-spawning; an `input.txt` edit re-spawns the script and
//! moves the `OUT_DIR` digest (the join's load-bearing input).
//!
//! The real acceptance lives in `tests/m7_build_script.rs`; this demo runs
//! the same surface as a consumer would:
//!
//! ```sh
//! cargo run -p smelt-driver --example build_script_demo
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

use smelt_driver::{BuildRequest, run_build};

/// The workspace target dir: the driver binary lands there.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// Build the driver binary on demand (cargo is a no-op when fresh).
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
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/m7_build_script");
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

/// Print the build-script line for `package` (§3.2): `reran`, `OUT_DIR` digest,
/// joined reader key.
fn print_script(report: &smelt_driver::BuildReport, package: &str, label: &str) {
    let script = report
        .build_scripts
        .iter()
        .find(|line| line.package == package)
        .unwrap_or_else(|| panic!("the report carries the build script for `{package}`"));
    println!(
        "  {label}: script reran={} out_dir_digest={} reader_key={}",
        script.reran, script.out_dir_digest, script.reader_key,
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    build_targets();

    let dir = std::env::temp_dir().join(format!("smelt-driver-w32-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    copy_fixture_into(&dir);

    let request = BuildRequest {
        root: dir.clone(),
        workers: 1,
        driver: Some(target_dir().join("smelt-driver")),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
    };

    println!(
        "cold build (§3.2: the build script spawns, the reader compiles against the generated gen.rs)"
    );
    let report = run_build(&request)?;
    print_script(&report, "genreader", "cold");

    println!("warm build (§3.2: cached by content — the script is not re-spawned)");
    let report = run_build(&request)?;
    print_script(&report, "genreader", "warm");

    println!(
        "declared-input edit (§3.2: rerun-if-changed moves the OUT_DIR digest, the join's load-bearing input)"
    );
    fs::write(
        dir.join("genreader/input.txt"),
        "a changed declared input\n",
    )?;
    let report = run_build(&request)?;
    print_script(&report, "genreader", "edited");

    fs::remove_dir_all(&dir).ok();
    Ok(())
}
