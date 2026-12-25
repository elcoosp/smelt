//! The W46 covered-unit gate's decision bench (§5 Phase P9): the plan's
//! warm-edit order is the §4.1 breakdown — the FE session's red-green
//! reuse prices the re-typeck at ~350 µs over a loaded dep-graph, and the
//! covered-unit stock-session elimination removes the §2.4.5 CG
//! re-invocation from the covered cycle entirely. This bench rides the
//! REAL resident session (`BuildSession`, the W45 warm path) over a
//! covered two-crate fixture and records, per INV-12, the phase walls the
//! three cycles cost: the cold covered cycle (the FE attempts + the gate's
//! image link), the warm no-op (the reuse gate's own cost), and the
//! edited warm cycle (the FE session wall against the loaded dep-graph —
//! the §8 decode floor, R4's ~700 µs `CStore` decode, the honest residual
//! inside stock rustc). The reuse gate reads the deterministic evidence
//! counts (edited bodies derived vs cold); the wall rows print as
//! dev-class context (W72).
//!
//! Run with `cargo bench -p smelt-driver --bench covered_unit` or
//! `cargo test --benches`. Development-class numbers gate nothing
//! (INV-12/R6); the REF-MAC measurement is a separate lane.

// The load-bearing `extern crate` block (see `crates/smelt/src/main.rs`).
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

use smelt_cas::Phase;
use smelt_driver::{BuildReport, BuildRequest, BuildSession};

/// The bodies the fixture's `liba` carries: enough that a full re-typeck
/// is measurably more FE window than the red-green reuse of one edited
/// body against a loaded dep-graph.
const LEAF_BODIES: usize = 96;

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-covered-bench-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn write_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("liba/src")).expect("liba creates");
    fs::create_dir_all(dir.join("libb/src")).expect("libb creates");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"liba\", \"libb\"]\nresolver = \"2\"\n",
    )
    .expect("the workspace manifest writes");
    fs::write(
        dir.join("Cargo.lock"),
        "# gen\nversion = 4\n\n[[package]]\nname = \"liba\"\nversion = \"0.1.0\"\n\n\
         [[package]]\nname = \"libb\"\nversion = \"0.1.0\"\ndependencies = [\n \"liba\",\n]\n",
    )
    .expect("the lock writes");
    fs::write(
        dir.join("liba/Cargo.toml"),
        "[package]\nname = \"liba\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("the liba manifest writes");
    fs::write(
        dir.join("libb/Cargo.toml"),
        "[package]\nname = \"libb\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nliba = { path = \"../liba\" }\n",
    )
    .expect("the libb manifest writes");
    let mut liba = String::new();
    for index in 0..LEAF_BODIES {
        // `write!` over the same buffer (the pedantic gate refuses a
        // `format!` freshly allocated only to be pushed onto a `String`).
        std::fmt::Write::write_fmt(
            &mut liba,
            format_args!("pub fn leaf_{index}() -> u32 {{\n    {index}\n}}\n\n"),
        )
        .expect("the leaf body formats");
    }
    liba.push_str("pub fn anchor() -> i32 {\n    17\n}\n");
    fs::write(dir.join("liba/src/lib.rs"), liba).expect("the liba source writes");
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 2\n}\n",
    )
    .expect("the libb source writes");
}

fn request(dir: &Path, plugin: &Path) -> BuildRequest {
    let driver = std::env::var("CARGO_BIN_EXE_smelt-driver").map_or_else(
        |_| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| {
                    exe.parent()
                        .and_then(|examples| examples.parent().map(Path::to_path_buf))
                })
                .map(|parent| parent.join("smelt-driver"))
                .expect("the driver binary sits beside the benches dir")
        },
        PathBuf::from,
    );
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(driver),
        plugin: Some(plugin.to_path_buf()),
        flags: vec!["-Cdebug-assertions=no".to_owned()],
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// The unit's FE window (dispatch → committed metadata).
fn fe_window_us(report: &BuildReport, unit_name: &str) -> u64 {
    let run = report
        .trace
        .runs
        .iter()
        .find(|run| run.phase == Phase::Fe && run.dispatched && run.name == unit_name)
        .expect("the cycle dispatched the unit's FE attempt");
    run.commit_us.saturating_sub(run.start_us)
}

