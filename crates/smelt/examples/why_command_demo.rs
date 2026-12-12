//! `smelt why [crate]` command demo: the recorded-reads explanation (§1.4).
//!
//! > "`smelt why [crate]`: read the record's read-list + key; diff against
//! >  prior build's key group by group (source, deps, env, link, flags);
//! >  print changed groups and specific input digests. Answers from
//! >  recorded reads, never guessing."
//!
//! The arc over a scratch copy of the CORPUS-2 fixture, through real
//! workers: `why` before any build refuses with direction (the answer
//! needs a generation of record); the cold build records generation one;
//! an edit to `libb`'s body reruns exactly `libb`; and `why` diffs the two
//! recorded generations group by group — `libb`'s `source` group moved,
//! `liba`'s reads did not — once as the text report, once as the §2.1
//! contract's `--json` object scoped to one package. The decision core is
//! the cas `explain` oracle; this example walks the command layer
//! (`smelt::why::run_at` / `run_json_at`) around it:
//!
//! ```sh
//! cargo run -p smelt --example why_command_demo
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

use std::path::{Path, PathBuf};

use smelt::build;
use smelt::why;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The scratch fixture: the workspace's own CORPUS-2 (liba ← libb).
    // Builds write `target/`, so the checked-in fixture stays pristine.
    let dir = scratch();
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    )?;

    // Before any build there is no generation of record: the command
    // refuses and points at the build that would create one.
    println!("--- why before any build (refusal) ---");
    if let Err(error) = why::run_at(&dir, None) {
        println!("error: {error}");
    }

    // The cold build records generation one — every unit's read-list.
    println!("--- cold build (records generation one) ---");
    print!("{}", build::run_at(&dir)?);

    // A behaviour edit: exactly the edited unit reruns, its dependency is
    // reused, and generation two lands beside the first.
    let libb_src = dir.join("libb/src/lib.rs");
    std::fs::write(
        &libb_src,
        "pub fn doubled() -> i32 {\n    liba::anchor() * 3\n}\n",
    )?;
    println!("--- edited {}, built again ---", libb_src.display());
    print!("{}", build::run_at(&dir)?);

    // The explanation: the diff of the two recorded generations, group by
    // group, with the specific input digests that moved.
    println!("--- why (text report) ---");
    print!("{}", why::run_at(&dir, None)?);

    // The §2.1 contract's `--json` half: the same recorded diff as one
    // schema'd object, scoped to a single package.
    println!("--- why libb --json (one schema'd object) ---");
    print!("{}", why::run_json_at(&dir, Some("libb"))?);

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// The scratch workspace this demo builds over, unique per process.
fn scratch() -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-demo-why-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Copy `from` (the checked-in fixture) into `to`, directories recursive.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}
