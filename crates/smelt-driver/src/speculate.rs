//! The idle-worker FE session (§1.4 2b, W30): the real speculation edge.
//!
//! §1.4 `smelt watch` of `docs/ARCHITECTURE.md`, step 2b (W30's
//! deliverable "idle-worker speculation of the edited item"):
//!
//! > "b. SPECULATE: re-outline + re-parse + re-typeck + MIR-lower the
//! >    edited item of C on an idle worker, OFF the command's path."
//!
//! [`speculate_unit`] runs exactly that session: the edited package's lib
//! unit compiles on a dedicated one-slot [`Pool`] — one real
//! `smelt-driver worker` process — through a real rustc front-end attempt
//! (`--emit=metadata`: the four stages the plan names are front-end
//! stages, and the emit stops at the metadata boundary, before any
//! backend runs). The job rides the same wire as the build's own
//! attempts (§2.3.1: sources materialized from the shared arena's
//! records, never read from disk — §2.3.3), so the session's VFS records
//! the real source reads (INV-01), returned in the
//! [`SpeculationOutcome`]. The sans-IO contract those facts serve — the
//! warm hand-off to an arriving build, the cancel — lives in
//! `smelt_cas::speculate`; this module is its idle worker.
//!
//! Two decisions keep the session honest:
//!
//! * **Stock FE, no plugin.** The front-end is backend-independent
//!   (outline → parse → typeck → MIR-lower all precede codegen), so the
//!   attempt runs the §2.4.5 stock path — `plugin: None`, the same
//!   session shape a fallback re-invocation runs. A plugin attempt's
//!   `Fallback` reply carries no read-list, and speculation needs the
//!   reads; the stock attempt always reports them on success.
//! * **A private incremental subdir.** The session compiles with
//!   `-Cincremental` under `incremental_root(root)/speculate`, never the
//!   build's own store — a build arriving mid-speculation (§1.4 2b: it
//!   does not wait) must not contend for one session directory.
//!
//! The speculated unit's dependencies bind their real rlib paths from the
//! answer of record (the watch lifecycle cold-starts with a build, so a
//! dependency the save did not touch holds its current artifact). A
//! missing dependency artifact is an error, never a guessed compile.

use std::path::PathBuf;
use std::time::Duration;

use smelt_cas::{Profile, ReadList, Store};

use crate::pool::{
    BuildRequest, DriverError, Pool, driver_binary, incremental_root, ingest_fixture,
    ingest_sources, open_arena, rustc_args, schedule,
};
use crate::proto::{Job, Outcome};

/// How long one idle-worker FE session may run before the speculation
/// reports a stall. A rustc front-end over a fixture unit finishes well
/// inside it; a hung session is reported, never waited on forever.
const SPECULATION_BUDGET: Duration = Duration::from_secs(120);

/// One idle-worker front-end session's answer: the unit it speculated,
/// the outputs the session emitted, and the reads its VFS recorded (the
/// INV-01 read-list a warm hand-off can vouch for).
#[derive(Clone, Debug)]
pub struct SpeculationOutcome {
    /// The package the edited item belongs to.
    pub package: String,
    /// The lib target name (the unit's crate name).
    pub name: String,
    /// The paths the session emitted — the standalone `.rmeta` the
    /// `--emit=metadata` attempt writes.
    pub outputs: Vec<PathBuf>,
    /// The source reads the session's VFS recorded (§2.3.3: every served
    /// read lands under the `source` group).
    pub reads: ReadList,
}

