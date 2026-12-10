//! The `smelt build` command: §1.4's build lifecycle, slice 1.
//!
//! > "1. coordinator: read generation certificate; if cert==last_answer and
//! >    no watcher delta → 'already built', print path, exit (~0.2 ms).
//! >  2. ingest crate graph: parse Cargo.lock + workspace manifests by
//! >    CONTENT (never run cargo). Build unit DAG (package × profile ×
//! >    target).
//! >  3. schedule FE/CG DAG (§2.3) across the worker pool …"
//!
//! The engine is `smelt_driver::run_build` (§1.4 steps 1–6 through the
//! worker pool); this module is the command around it: it resolves the
//! working directory, sizes the pool from the machine, and renders the
//! report. The no-op path is real here: when the stored generation's
//! read-lists still explain the current inputs and every output verifies
//! by content, no worker is spawned at all.

use std::fmt::Write as _;
use std::path::Path;

use smelt_driver::{BuildReport, BuildRequest, DriverError, UnitOutcome};

/// Run `smelt build` over the working directory and render its report.
///
/// # Errors
///
/// Returns the driver's failure (ingest, worker, or storage), rendered as
/// the command's error line.
pub fn run() -> Result<String, DriverError> {
    let root = std::env::current_dir().map_err(|error| {
        DriverError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_at(&root)
}

/// Run `smelt build` over an explicit root (the tests' entry, and the
/// example's). Same engine, same report.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_at(root: &Path) -> Result<String, DriverError> {
    Ok(render(root, &execute_at(root)?))
}

/// Run `smelt build --json` over an explicit root: the same lifecycle,
/// answered as the §2.1 contract's one schema'd JSON object instead of the
/// text report.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_json_at(root: &Path) -> Result<String, DriverError> {
    let report = execute_at(root)?;
    let mut object = crate::json::build_object(root, &report).to_string();
    object.push('\n');
    Ok(object)
}

/// Run `smelt build --json` over the working directory.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_json() -> Result<String, DriverError> {
    let root = std::env::current_dir().map_err(|error| {
        DriverError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_json_at(&root)
}

/// The engine both answers share: the §1.4 lifecycle over the pool, plus
/// the answer's §2.2.6 lease.
fn execute_at(root: &Path) -> Result<BuildReport, DriverError> {
    let request = BuildRequest {
        root: root.to_path_buf(),
        workers: worker_count(),
        driver: None,
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
    };
    let report = smelt_driver::run_build(&request)?;
    // §2.2.6: the command leases its answer at answer time; the guard's
    // drop at exit removes the file. A lease failure is reported — gc
    // trusts the scan, so the protocol may not fail silently.
    let _lease = crate::gc::LeaseGuard::hold_answer(root)
        .map_err(|error| DriverError::Io(error.to_string()))?;
    Ok(report)
}

/// The pool size: the machine's parallelism (§2.3.1 spawns N workers; the
/// engine clamps to the unit count it actually schedules).
fn worker_count() -> usize {
    std::thread::available_parallelism().map_or(2, std::num::NonZero::get)
}

/// The report the command prints.
fn render(root: &std::path::Path, report: &BuildReport) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "smelt build {}", root.display());
    let _ = writeln!(text, "units:  {}", report.units.len());
    for unit in &report.units {
        let _ = writeln!(text, "{}", unit_line(unit));
    }
    let _ = writeln!(
        text,
        "generation {} committed{}",
        report.generation,
        if report.already_built {
            " (already built: the stored reads still explain the inputs)"
        } else {
            ""
        }
    );
    text
}

/// One unit's report line — the format the `build` command and the `run`
/// command's build section share, so the two answers read the same.
pub(crate) fn unit_line(unit: &UnitOutcome) -> String {
    format!(
        "  {} {} ({}): {} [{}] {}",
        unit.package,
        unit.name,
        profile_name(unit.profile),
        unit.rlib.display(),
        if unit.rebuilt { "rebuilt" } else { "reused" },
        unit.output_key
    )
}

fn profile_name(profile: smelt_cas::Profile) -> &'static str {
    match profile {
        smelt_cas::Profile::Dev => "dev",
        smelt_cas::Profile::Release => "release",
    }
}
