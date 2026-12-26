//! `smelt build` command demo: the §1.4 build lifecycle, slice 1.
//!
//! > "1. coordinator: read generation certificate; if cert==last_answer and
//! >    no watcher delta → 'already built', print path, exit (~0.2 ms).
//! >  2. Ingest crate graph: parse `Cargo.lock` + workspace manifests by
//! >    CONTENT (never run cargo) …
//! >  3. Schedule FE/CG (§2.3.6) across the pool …"
//!
//! The engine is `smelt_driver::run_build`; this example walks the command
//! layer around it (`smelt::build::run_at` / `run_json_at`) over a scratch
//! copy of the CORPUS-2 fixture through real worker processes: the cold
//! build rebuilds both units, the second build answers `already built`
//! without spawning a worker, and a source edit reruns exactly the edited
//! unit while its dependency is reused. The release lifecycle's build +
//! export walk is `release_export_demo`; this demo pins the dev slice the
//! row-M2 gate names:
//!
//! > "`smelt build` compiles a 2-crate fixture through real workers."
//!
//! ```sh
//! cargo run -p smelt --example build_command_demo [--json]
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
use smelt::cli::{self, Command};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Mirror the binary's argv (`smelt build [--release] [--json]`): the
    // example inserts the command name ahead of whatever the user passed,
    // then parses. A `--release` request is honored by pointing at the
    // release demo — this walk pins the dev slice.
    let mut argv: Vec<std::ffi::OsString> = Vec::new();
    argv.push(std::env::args_os().next().unwrap_or_default());
    argv.push(std::ffi::OsString::from("build"));
    argv.extend(std::env::args_os().skip(1));
    let (release, json, _no_plugin) = match cli::parse(&argv) {
        Ok(Command::Build {
            release,
            json,
            no_plugin,
            timings: _,
        }) => (release, json, no_plugin),
        Ok(_) | Err(cli::ParseError::NoCommand) => (false, false, false),
        Err(error) => {
            eprintln!("error: {error}");
            return Ok(());
        }
    };
    if release {
        println!("# --release walks the W22/W23 lifecycle: see release_export_demo");
        println!("# this demo pins the dev slice (the row-M2 gate)\n");
    }

    // The scratch fixture: the workspace's own CORPUS-2 (liba ← libb).
    // Builds write `target/`, so the checked-in fixture stays pristine.
    let dir = scratch();
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    )?;

    // §1.4 step 1–4, cold: both units go through real worker processes and
    // the report says `rebuilt` with the committed generation.
    println!("--- cold build ---");
    print!("{}", build::run_at(&dir)?);
    if json {
        // The §2.1 contract's `--json` half: the same lifecycle answered as
        // one schema'd object (`schema/cli.v1.json`).
        println!("--- the same answer as the --json object ---");
        print!("{}", build::run_json_at(&dir)?);
    }

    // The no-op path: the stored generation's reads still explain the
    // inputs, so no worker is spawned and the answer is `already built`.
    println!("--- second build (no-op) ---");
    print!("{}", build::run_at(&dir)?);

    // A behaviour edit: the next build reruns exactly the edited unit and
    // reuses its dependency (the explain-driven invalidation).
    let libb_src = dir.join("libb/src/lib.rs");
    std::fs::write(
        &libb_src,
        "pub fn doubled() -> i32 {\n    liba::anchor() * 3\n}\n",
    )?;
    println!("--- edited {}, built again ---", libb_src.display());
    print!("{}", build::run_at(&dir)?);

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// The scratch workspace this demo builds over, unique per process.
fn scratch() -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-demo-build-{}", std::process::id()));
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