/// The unit's OWN session wall (the worker-reported `compiler_entrypoint`
/// call): the row that isolates the red-green signal from the pool
/// pickup/pipe/respawn terms the dispatch→commit window carries. Both
/// wall rows print as dev-class context; W72's gate is the deterministic
/// evidence-count row (the wall ordering alternated on the runners).
fn fe_session_wall_us(report: &BuildReport, unit_name: &str) -> u64 {
    let run = report
        .trace
        .runs
        .iter()
        .find(|run| run.phase == Phase::Fe && run.dispatched && run.name == unit_name)
        .expect("the cycle dispatched the unit's FE attempt");
    run.session_wall_us
        .expect("the dispatched FE node reports its own session wall")
}

fn plugin_dylib() -> PathBuf {
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug");
    let plugin = target.join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let root = target.parent().expect("target has a parent");
    let built =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["build", "-p", "smelt-codegen"])
            .current_dir(root)
            .status()
            .expect("the plugin builds");
    assert!(built.success(), "the plugin dylib builds");
    plugin
}

/// The median of one arm's samples: the wall rows print beside the gate as
/// dev-class context (INV-12/R6). W72: the wall ordering gated this bench
/// and alternated on the runners — 23 484 vs 23 392 µs dispatch→commit on
/// Linux, and on a loaded host the session-wall medians flipped too
/// (edited 48 545 vs cold 41 580 µs). The gate is the deterministic
/// evidence-count row (edited arm derives only the edited bodies and
/// retains the rest); the walls never gate.
fn median_of(mut samples: [u64; 3]) -> u64 {
    samples.sort_unstable();
    samples[1]
}

/// One breakdown row's value (a count row rides the `us` slot, the W50
/// session-clock convention; `0` when no session reported the row).
fn row_us(report: &BuildReport, name: &str) -> u64 {
    report
        .phases
        .iter()
        .find(|row| row.phase == name)
        .map_or(0, |row| row.us)
}

/// The W72 structural gate: the edited arm derives only the edited bodies
/// and retains the rest, with full coverage preserved. Returns the four
/// counts so the caller keeps them in its INV-12 print.
fn reuse_counts(cold: &BuildReport, edited: &BuildReport) -> (u64, u64, u64, u64) {
    let counts = (
        row_us(cold, "evidence_derived"),
        row_us(cold, "evidence_retained"),
        row_us(edited, "evidence_derived"),
        row_us(edited, "evidence_retained"),
    );
    let (cold_derived, cold_retained, edited_derived, edited_retained) = counts;
    assert!(
        edited_derived < cold_derived && edited_retained > cold_retained,
        "the edited arm re-derives only the edited bodies and retains the rest \
         (cold derived {cold_derived} / retained {cold_retained}; edited derived \
         {edited_derived} / retained {edited_retained})"
    );
    assert_eq!(
        edited_derived + edited_retained,
        cold_derived + cold_retained,
        "full coverage preserved: edited derived {edited_derived} + retained \
         {edited_retained} equals the cold total"
    );
    counts
}

