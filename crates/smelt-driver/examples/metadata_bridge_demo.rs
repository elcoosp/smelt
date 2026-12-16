//! W08 backend demo: the §2.3.4 metadata bridge, live end to end.
//!
//! The demo builds the workspace's two-crate fixture (`crates/smelt/
//! fixtures/two_crate`) through real worker processes with the
//! `-Zcodegen-backend` plugin attempted, then prints the evidence the live
//! bridge leaves behind: the metadata records the coordinator committed
//! into the shared arena, the serve journal the loaded plugin wrote (the
//! zero-disk-read instrumentation — only a CAS serve journals), and the
//! `smelt why` diff that names the `deps` group.
//!
//! The real acceptance lives in `tests/m2_metadata_live.rs`; this demo
//! runs the same surface as a consumer would:
//!
//! ```sh
//! cargo run -p smelt-driver --example metadata_bridge_demo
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

use smelt_cas::{Group, MappedStore, Store, Tag};
use smelt_driver::{BuildRequest, run_build, run_why};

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

/// Build the driver binary and the plugin dylib on demand (cargo is a
/// no-op when fresh), so the demo drives the current build's real seams.
fn build_targets() {
    let root = target_dir()
        .parent()
        .expect("target has a parent")
        .to_path_buf();
    for args in [
        ["build", "-p", "smelt-driver", "--bin", "smelt-driver"].as_slice(),
        ["build", "-p", "smelt-codegen"].as_slice(),
    ] {
        let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(args)
            .current_dir(&root)
            .status()
            .expect("cargo runs");
        assert!(built.success(), "{args:?} builds");
    }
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    build_targets();

    let dir = std::env::temp_dir().join(format!("smelt-driver-w08-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    copy_fixture_into(&dir);

    let report = run_build(&BuildRequest {
        root: dir.clone(),
        workers: 2,
        driver: Some(target_dir().join("smelt-driver")),
        plugin: None, // located beside the driver binary when built
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })?;
    println!("smelt build {}", dir.display());
    for unit in &report.units {
        println!(
            "  {} {} [{}]",
            unit.package,
            unit.name,
            if unit.rebuilt { "rebuilt" } else { "reused" }
        );
    }

    // The §2.3.4 mapping edge: each unit's `.rmeta` is committed into the
    // shared arena under its output rlib's path before any dependent ran.
    let arena = MappedStore::open(&dir.join("target/smelt/arena.cas"))?;
    for unit in &report.units {
        let rlib = dir
            .join("target/smelt/out")
            .join(format!("lib{}.rlib", unit.name));
        let record = arena.get(&smelt_cas::metadata_key(&rlib))?;
        match record {
            Some((tag, bytes)) => {
                let (kind, _) = Tag::unpack(tag).expect("a packed tag unpacks");
                println!(
                    "  arena carries `{}` metadata: {} bytes under {:?}",
                    unit.name,
                    bytes.len(),
                    kind
                );
            }
            None => println!(
                "  arena carries no `{}` metadata (not committed)",
                unit.name
            ),
        }
    }

    // The serve journal: only the loaded plugin's bridge writes it, and
    // only when the bytes came out of the arena probe.
    let dependent = report.units[1].name.clone();
    let dependency = report.units[0].name.clone();
    let dependency_rlib = dir
        .join("target/smelt/out")
        .join(format!("lib{dependency}.rlib"));
    let fallbacks = smelt_cas::FileStore::open(&dir.join("target/smelt/fallbacks.cas"))?;
    let journal = fallbacks.get(&smelt_cas::metadata_serve_key(&dependency_rlib))?;
    match journal {
        Some((_, bytes)) => {
            println!(
                "  `{dependent}`'s session served `{dependency}`'s metadata from the CAS arena \
                 (journal entry: {} B key record) — zero disk reads",
                bytes.len()
            );
        }
        None => {
            println!(
                "  no serve journal entry for `{dependency}`: the session delegated to the \
                 stock supply (no plugin attempt, or the record was not committed)"
            );
        }
    }

    // `smelt why`: the served metadata's content key rides the `deps`
    // group, so a changed dependency names the group that reran the unit.
    let why = run_why(&dir)?;
    for unit in why.units {
        let deps = unit.report.group(Group::Deps);
        if let smelt_cas::GroupDiff::Changed { added, removed } = deps {
            println!(
                "  why {}: deps changed (+{} keys, -{} keys)",
                unit.name,
                added.len(),
                removed.len()
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
