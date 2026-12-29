//! The `smelt build` command: §1.4's build lifecycle, slice 1.
//!
//! > "1. coordinator: read generation certificate; if cert==last_answer and
//! >    no watcher delta → 'already built', print path, exit (~0.2 ms).
//! >  2. ingest crate graph: parse Cargo.lock + workspace manifests by
//! >    CONTENT (never run cargo). Build unit DAG (package × profile ×
//! >    target).
//! >  3. schedule FE/CG DAG (§2.3) across the worker pool …"
//!
//! The engine is `smelt_engine::run_build` (§1.4 steps 1–6 through the
//! worker pool); this module is the command around it: it resolves the
//! working directory, sizes the pool from the machine, and renders the
//! report. The no-op path is real here: when the stored generation's
//! read-lists still explain the current inputs and every output verifies
//! by content, no worker is spawned at all.
//!
//! ## The plugin default (W37's maintainer decision)
//!
//! The plan's W37 order leaves one question open: "decide and document
//! whether `smelt build` loads the plugin by default (build.rs:78
//! currently `plugin: None` — run/test/release do load it)." The
//! maintainer's decision, recorded here and in the PR body:
//! **`smelt build` loads the plugin by default when the dylib is
//! locatable** — the same locator `run`/`test` drive
//! ([`crate::run::plugin_dylib`], beside the driver binary, rebuilt on
//! demand) — with `--no-plugin` as the escape, and an **honest, recorded
//! stock fallback when it is not locatable** — never silent. The tradeoffs,
//! in the open:
//!
//! * **For the default:** the flagship command then exercises the same
//!   §2.4.1→§2.4.5 plugin attempt/fallback machinery run/test/release
//!   already drive, and the plugin's per-crate compile-identity and
//!   behaviour-selection records (W10b/W26) commit during a plain `smelt
//!   build` — which is exactly what `smelt test`'s selection diff reads,
//!   so `build` → `test` works end-to-end with no plugin invocation from
//!   the user (§5 W37's acceptance (c)).
//! * **The cost:** every lib unit pays the attempt's compile before the
//!   §2.4.5 stock re-invocation completes it (a recorded fallback, never a
//!   guess — INV-01), and a workspace where the dylib is not locatable
//!   pays one locator probe. Both costs are bounded and both are recorded
//!   in the report's `plugin:` line, so a build is never slower without
//!   the user being able to see why — and `--no-plugin` restores the exact
//!   pre-W37 stock slice when the attempt is not wanted.
//! * **Why not `plugin: None` forever:** the flagship command would stay
//!   the only lifecycle that never exercises the backend, and the plan's
//!   records commit (the §2.4.4 identity/ingot records) would stay
//!   unreachable from the command every other lifecycle feeds — the
//!   plugin-default decision closes that gap.

use std::fmt::Write as _;
use std::path::Path;

use smelt_engine::{BuildReport, BuildRequest, DriverError, UnitOutcome};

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
/// example's). Same engine, same report. The plugin default applies: the
/// dylib is attempted when locatable, the stock fallback is recorded when
/// it is not.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_at(root: &Path) -> Result<String, DriverError> {
    run_at_with_timings(root, false, false, None)
}

/// Run `smelt build --no-plugin` over an explicit root: the same lifecycle
/// with the plugin attempt disabled — the report records the escape
/// honestly, never silently.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_no_plugin_at(root: &Path) -> Result<String, DriverError> {
    run_at_with_timings(root, true, false, None)
}

