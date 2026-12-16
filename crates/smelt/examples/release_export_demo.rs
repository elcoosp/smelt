//! `smelt build --release` demo: the §5 W22 release export lifecycle over
//! one fixture — build at the release profile, export the §2.5.6 release
//! image (compact layout, deterministic content UUID, one-`pwritev`-pass
//! cold write), then reopen the exported artifact and execute it.
//!
//! The demo copies the CORPUS-2 fixture into a scratch tree, runs the
//! real lifecycle (`smelt::release::release_at` — the real worker pool,
//! the real plugin emit at the release tier), prints the report, reads
//! the exported artifact's bytes back, and executes them through
//! [`smelt::release::execute_artifact`] — the artifact is the only code
//! source, so the printed 17 and 34 come from the file the cold export
//! wrote. The fixture's machine code executes where it runs (x86-64
//! words on x86-64 hosts, `AArch64` words on Apple Silicon); elsewhere
//! the answers are reported honestly as unexecuted:
//!
//! ```sh
//! cargo run -p smelt --example release_export_demo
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

use std::path::Path;

use smelt::release;
use smelt_cas::Release;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The scratch fixture: the workspace's own CORPUS-2 (liba ← libb).
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-release-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_tree(Path::new("crates/smelt/fixtures/two_crate"), &dir);

    // The real lifecycle: build at the release profile, export cold.
    // The demo drives the same entry the CLI's `smelt build --release`
    // dispatches to, so the report is the command's report.
    let report = release::run_at(&dir)?;
    print!("{report}");

    // The artifact's execution half: reopen the exported file and run it.
    let artifact = report
        .lines()
        .find_map(|line| line.strip_prefix("artifact: "))
        .ok_or("the report names no artifact")?;
    let path = std::path::PathBuf::from(artifact);
    let bytes = std::fs::read(&path)?;
    let image = Release::from_bytes(&bytes)?;
    println!(
        "reopened: {} ingots, uuid {}",
        image.ingot_count(),
        image.uuid()
    );
    let answers = release::execute_artifact(&path)?;
    for answer in &answers {
        println!(
            "  symbol {} -> {}",
            answer.symbol,
            answer
                .answer
                .map_or("not executed on this host".to_owned(), |value| value
                    .to_string())
        );
    }

    // The §5 W23 incremental half: one body edits, the previous release
    // is cloned and only the changed pages are written; the renamed
    // artifact executes the edited body.
    let liba = dir.join("liba/src/lib.rs");
    let source = std::fs::read_to_string(&liba)?;
    std::fs::write(&liba, source.replace("17", "19"))?;
    println!("--- after a 1-line edit to liba ---");
    let report = release::run_at(&dir)?;
    print!("{report}");
    let answers = release::execute_artifact(&path)?;
    for answer in &answers {
        println!(
            "  symbol {} -> {}",
            answer.symbol,
            answer
                .answer
                .map_or("not executed on this host".to_owned(), |value| value
                    .to_string())
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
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
