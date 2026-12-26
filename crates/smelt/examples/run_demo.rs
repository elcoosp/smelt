//! `smelt run` command demo: the §1.4 run lifecycle over one fixture —
//! the cold path (build → link → execute) and one hot-reload cycle
//! (edit → watch → rebuild → hot-patch → re-observe), without a restart.
//!
//! The demo copies the CORPUS-2 fixture into a scratch tree, starts a
//! [`smelt::RunSession`] over it (the real worker pool, the real plugin
//! emit, the real dual-map image), prints the executed answers, edits
//! `liba`'s body, drives one cycle through the session's loop, and prints
//! the answers the same image serves afterward — the child's GOT entries
//! never re-bind, which is the plan's "running child sees new code
//! without restart". The fixture's machine code executes where it runs
//! (x86-64 words on x86-64 hosts, `AArch64` words on Apple Silicon);
//! elsewhere the answers are reported honestly as unexecuted:
//!
//! ```sh
//! cargo run -p smelt --example run_demo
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
use std::time::Duration;

use smelt::RunSession;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The scratch fixture: the workspace's own CORPUS-2 (liba ← libb).
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-run-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    )?;

    // The cold path: build through the real worker pool, link the emitted
    // ingots into the dev image, execute through the GOT.
    let mut session = RunSession::start_at(&dir)?;
    println!("{}", session.render());

    // Edit a function body while running: a behaviour edit — the compile
    // key moves, the §2.5.6 stable symbol stays.
    let liba_src = dir.join("liba/src/lib.rs");
    std::fs::write(&liba_src, "pub fn anchor() -> i32 {\n    42\n}\n")?;
    println!("--- edited {} while running ---", liba_src.display());

    // One §1.4 cycle: the watcher reports the save, the driver re-runs the
    // units, the image re-links and hot-patches, the child re-observes.
    let Some(cycle) = session.poll_and_reload(Duration::from_secs(30))? else {
        println!("the watcher served no delta — nothing to reload");
        return Ok(());
    };
    println!("cycle steps: {:?}", cycle.steps);
    for reload in &cycle.reloads {
        println!("reload: {reload}");
    }
    println!("image-side steps: {} µs", cycle.image_steps_us);
    println!("{}", session.render());

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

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
