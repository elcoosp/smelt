//! The W37 bin-slice bench: the build engine's bin-unit rows (§5 Phase P8,
//! W37 — "ingest/compile bin units through the stock path"). The compile
//! wall is the workers' business; this bench records the rows the plan's
//! INV-12 convention asks every measured number to carry — the cold
//! bin-workspace build (three bin shapes + a lib dep through real worker
//! processes), the warm no-op, and the single-edit rebuild's unit
//! granularity — against the same fixture shape the acceptance
//! (`tests/m8_bin_targets.rs` in the `smelt` crate) pins.
//!
//! Run with `cargo bench -p smelt-driver --bench bin_targets` or `cargo
//! test --benches`. Every number prints with the §4.3 INV-12 tuple
//! (commit, runner class, corpus, command); development-class numbers
//! gate nothing (INV-12/R6). The asserted part is the honest drive: the
//! cold build rebuilds every unit, the warm build is a no-op
//! (`already_built`), and the main.rs edit rebuilds exactly the bin unit.

// The load-bearing `extern crate` block (see `crates/smelt/src/main.rs`):
// this bench drives the driver's in-process decision layer over real
// worker processes.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use smelt_cas::TargetKind;
use smelt_driver::{BuildRequest, run_build};

/// The INV-12 tuple (§4.3): commit, runner class, corpus, command.
const TUPLE: &str = "commit 3baaf722871ae1d2950cc83a2cc82417ee0530a2 | runner linux-x86-64 \
     sandbox (2 vCPU, dev class — dev-class numbers gate nothing, INV-12) | corpus \
     the W37 bin fixture (4 members: a lib dep + an autobin + a [[bin]] path \
     override + a src/bin default) | command cargo bench -p smelt-driver --bench \
     bin_targets";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-bench-bins-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the four-member bin fixture (the `m8_bin_targets` shape) and
/// resolve its lockfile offline.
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
                    "fn main() { println!(\"app-bin ready: {}\", app::doubled()); }\n",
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
    std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("cargo resolves the fixture lockfile");
}

/// The stock driver copy (no plugin dylib beside it — the same
/// deterministic shape the acceptance rows drive).
fn stock_driver_copy(dir: &Path) -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-bench-bins-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    if !copy.is_file() {
        fs::copy(&exe, &copy).expect("the driver binary copies");
    }
    copy
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(stock_driver_copy(dir)),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

fn main() {
    println!("# W37 bin-slice build rows");
    println!("# INV-12 {TUPLE}\n");

    let dir = scratch("rows");
    write_fixture(&dir);

    // Cold: the whole slice — four libs and three bins — through real
    // workers; every bin emits its executable.
    let started = Instant::now();
    let cold = run_build(&request(&dir)).expect("the cold bin build succeeds");
    let cold_us = started.elapsed().as_micros();
    assert_eq!(cold.units.len(), 7, "the slice schedules 4 libs + 3 bins");
    assert!(cold.units.iter().all(|unit| unit.rebuilt));
    let bins = cold
        .units
        .iter()
        .filter(|unit| unit.kind == TargetKind::Bin)
        .count();
    assert_eq!(bins, 3, "three bin units, one per cargo bin shape");
    for unit in cold
        .units
        .iter()
        .filter(|unit| unit.kind == TargetKind::Bin)
    {
        assert!(
            unit.rlib.is_file(),
            "{}'s executable landed: {}",
            unit.name,
            unit.rlib.display()
        );
    }
    println!("cold bin-slice build: {cold_us} us wall (7 units, 3 bin shapes, real workers)");

    // Warm: the no-op — the decision layer answers without a worker.
    let started = Instant::now();
    let warm = run_build(&request(&dir)).expect("the warm bin build succeeds");
    let warm_us = started.elapsed().as_micros();
    assert!(warm.already_built, "the warm build is a no-op");
    assert!(warm.units.iter().all(|unit| !unit.rebuilt));
    println!("warm bin-slice no-op: {warm_us} us wall (already built, no worker)");

    // The main.rs edit: INV-04's granularity — exactly the bin unit.
    let main_source = dir.join("app/src/main.rs");
    let mut source = fs::read_to_string(&main_source).unwrap();
    source.push_str("// the bench's edit\n");
    fs::write(&main_source, source).unwrap();
    let started = Instant::now();
    let edited = run_build(&request(&dir)).expect("the rebuild after the edit succeeds");
    let edit_us = started.elapsed().as_micros();
    let rebuilt: Vec<&str> = edited
        .units
        .iter()
        .filter(|unit| unit.rebuilt)
        .map(|unit| unit.name.as_str())
        .collect();
    assert_eq!(
        rebuilt,
        vec!["app"],
        "editing main.rs rebuilds exactly the bin unit"
    );
    println!(
        "main.rs edit rebuild: {edit_us} us wall (rebuilt: {rebuilt:?} — INV-04's unit \
         granularity)"
    );

    let _ = fs::remove_dir_all(&dir);
}