/// Run `smelt build --no-plugin` over the working directory.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_no_plugin() -> Result<String, DriverError> {
    let root = std::env::current_dir().map_err(|error| {
        DriverError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_no_plugin_at(&root)
}

/// Run `smelt build --json` over an explicit root: the same lifecycle,
/// answered as the §2.1 contract's one schema'd JSON object instead of the
/// text report. (The JSON object is the schema'd unit report; the plugin
/// decision is the text report's `plugin:` line.)
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_json_at(root: &Path) -> Result<String, DriverError> {
    run_at_with_timings(root, false, true, None)
}

/// Run `smelt build --json --no-plugin` over an explicit root: the escaped
/// lifecycle, answered as the §2.1 JSON object.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_json_no_plugin_at(root: &Path) -> Result<String, DriverError> {
    run_at_with_timings(root, true, true, None)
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

/// Run `smelt build --json --no-plugin` over the working directory.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_json_no_plugin() -> Result<String, DriverError> {
    let root = std::env::current_dir().map_err(|error| {
        DriverError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_json_no_plugin_at(&root)
}

/// Run `smelt build` over the working directory with a `--timings`
/// report: the same lifecycle and answer as the plain command, plus the
/// HTML timing file written to `timings`.
///
/// # Errors
///
/// Returns the driver's failure (or the timing file's write failure).
pub fn run_timings(no_plugin: bool, json: bool, timings: &Path) -> Result<String, DriverError> {
    let root = std::env::current_dir().map_err(|error| {
        DriverError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_at_with_timings(&root, no_plugin, json, Some(timings))
}

/// Run `smelt build` over an explicit root, optionally writing the W92
/// timing report, and render the unchanged text or JSON answer.
///
/// # Errors
///
/// Returns the driver's failure, or the timing file's write failure.
pub fn run_at_with_timings(
    root: &Path,
    no_plugin: bool,
    json: bool,
    timings: Option<&Path>,
) -> Result<String, DriverError> {
    let (report, plugin_note) = execute_at(root, no_plugin)?;
    if let Some(path) = timings {
        crate::timings::write(root, &report, path).map_err(DriverError::Io)?;
    }
    if json {
        let mut object = crate::json::build_object(root, &report).to_string();
        object.push('\n');
        Ok(object)
    } else {
        Ok(render(root, &report, &plugin_note))
    }
}

/// The engine both answers share: the §1.4 lifecycle over the pool, plus
/// the answer's §2.2.6 lease, plus the W37 plugin decision — the request's
/// `plugin` field is the locator's answer, and the note records which of
/// the three honest shapes the command took (attempted / disabled / stock
/// fallback) so the report never guesses.
///
/// # Errors
///
/// Returns the driver's failure.
fn execute_at(root: &Path, no_plugin: bool) -> Result<(BuildReport, String), DriverError> {
    // W37's decision (see the module doc): the plugin is attempted by
    // default through the same locator run/test drive; `--no-plugin`
    // disables the attempt; a locator miss is the recorded stock fallback.
    let (plugin, plugin_note) = plugin_choice(no_plugin);
    let request = BuildRequest {
        root: root.to_path_buf(),
        workers: worker_count(),
        driver: Some(
            crate::run::driver_binary().map_err(|error| DriverError::Io(error.to_string()))?,
        ),
        plugin,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    let report = smelt_engine::run_build(&request)?;
    // §2.2.6: the command leases its answer at answer time; the guard's
    // drop at exit removes the file. The report already carries the committed
    // generation and its answer key, so the lease writes without re-opening
    // the records store the build just committed to. A lease failure is
    // reported — gc trusts the scan, so the protocol may not fail silently.
    let _lease = crate::gc::LeaseGuard::hold_at(root, report.generation, vec![report.answer_key])
        .map_err(|error| DriverError::Io(error.to_string()))?;
    Ok((report, plugin_note))
}

/// The W37 plugin decision both the build lifecycle and `smelt replay`
/// share: the dylib the locator finds (or `--no-plugin`'s honest
/// disable), plus the note the report renders.
pub(crate) fn plugin_choice(no_plugin: bool) -> (Option<std::path::PathBuf>, String) {
    if no_plugin {
        (
            None,
            "plugin: disabled (--no-plugin) — every unit compiles stock".to_owned(),
        )
    } else {
        match crate::run::plugin_dylib() {
            Ok(dylib) => (
                Some(dylib.clone()),
                format!(
                    "plugin: attempted ({}) — lib units ride the §2.4.1 attempt",
                    dylib.display()
                ),
            ),
            Err(reason) => (
                None,
                format!("plugin: not locatable — the stock fallback is recorded: {reason}"),
            ),
        }
    }
}

/// The pool size: the machine's parallelism (§2.3.1 spawns N workers; the
/// engine clamps to the unit count it actually schedules).
pub(crate) fn worker_count() -> usize {
    std::thread::available_parallelism().map_or(2, std::num::NonZero::get)
}

/// The report the command prints.
fn render(root: &std::path::Path, report: &BuildReport, plugin_note: &str) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "smelt build {}", root.display());
    let _ = writeln!(text, "units:  {}", report.units.len());
    for unit in &report.units {
        let _ = writeln!(text, "{}", unit_line(unit));
    }
    let _ = writeln!(text, "{plugin_note}");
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
    let kind = match unit.kind {
        smelt_cas::TargetKind::Bin => "bin",
        smelt_cas::TargetKind::Lib => "lib",
        smelt_cas::TargetKind::Test => "test",
        smelt_cas::TargetKind::Bench => "bench",
    };
    format!(
        "  {} {} ({} {}): {} [{}] {}",
        unit.package,
        unit.name,
        kind,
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
