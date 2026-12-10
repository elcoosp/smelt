//! `smelt watch` demo: the §5 W30 speculate-on-save lifecycle over a real
//! CORPUS-2 variant.
//!
//! The demo drives the real command edge (`smelt::watch::WatchSession`)
//! through the §1.4 `smelt watch` cycle:
//!
//! 1. the cold start: the build lifecycle answers once — the watcher's
//!    hot set and the cached path→crate table derive from its answer;
//! 2. the save of libb's body: the watcher delivers it, the generation
//!    bumps, and the front-end session starts on a real idle
//!    `smelt-driver worker` (§1.4 2b) — an arriving command now computes
//!    its own front-end (§1.4 2b's honest path);
//! 3. the settle: the session finishes off the command path and its
//!    record commits under the cas core's `speculation_key`;
//! 4. the arrival: the command's front-end is already done — the record
//!    serves warm (§1.4 2c);
//! 5. two saves in a row: the newer save cancels the in-flight session —
//!    its record never stages, the §1.4 3 CAS txn abort (INV-05) — and
//!    only the fresh session's record commits;
//! 6. the whole loop's op log replays clean through the §3.7 oracle.
//!
//! ```sh
//! cargo run -p smelt --example watch_demo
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
use std::time::Duration;

use smelt::watch::WatchSession;
use smelt_cas::{Store, speculation_key};

/// The watcher's poll timeout and the idle session's settle budget.
const POLL: Duration = Duration::from_secs(5);
const SETTLE: Duration = Duration::from_secs(120);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-watch-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, &dir);

    println!("=== 1. the cold start: the build lifecycle answers once ===");
    let mut session = WatchSession::start_at(&dir)?;
    print!("{}", session.render());

    println!("\n=== 2. the save: generation++, F maps to libb, the idle worker speculates ===");
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 21\n}\n",
    )?;
    let cycle = session
        .poll_and_speculate(POLL)?
        .expect("the watcher delivered the save");
    println!(
        "changed: {}  package: {}  generation: {}  cancelled: {}",
        cycle.changed[0].display(),
        cycle.package.as_deref().unwrap_or("?"),
        cycle.generation,
        cycle.cancelled
    );
    println!("an arriving command now computes its own front-end (§1.4 2b):");
    let serve = session.build_arrives()?;
    println!(
        "  warm hits {} / cold front-ends {}",
        serve.warm_hits, serve.cold_frontends
    );

    println!("\n=== 3. the settle: the session finishes off-path, its record commits ===");
    for turn in session.settle(SETTLE)? {
        println!(
            "  {}: gen {} completed={} source reads={}",
            turn.package, turn.generation, turn.completed, turn.reads_sources
        );
    }

    println!("\n=== 4. the arrival: the front-end is already done (§1.4 2c) ===");
    let serve = session.build_arrives()?;
    println!(
        "  warm hits {} / cold front-ends {} — served at generation {:?}",
        serve.warm_hits,
        serve.cold_frontends,
        serve.speculated_generation("libb")
    );

    println!("\n=== 4b. the arriving build: the reuse gate serves the record warm ===");
    print!("{}", arrival_report(&dir)?);

    println!("\n=== 5. two saves in a row: the newer save cancels the in-flight session ===");
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 3\n}\n",
    )?;
    let first = session
        .poll_and_speculate(POLL)?
        .expect("the save delivers");
    fs::write(
        dir.join("libb/src/lib.rs"),
        "pub fn doubled() -> i32 {\n    liba::anchor() * 4\n}\n",
    )?;
    let second = session
        .poll_and_speculate(POLL)?
        .expect("the second save delivers");
    println!(
        "  gen {} then gen {}: {} cancellation — the superseded session's record never stages",
        first.generation, second.generation, second.cancelled
    );
    session.settle(SETTLE)?;
    let libb = session.crate_index("libb")?;
    let store = smelt_cas::FileStore::open(&smelt::watch::records_store_path(&dir))?;
    println!(
        "  gen {} record present: {} — gen {} record present: {} (INV-05)",
        first.generation,
        store
            .get(&speculation_key(libb, first.generation))?
            .is_some(),
        second.generation,
        store
            .get(&speculation_key(libb, second.generation))?
            .is_some()
    );

    println!("\n=== 6. the loop's own ops replay clean through the §3.7 oracle ===");
    let replay = session.oracle_replay();
    println!(
        "violations: {:?}  warm hits: {}  cold front-ends: {}  cancelled: {}",
        replay.violations, replay.warm_hits, replay.cold_frontends, replay.cancelled
    );

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// The arriving command's own FE scheduling (§1.4 2c): the two-phase
/// scheduler's reuse gate probes the head pointer, vouches the record's
/// evidence against the build's current inputs, and adopts the speculated
/// `.rmeta` without dispatching a worker — rendered as the trace's FE
/// lines plus the follow-up build's no-op answer.
fn arrival_report(dir: &Path) -> Result<String, Box<dyn std::error::Error>> {
    use std::fmt::Write as _;

    let report = smelt::run::drive_build(dir)?;
    let mut text = String::new();
    for run in &report.trace.runs {
        if run.phase == smelt_cas::Phase::Fe {
            let _ = writeln!(
                text,
                "  FE {}::{}: dispatched={} reused={} speculated={}",
                run.package,
                run.name,
                run.dispatched,
                run.reused(),
                run.speculated
            );
        }
    }
    let _ = writeln!(
        text,
        "  audit violations: {:?} — the follow-up build is the no-op path: {}",
        report.trace.audit().violations,
        smelt::run::drive_build(dir)?.already_built
    );
    Ok(text)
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