/// Move the anchor body's constant one step (the one-body edit).
fn edit_anchor(root: &Path) {
    let path = root.join("liba/src/lib.rs");
    let source = fs::read_to_string(&path).expect("the liba source reads");
    let marker = "pub fn anchor() -> i32 {\n    ";
    let start = source.find(marker).expect("the anchor body's shape holds") + marker.len();
    let digits = source[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    let current: u64 = digits.parse().expect("the anchor constant parses");
    let from = format!("{marker}{digits}\n}}");
    let replacement = format!("{marker}{next}\n}}", next = current + 1);
    fs::write(&path, source.replacen(&from, &replacement, 1)).expect("the edit writes");
}

fn main() {
    let plugin = plugin_dylib();
    let dir = scratch("covered");
    write_fixture(&dir);
    let commit = option_env!("SMELT_GIT_COMMIT").unwrap_or("local (uncommitted)");
    let inv12 = format!(
        "commit {commit} | runner class dev (2-core linux-x86_64 sandbox) | fixture \
         two-crate, {LEAF_BODIES}+1 bodies | command cargo bench -p smelt-driver --bench \
         covered_unit | plan target: the §4.1 ~1.75 ms order, the §8 decode floor the \
         honest residual — dev-class numbers gate nothing (INV-12/R6)"
    );

    let mut session =
        BuildSession::begin(&request(&dir, &plugin)).expect("the resident session opens");

    // Cycle 1 — the cold covered cycle: the FE attempts + the gate's
    // image link; the CG re-invocation is absent for both units.
    let started = Instant::now();
    let cold = session
        .build(&request(&dir, &plugin))
        .expect("the cold cycle");
    let cold_wall = started.elapsed();
    let cg_dispatched = cold
        .trace
        .runs
        .iter()
        .filter(|run| run.phase == Phase::Cg && run.dispatched)
        .count();
    assert_eq!(
        cg_dispatched, 0,
        "the covered gate closed the cycle without a stock CG session"
    );
    println!(
        "W46 covered bench — cold covered cycle: wall {cold_wall:?}, zero stock CG \
         sessions | {inv12}"
    );

    // Cycle 2 — the warm no-op: the reuse gate's own cost.
    let started = Instant::now();
    let warm = session
        .build(&request(&dir, &plugin))
        .expect("the warm cycle");
    let warm_wall = started.elapsed();
    assert!(
        warm.already_built || warm.units.iter().all(|unit| !unit.rebuilt),
        "the covered closure no-ops warm"
    );
    println!(
        "W46 covered bench — warm no-op cycle: wall {warm_wall:?} (the reuse gate's own \
         cost) | {inv12}"
    );

    // Cycle 3 — the edited warm cycle: the red-green reuse against the
    // loaded dep-graph. BOTH arms sample three times and each sample rides
    // its OWN lineage (a fresh root: cold cycle [the cold sample] → edit →
    // edited cycle [the reuse sample]) — the W46 acceptance's shape.
    // Successive edits on ONE session accumulate the incremental state
    // (each cycle re-saves a grown query cache the next loads), so a
    // lineage-per-sample arm is the honest measurement. The gate is the
    // deterministic evidence-count row (W72 — the dispatch→commit window's
    // medians measured 23 484 vs 23 392 µs on a Linux runner and the
    // session-wall medians flipped on a loaded host: edited 48 545 vs cold
    // 41 580 µs): the edited arm derives only the edited bodies and retains
    // the rest with full coverage held. The wall rows print as context.
    let mut cold_samples = [0_u64; 3];
    let mut edited_samples = [0_u64; 3];
    for (index, (cold, edited)) in cold_samples
        .iter_mut()
        .zip(edited_samples.iter_mut())
        .enumerate()
    {
        let root = scratch(&format!("arm-{index}"));
        write_fixture(&root);
        let mut lineage =
            BuildSession::begin(&request(&root, &plugin)).expect("the sample's session opens");
        let cold_cycle = lineage
            .build(&request(&root, &plugin))
            .expect("the sample's cold cycle");
        *cold = fe_session_wall_us(&cold_cycle, "liba");
        let cold_window = fe_window_us(&cold_cycle, "liba");
        println!(
            "W46 covered bench — cold arm sample {index}: liba session wall {cold} µs \
             (window {cold_window} µs; the full re-typeck arm) | {inv12}"
        );
        edit_anchor(&root);
        let edited_cycle = lineage
            .build(&request(&root, &plugin))
            .expect("the sample's edited cycle");
        *edited = fe_session_wall_us(&edited_cycle, "liba");
        let edited_window = fe_window_us(&edited_cycle, "liba");
        let (cold_derived, cold_retained, edited_derived, edited_retained) =
            reuse_counts(&cold_cycle, &edited_cycle);
        println!(
            "W46 covered bench — edited arm sample {index}: liba session wall {edited} µs \
             (window {edited_window} µs; the red-green reuse; derived {edited_derived} / \
             retained {edited_retained} bodies vs the cold arm's {cold_derived} / \
             {cold_retained}) | {inv12}"
        );
        lineage.shutdown().expect("the sample's session shuts down");
        let _ = fs::remove_dir_all(&root);
    }
    let (cold_wall, edited_wall) = (median_of(cold_samples), median_of(edited_samples));
    println!(
        "W46 covered bench — edited warm cycle: liba session-wall median {edited_wall} µs \
         vs the cold arm's median {cold_wall} µs (the red-green reuse — dev-class \
         context, gates nothing) | {inv12}"
    );

    session.shutdown().expect("the session shuts down");
    let _ = fs::remove_dir_all(&dir);
}
