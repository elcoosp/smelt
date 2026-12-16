//! The `smelt why [crate]` command: §1.4's recorded-reads explanation.
//!
//! > "read the record's read-list + key; diff against the prior build's key
//! >  group by group (source, deps, env, link, flags); print the group(s)
//! >  that changed and the specific input digests. Answers 'why did this
//! >  rerun' from recorded reads, never by guessing."
//!
//! The diff is the cas `explain` decision core over the two latest
//! generations' records; this module renders it, and with a `[crate]`
//! argument scopes the answer to one package.

use std::fmt::Write as _;
use std::path::Path;

use smelt_cas::Group;
use smelt_driver::{DriverError, WhySummary, run_why};

/// Run `smelt why [package]` over the working directory and render the
/// recorded diff.
///
/// # Errors
///
/// Returns the driver's failure (no generation yet, broken certificate
/// chain, storage failure).
pub fn run(package: Option<&str>) -> Result<String, DriverError> {
    let root = std::env::current_dir().map_err(|error| {
        DriverError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_at(&root, package)
}

/// Run `smelt why` over an explicit root (the tests' entry).
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_at(root: &Path, package: Option<&str>) -> Result<String, DriverError> {
    let summary = summarize_at(root)?;
    Ok(render(root, &summary, package))
}

/// Run `smelt why --json` over an explicit root: the same recorded diff,
/// answered as the §2.1 contract's one schema'd JSON object instead of the
/// text report.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_json_at(root: &Path, package: Option<&str>) -> Result<String, DriverError> {
    let summary = summarize_at(root)?;
    let mut object = crate::json::why_object(root, &summary, package).to_string();
    object.push('\n');
    Ok(object)
}

/// Run `smelt why --json [package]` over the working directory.
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_json(package: Option<&str>) -> Result<String, DriverError> {
    let root = std::env::current_dir().map_err(|error| {
        DriverError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_json_at(&root, package)
}

/// The engine both answers share: the recorded summary plus the answer's
/// §2.2.6 lease.
fn summarize_at(root: &Path) -> Result<WhySummary, DriverError> {
    let summary = run_why(root)?;
    // §2.2.6: the command leases the answer it read (the latest
    // generation's record) until exit, so a concurrent gc cannot collect
    // the bytes the answer cites.
    let _lease = crate::gc::LeaseGuard::hold_answer(root)
        .map_err(|error| DriverError::Io(error.to_string()))?;
    Ok(summary)
}

/// The report the command prints: one block per unit, the changed groups
/// first, the rerun verdict attached.
fn render(root: &std::path::Path, summary: &WhySummary, package: Option<&str>) -> String {
    let mut text = String::new();
    let _ = writeln!(text, "smelt why {}", root.display());
    let reran = summary.units.len();
    let _ = writeln!(text, "units in the latest generation: {reran}");
    let mut scoped = 0_usize;
    for unit in &summary.units {
        if let Some(package) = package
            && unit.package != package
        {
            continue;
        }
        scoped += 1;
        let _ = writeln!(
            text,
            "  {} {} ({}): {}",
            unit.package,
            unit.name,
            if unit.rebuilt { "reran" } else { "unchanged" },
            group_line(&unit.report)
        );
        for group in Group::ALL {
            let diff = unit.report.group(group);
            if let smelt_cas::GroupDiff::Changed { added, removed } = diff {
                let _ = writeln!(
                    text,
                    "    {} changed: +{} -{}",
                    group_name(group),
                    added.len(),
                    removed.len()
                );
                for key in removed {
                    let _ = writeln!(text, "      - {key}");
                }
                for key in added {
                    let _ = writeln!(text, "      + {key}");
                }
            }
        }
    }
    if let Some(package) = package {
        let _ = writeln!(text, "scoped to package `{package}`: {scoped} unit(s)");
    }
    text
}

fn group_line(report: &smelt_cas::WhyReport) -> String {
    let changed = report.changed();
    if changed.is_empty() {
        "no group changed".to_owned()
    } else {
        changed
            .iter()
            .map(|group| group_name(*group))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The group's name, exactly as every `why` surface spells it (the text
/// report and the §2.1 `--json` object share it).
pub(crate) fn group_name(group: Group) -> &'static str {
    match group {
        Group::Source => "source",
        Group::Deps => "deps",
        Group::Env => "env",
        Group::Link => "link",
        Group::Flags => "flags",
    }
}
