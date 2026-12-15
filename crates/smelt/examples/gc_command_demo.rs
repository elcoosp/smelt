//! `smelt gc` command demo: the §5 W24 collection over real superseded
//! generations, with the §2.2.6 lease protocol live on both sides.
//!
//! The demo builds a scratch CORPUS-2 checkout twice with a source edit
//! between the builds — the first build's generation record becomes the
//! superseded garbage the plan's gc reaps — then holds a lease for a live
//! child process and runs the real command edge (`smelt::gc::run_at`) over
//! the records store:
//!
//! 1. the first collection, with the live lease protecting the superseded
//!    answer it roots — the record survives (INV-10);
//! 2. the child killed, the second collection reaps the stale lease file
//!    (`kill(pid, 0)` says dead) and collects the record it guarded;
//! 3. the replaced tip segment, retired beside the store and unlinked by
//!    an expired-grace pass (§7 D-05).
//!
//! ```sh
//! cargo run -p smelt --example gc_command_demo
//! ```

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this example
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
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

use smelt::gc;
use smelt_cas::{FileStore, Lease, Store};
use smelt_driver::generation_certificate;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The scratch fixture: the workspace's own CORPUS-2 (liba ← libb).
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-gc-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    copy_tree(Path::new("crates/smelt/fixtures/two_crate"), &dir);
    let dir = dir;

    println!("# two real builds with an edit between them: generation 1 goes superseded\n");
    build(&dir)?;
    let first = generation_certificate(&dir)?.expect("the first build commits");
    edit_liba(&dir);
    build(&dir)?;

    // A live command's lease roots the superseded answer: a real child
    // process plays the long-lived session, the lease file is the
    // protocol's own bytes (§2.2.6).
    let mut holder = Command::new("sleep").arg("30").spawn()?;
    let pid = holder.id();
    let lease = Lease {
        pid,
        generation: 1,
        roots: vec![first.latest],
    };
    fs::create_dir_all(gc::leases_dir(&dir))?;
    fs::write(
        gc::leases_dir(&dir).join(format!("{pid}.lease")),
        lease.encode(),
    )?;
    println!("# live lease held by pid {pid} rooting the superseded record\n");

    let report = gc::run_with(&dir, gc::GcLimits::default())?;
    print!("{}", report.render(&dir));
    let survives = FileStore::open(&dir.join("target/smelt/records.cas"))?
        .get(&first.latest)?
        .is_some();
    println!(
        "\n# the superseded record {} (INV-10: the live lease protects its roots)",
        if survives {
            "survived the collection"
        } else {
            "was collected"
        }
    );

    println!("\n# the holder dies; the stale lease is reaped and protects nothing\n");
    let _ = holder.kill();
    let _ = holder.wait();
    let report = gc::run_with(&dir, gc::GcLimits::default())?;
    print!("{}", report.render(&dir));
    let gone = FileStore::open(&dir.join("target/smelt/records.cas"))?
        .get(&first.latest)?
        .is_none();
    println!(
        "\n# the guarded record {} (the dropped lease root is the detector)",
        if gone {
            "is now collected"
        } else {
            "still serves"
        }
    );

    println!("\n# the retired tip segments, unlinked once their grace expires (D-05)\n");
    let expired = gc::GcLimits {
        grace: std::time::Duration::ZERO,
    };
    let report = gc::run_with(&dir, expired)?;
    print!("{}", report.render(&dir));

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

/// One real `smelt build` (real workers): the driver binary and the plugin
/// dylib are built on demand and named explicitly — an example runs from
/// `target/debug/examples/`, where "beside this process" does not reach
/// them.
fn build(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target = manifest
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&manifest)
        .join("target/debug");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let workspace = target.parent().and_then(Path::parent).unwrap_or(&manifest);
    for args in [
        vec!["build", "-p", "smelt-driver", "--bin", "smelt-driver"],
        vec!["build", "-p", "smelt-codegen"],
    ] {
        let status = Command::new(&cargo)
            .args(&args)
            .current_dir(workspace)
            .status()?;
        assert!(status.success(), "{args:?} builds for the demo");
    }
    let request = smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: std::thread::available_parallelism().map_or(2, std::num::NonZero::get),
        driver: Some(target.join("smelt-driver")),
        plugin: Some(target.join(format!(
            "{}smelt_codegen{}",
            std::env::consts::DLL_PREFIX,
            std::env::consts::DLL_SUFFIX
        ))),
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    let report = smelt_driver::run_build(&request)?;
    for unit in &report.units {
        println!(
            "  {} {} ({}): {} [{}]",
            unit.package,
            unit.name,
            unit.rlib.display(),
            if unit.rebuilt { "rebuilt" } else { "reused" },
            unit.output_key
        );
    }
    println!("  generation {} committed", report.generation);
    Ok(())
}

/// A one-line body edit in `liba`: the second build's unit reruns.
fn edit_liba(root: &Path) {
    let source = root.join("liba/src/lib.rs");
    let text = fs::read_to_string(&source).expect("liba reads");
    fs::write(&source, format!("{text}// gc-demo edit\n")).expect("liba writes");
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the scratch dir creates");
    for entry in fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the fixture entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("the fixture file copies");
        }
    }
}