/// Speculate the front-end of `package`'s lib unit on one idle worker
/// (§1.4 2b). The unit compiles from its current sources — the bytes the
/// save left — with the request's profile and extra flags folding into
/// the attempt exactly as a build's would (§2.1: features fold into unit
/// identity).
///
/// # Errors
///
/// Returns [`DriverError::Ingest`] when the fixture does not parse or
/// names no lib unit for `package`, [`DriverError::Io`] when a
/// dependency's artifact of record is missing or storage fails, and
/// [`DriverError::Worker`] when the session fails.
pub fn speculate_unit(
    request: &BuildRequest,
    package: &str,
) -> Result<SpeculationOutcome, DriverError> {
    let graph = ingest_fixture(&request.root)?;
    let lib_units = schedule(&graph, request.profile);
    let position = lib_units
        .iter()
        .position(|&index| graph.units()[index].package == package)
        .ok_or_else(|| {
            DriverError::Ingest(format!("no lib unit speculates for package `{package}`"))
        })?;
    let index = lib_units[position];
    let unit = &graph.units()[index];

    // The sources ride the shared arena (§1.4 build step 2): the save's
    // current bytes are hashed in, the compile's inputs are the records,
    // never the checkout's disk paths (§2.3.3).
    let smelt_dir = request.root.join("target/smelt");
    let arena_path = smelt_dir.join("arena.cas");
    let out_dir = smelt_dir.join(match request.profile {
        Profile::Dev => "out",
        Profile::Release => "out-release",
    });
    let mut arena = open_arena(&arena_path)?;
    let unit_sources = ingest_sources(&mut arena, &request.root, &graph, &[index])?;
    arena.commit()?;
    arena.flush()?;

    // The dependency edges bind the artifacts of record: the watch
    // lifecycle cold-starts with a build, so every dependency the save
    // did not touch holds its current rlib in the out dir. A missing one
    // is an error — the speculation never guesses a compile.
    let mut dep_pairs = Vec::new();
    for &dep in &unit.deps {
        let dep_unit = &graph.units()[dep];
        let rlib = out_dir.join(format!("lib{}.rlib", dep_unit.name));
        if !rlib.is_file() {
            return Err(DriverError::Io(format!(
                "the dependency {}'s artifact of record is missing: {} — run a \
                 build before speculating this unit",
                dep_unit.name,
                rlib.display()
            )));
        }
        dep_pairs.push((dep_unit.name.clone(), rlib));
    }

    let rmeta = out_dir.join(format!("lib{}.rmeta", unit.name));
    let mut args = rustc_args(unit, &dep_pairs, &out_dir, "metadata");
    args.extend(request.flags.iter().cloned());
    let job = Job {
        args,
        sources: unit_sources[&index]
            .iter()
            .map(|(path, key)| (path.clone(), *key))
            .collect(),
        outputs: vec![rmeta],
        plugin: None,
    };

    // One idle slot (§1.4 2b: "on an idle worker, OFF the command's
    // path"), with the session's private incremental store (D-07's RAM
    // directory rule — never the build's own).
    let driver = request.driver.clone().unwrap_or_else(driver_binary);
    let incremental = incremental_root(&request.root).join("speculate");
    let mut pool = Pool::new(&driver, &arena_path, &incremental, 1);
    pool.send(0, &job)?;
    let outcome = match pool.poll(SPECULATION_BUDGET) {
        Some((_, Ok(outcome))) => outcome,
        Some((_, Err(error))) => {
            let message = format!("the idle worker's session died: {error}");
            let _ = pool.shutdown();
            return Err(DriverError::Worker(message));
        }
        None => {
            let message = format!(
                "the idle worker's session stalled past its budget on {}",
                unit.name
            );
            let _ = pool.shutdown();
            return Err(DriverError::Worker(message));
        }
    };
    pool.shutdown()?;
    match outcome {
        Outcome::Ok(report) => Ok(SpeculationOutcome {
            package: unit.package.clone(),
            name: unit.name.clone(),
            outputs: report.outputs,
            reads: report.reads,
        }),
        Outcome::Err(message) => Err(DriverError::Worker(format!(
            "the speculated front-end of {} failed: {message}",
            unit.name
        ))),
        Outcome::Fallback(reason) => Err(DriverError::Worker(format!(
            "the speculated front-end of {} recorded a fallback: {reason}",
            unit.name
        ))),
    }
}
