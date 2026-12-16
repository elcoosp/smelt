//! `smelt run` bin-targets demo (§5 Phase P8, W37): the real-binary cold
//! execution path.
//!
//! > "W37 · Bin targets + `smelt build` plugin default · L · smelt +
//! >  smelt-driver: ingest/compile bin units through the stock path;
//! >  `smelt run` executes the real binary cold …"
//!
//! The example writes the four-member bin fixture (a lib dep, a
//! `src/main.rs` autobin, a `[[bin]] path` override, and a
//! `src/bin/<name>.rs` default) into a scratch checkout, drives
//! `smelt build`'s lifecycle through it (`smelt::build::run_at` — the
//! plugin default applies, and the report records the decision), then
//! drives `smelt run` (`smelt::run::run_at`): the workspace's bin units
//! exist, so the run spawns each real executable as a child process and
//! reports the child's stdout and observed exit status. The image/GOT
//! hot-reload path stays the lib fixture's business (`run_demo` walks it);
//! bin hot-patch is a named W37 boundary, not faked here.
//!
//! ```sh
//! cargo run -p smelt --example bin_targets_demo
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

use smelt::build;
use smelt::run;

fn scratch() -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-bin-targets-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the four-member fixture: the shapes the W37 order names.
fn write_fixture(dir: &Path) {
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"corelib\", \"app\", \"tooled\", \"binned\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    for (name, files) in [
        (
            "corelib",
            vec![("src/lib.rs", "pub fn value() -> u32 { 42 }\n")],
        ),
        (
            "app",
            vec![
                (
                    "src/lib.rs",
                    "pub fn doubled() -> u32 { corelib::value() * 2 }\n",
                ),
                (
                    "src/main.rs",
                    "fn main() {\n    println!(\"app-bin ready: {}\", app::doubled());\n    std::process::exit(7);\n}\n",
                ),
            ],
        ),
        (
            "tooled",
            vec![
                ("src/lib.rs", "pub fn base() -> u32 { 5 }\n"),
                (
                    "tool/main.rs",
                    "fn main() { println!(\"tooled-bin ready: {}\", tooled::base()); }\n",
                ),
            ],
        ),
        (
            "binned",
            vec![
                (
                    "src/lib.rs",
                    "pub fn tag() -> &'static str { \"binned\" }\n",
                ),
                (
                    "src/bin/helper.rs",
                    "fn main() { println!(\"helper-bin ready\"); }\n",
                ),
            ],
        ),
    ] {
        let package = dir.join(name);
        for (relative, source) in files {
            let path = package.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, source).unwrap();
        }
    }
    fs::write(
        dir.join("corelib/Cargo.toml"),
        "[package]\nname = \"corelib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ncorelib = { path = \"../corelib\" }\n",
    )
    .unwrap();
    fs::write(
        dir.join("tooled/Cargo.toml"),
        "[package]\nname = \"tooled\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"tooled-bin\"\npath = \"tool/main.rs\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("binned/Cargo.toml"),
        "[package]\nname = \"binned\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"helper\"\n",
    )
    .unwrap();
    let status =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(dir)
            .status()
            .expect("cargo resolves the fixture lockfile");
    assert!(status.success(), "the fixture lockfile resolves offline");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = scratch();
    write_fixture(&dir);

    // `smelt build` — the plugin default applies; the report's `plugin:`
    // line records the decision honestly (attempted / disabled / stock
    // fallback), never silently.
    let report = build::run_at(&dir)?;
    println!("=== smelt build (the plugin default applies) ===\n{report}");

    // `smelt run` — the workspace scheduled bin units, so the run spawns
    // each real executable cold: the child's stdout and exit status ride
    // the report (`app` exits 7; the report carries the observed status).
    let report = run::run_at(&dir)?;
    println!("=== smelt run (the real binaries, cold) ===\n{report}");

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}
