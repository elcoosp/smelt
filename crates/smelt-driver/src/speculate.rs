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
//! * **The build's own FE attempt.** The speculated front-end is the
//!   front-end a build would run (§1.4 2c: "its front-end is already
//!   done"): the plugin attempt the scheduler dispatches, with
//!   `--emit=link,metadata` so the standalone `.rmeta` carries what a
//!   dependent's plugin session consumes (the MIR the identity walk and
//!   codegen read — a stock metadata-only session's record lacks it,
//!   measured). A forge-covered unit's reply is the §2.4.5 fallback — the
//!   front-end and its metadata precede the backend's abort — and a
//!   fallback reply carries no read-list, so the record folds the job's
//!   source keys instead: the exact inputs the session was given to read.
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

use smelt_cas::{Key, Profile, ReadList, Store};

use crate::pool::{
    BuildRequest, DriverError, Pool, driver_binary, incremental_root, ingest_fixture,
    ingest_sources, open_arena, plugin_beside, rmeta_of, rustc_args, schedule,
};
use crate::proto::{Job, Outcome};

/// How long one idle-worker FE session may run before the speculation
/// reports a stall. A rustc front-end over a fixture unit finishes well
/// inside it; a hung session is reported, never waited on forever.
const SPECULATION_BUDGET: Duration = Duration::from_secs(120);

/// One idle-worker front-end session's answer: the unit it speculated, the
/// outputs the session emitted, the reads its VFS recorded (the INV-01
/// read-list a warm hand-off can vouch for), and the dependency metadata
/// keys it compiled against (the rest of the vouch's evidence).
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
    /// Each dependency's committed metadata key at session time, by crate
    /// name: the `.rmeta` beside the dep rlib the session bound, hashed
    /// where the fact lives (INV-01 — the record vouches what it ran on).
    pub dep_metadata: Vec<(String, Key)>,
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
    let mut fixture = ingest_fixture(&request.root)?;
    let lib_units = schedule(
        &fixture.graph,
        request.profile,
        fixture.root_package.as_deref(),
    );
    // Speculation is the FE attempt (§1.4 2b): a lib unit only. W37's bin
    // units are CG-only — nothing gates on a bin's metadata, so a bin never
    // speculates; the lib name filters the slice position.
    let position = lib_units
        .iter()
        .position(|&index| {
            let unit = &fixture.graph.units()[index];
            unit.package == package && unit.kind == smelt_cas::TargetKind::Lib
        })
        .ok_or_else(|| {
            DriverError::Ingest(format!("no lib unit speculates for package `{package}`"))
        })?;
    let index = lib_units[position];
    let unit = fixture.graph.units()[index].clone();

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
    let ingested = ingest_sources(&mut arena, &request.root, &mut fixture, &[index])?;
    arena.commit()?;
    arena.flush()?;

    // The dependency edges bind the artifacts of record: the watch
    // lifecycle cold-starts with a build, so every dependency the save
    // did not touch holds its current rlib in the out dir. A missing one
    // is an error — the speculation never guesses a compile.
    let mut dep_pairs = Vec::new();
    for &dep in &unit.deps {
        let dep_unit = &fixture.graph.units()[dep];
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

    // The attempt is the build's own FE shape (§2.4.1): the plugin attempt
    // the scheduler dispatches, `--emit=link,metadata` so the front-end's
    // standalone `.rmeta` lands where the phase boundary reads it — and
    // where a dependent's plugin session finds the MIR it consumes. A
    // forge-covered unit's reply is the §2.4.5 fallback: the front-end and
    // its metadata precede the backend's abort, so the FE is done.
    let driver = request.driver.clone().unwrap_or_else(driver_binary);
    let rlib = out_dir.join(format!("lib{}.rlib", unit.name));
    let rmeta = out_dir.join(format!("lib{}.rmeta", unit.name));
    let primary = ingested.primary[&index].clone();
    let mut args = rustc_args(&unit, &primary, &dep_pairs, &out_dir, "link,metadata");
    args.push(crate::pool::remap_prefix_arg(&request.root));
    args.extend(request.flags.iter().cloned());
    let job = Job {
        args,
        sources: ingested.files[&index]
            .iter()
            .map(|(path, key)| (path.clone(), *key))
            .collect(),
        outputs: vec![rlib, rmeta],
        plugin: plugin_beside(&driver).map(|path| path.display().to_string()),
        // Speculation is the §1.4 watch path's idle FE attempt; slice 1 does
        // not speculate build scripts, so the speculated unit carries no
        // per-job env (§3.2 W32).
        env: std::collections::BTreeMap::new(),
        incremental: true,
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
    // The reply: `Ok` carries the session's own read-list; the §2.4.5
    // fallback — the forge backend's abort after the front-end finished —
    // carries none, so the record folds the job's source keys instead: the
    // exact inputs the session was given to read (INV-01), vouched again
    // by content key when the record commits its outputs.
    let sources: Vec<(PathBuf, Key)> = ingested.files[&index].clone();
    let (outputs, reads) = speculate_reply(&outcome, &job, &sources, &unit.name)?;
    // The dep metadata keys the session compiled against: each dep rlib's
    // side-by-side `.rmeta` (the build's FE attempt emitted both), hashed
    // here where the binding happened. A missing one is an error — the
    // record never vouches a fact it could not read.
    let mut dep_metadata = Vec::with_capacity(dep_pairs.len());
    for (name, dep_rlib) in &dep_pairs {
        let dep_rmeta = rmeta_of(dep_rlib);
        let bytes = std::fs::read(&dep_rmeta).map_err(|error| {
            DriverError::Io(format!(
                "the dependency {name}'s metadata beside {} is missing: {error}",
                dep_rlib.display()
            ))
        })?;
        dep_metadata.push((name.clone(), Key::of(&bytes)));
    }
    Ok(SpeculationOutcome {
        package: unit.package.clone(),
        name: unit.name.clone(),
        outputs,
        reads,
        dep_metadata,
    })
}

/// Interpret one idle session's reply: the front-end is done on both the
/// success and the §2.4.5 fallback path (the forge backend's abort
/// follows the metadata), so both yield the session's outputs — and the
/// read-list a fallback reply lacks folds the job's own source keys.
fn speculate_reply(
    outcome: &Outcome,
    job: &Job,
    sources: &[(PathBuf, Key)],
    name: &str,
) -> Result<(Vec<PathBuf>, ReadList), DriverError> {
    match outcome {
        Outcome::Ok(report) => Ok((report.outputs.clone(), report.reads.clone())),
        Outcome::Fallback(reason, _timings) => {
            let declared: Vec<PathBuf> = job
                .outputs
                .iter()
                .filter(|path| path.is_file())
                .cloned()
                .collect();
            if declared.is_empty() {
                return Err(DriverError::Worker(format!(
                    "the speculated front-end of {name} fell back without its metadata: {reason}"
                )));
            }
            let mut reads = ReadList::new();
            for (_, key) in sources {
                reads.push(smelt_cas::Group::Source, *key);
            }
            Ok((declared, reads))
        }
        Outcome::Err(message) => Err(DriverError::Worker(format!(
            "the speculated front-end of {name} failed: {message}"
        ))),
    }
}
