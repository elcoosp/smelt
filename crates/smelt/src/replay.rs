//! The `smelt replay` command (W63): re-run a recorded build from the
//! recorded reads without invoking cargo and print a replay receipt.
//!
//! The records store (`target/smelt/records.cas`) holds the latest
//! committed generation — every unit's `(package, name, unit_key,
//! read_list, outputs)` ([`smelt_driver::GenerationRecord`]). `replay`
//! loads that record, re-executes the build through the same driver path
//! (`smelt_driver::run_build`) against the current checkout, and compares
//! the new generation's per-unit outputs and read-lists against the
//! recorded ones. The receipt reports, per unit, `matched` / `diverged` /
//! `skipped` with the reason; the command exits 0 only when nothing
//! diverged, and refuses honestly when no recorded build exists.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use smelt_cas::{Key, Profile, explain};
use smelt_driver::{DriverError, GenerationRecord, UnitRecord, latest_generation_record};

use crate::json::JsonValue;

/// The per-unit verdict of a replay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayStatus {
    /// The unit replayed and its output keys and recorded reads match.
    Matched,
    /// The unit replayed but its outputs or recorded reads changed.
    Diverged,
    /// The unit was recorded but is not part of the replayed build.
    Skipped,
}

impl ReplayStatus {
    /// The receipt's spelling of the verdict.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Diverged => "diverged",
            Self::Skipped => "skipped",
        }
    }
}

/// One unit's line in the replay receipt.
#[derive(Clone, Debug)]
pub struct ReplayUnit {
    /// The package the unit belongs to.
    pub package: String,
    /// The target name (the unit's crate name).
    pub name: String,
    /// The unit's content key.
    pub unit_key: Key,
    /// Whether the unit was part of the replayed build's generation.
    pub replayed: bool,
    /// The verdict.
    pub status: ReplayStatus,
    /// The recorded primary output key, when the unit had a recorded output.
    pub recorded_output_key: Option<String>,
    /// The replayed primary output key, when the unit ran in the replay.
    pub replayed_output_key: Option<String>,
    /// Why the unit got this verdict.
    pub reason: String,
}

/// The whole receipt: one entry per recorded unit (plus any unit the
/// replay produced that the record never saw).
#[derive(Clone, Debug)]
pub struct ReplayReceipt {
    /// The per-unit lines, deterministic order from the record.
    pub units: Vec<ReplayUnit>,
}

impl ReplayReceipt {
    /// Whether anything diverged.
    #[must_use]
    pub fn diverged(&self) -> bool {
        self.units
            .iter()
            .any(|unit| unit.status == ReplayStatus::Diverged)
    }

    /// The deterministic text receipt.
    #[must_use]
    pub fn render(&self, root: &Path) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "smelt replay {}", root.display());
        let _ = writeln!(text, "units: {}", self.units.len());
        for unit in &self.units {
            let _ = writeln!(
                text,
                "  {} {} ({}): {} — {}",
                unit.package,
                unit.name,
                if unit.replayed {
                    "replayed"
                } else {
                    "not replayed"
                },
                unit.status.name(),
                unit.reason
            );
        }
        let count = |status: ReplayStatus| {
            self.units
                .iter()
                .filter(|unit| unit.status == status)
                .count()
        };
        let _ = writeln!(
            text,
            "receipt: {} matched, {} diverged, {} skipped",
            count(ReplayStatus::Matched),
            count(ReplayStatus::Diverged),
            count(ReplayStatus::Skipped)
        );
        text
    }

    /// The schema'd `--json` object (`schema/cli.v1.json`, command
    /// `"replay"`).
    #[must_use]
    pub fn json_object(&self, root: &Path) -> JsonValue {
        let units = self
            .units
            .iter()
            .map(|unit| {
                JsonValue::Object(vec![
                    ("package".to_owned(), JsonValue::Str(unit.package.clone())),
                    ("name".to_owned(), JsonValue::Str(unit.name.clone())),
                    (
                        "unit_key".to_owned(),
                        JsonValue::Str(unit.unit_key.to_string()),
                    ),
                    (
                        "status".to_owned(),
                        JsonValue::Str(unit.status.name().to_owned()),
                    ),
                    ("replayed".to_owned(), JsonValue::Bool(unit.replayed)),
                    (
                        "recorded_output_key".to_owned(),
                        unit.recorded_output_key
                            .clone()
                            .map_or(JsonValue::Null, JsonValue::Str),
                    ),
                    (
                        "replayed_output_key".to_owned(),
                        unit.replayed_output_key
                            .clone()
                            .map_or(JsonValue::Null, JsonValue::Str),
                    ),
                    ("reason".to_owned(), JsonValue::Str(unit.reason.clone())),
                ])
            })
            .collect();
        JsonValue::Object(vec![
            ("command".to_owned(), JsonValue::Str("replay".to_owned())),
            (
                "root".to_owned(),
                JsonValue::Str(root.display().to_string()),
            ),
            ("diverged".to_owned(), JsonValue::Bool(self.diverged())),
            ("units".to_owned(), JsonValue::Array(units)),
        ])
    }
}

/// The command's answer: the rendered output plus the exit verdict.
#[derive(Clone, Debug)]
pub struct ReplayAnswer {
    /// The text receipt or the `--json` object, newline-terminated.
    pub output: String,
    /// True when at least one unit diverged (the command exits non-zero).
    pub diverged: bool,
}

/// Run `smelt replay` over the working directory.
///
/// # Errors
///
/// Returns the driver's failure (no recorded build, worker, or storage).
pub fn run(json: bool) -> Result<ReplayAnswer, DriverError> {
    let root = std::env::current_dir().map_err(|error| {
        DriverError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_at(&root, json)
}

/// Run `smelt replay` over an explicit root (the tests' entry).
///
/// # Errors
///
/// Returns the driver's failure.
pub fn run_at(root: &Path, json: bool) -> Result<ReplayAnswer, DriverError> {
    let receipt = execute(root)?;
    let diverged = receipt.diverged();
    let mut output = if json {
        receipt.json_object(root).to_string()
    } else {
        receipt.render(root)
    };
    if !output.ends_with('\n') {
        output.push('\n');
    }
    Ok(ReplayAnswer { output, diverged })
}

/// Load the recorded generation, replay the build through the driver, and
/// compare the new generation against the record.
///
/// # Errors
///
/// Returns the driver's failure; a missing record is a clear refusal, not
/// a guess.
fn execute(root: &Path) -> Result<ReplayReceipt, DriverError> {
    let recorded = latest_generation_record(root)?.ok_or_else(|| {
        DriverError::Io(format!(
            "no recorded build to replay: {} is missing or carries no committed generation; run `smelt build` first",
            root.join("target/smelt/records.cas").display()
        ))
    })?;
    let (plugin, _note) = crate::build::plugin_choice(false);
    let request = smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: crate::build::worker_count(),
        driver: None,
        plugin,
        flags: Vec::new(),
        profile: Profile::Dev,
        stock_demand: false,
    };
    let _report = smelt_driver::run_build(&request)?;
    let _lease = crate::gc::LeaseGuard::hold_answer(root)
        .map_err(|error| DriverError::Io(error.to_string()))?;
    let replayed = latest_generation_record(root)?.ok_or_else(|| {
        DriverError::Io("the replayed build committed no generation record".to_owned())
    })?;
    Ok(compare(&recorded, &replayed))
}

/// Compare the replayed generation against the recorded one, unit by unit.
fn compare(recorded: &GenerationRecord, replayed: &GenerationRecord) -> ReplayReceipt {
    let replayed_by_key: BTreeMap<Key, &UnitRecord> = replayed
        .units
        .iter()
        .map(|unit| (unit.unit_key, unit))
        .collect();
    let mut units = Vec::new();
    for unit in &recorded.units {
        let recorded_output_key = primary_output_key(unit);
        let entry = match replayed_by_key.get(&unit.unit_key) {
            None => ReplayUnit {
                package: unit.package.clone(),
                name: unit.name.clone(),
                unit_key: unit.unit_key,
                replayed: false,
                status: ReplayStatus::Skipped,
                recorded_output_key,
                replayed_output_key: None,
                reason: "the unit was not part of the replayed build".to_owned(),
            },
            Some(new) => {
                let reason = divergence_reason(unit, new);
                let status = if reason.is_empty() {
                    ReplayStatus::Matched
                } else {
                    ReplayStatus::Diverged
                };
                ReplayUnit {
                    package: unit.package.clone(),
                    name: unit.name.clone(),
                    unit_key: unit.unit_key,
                    replayed: true,
                    status,
                    recorded_output_key,
                    replayed_output_key: primary_output_key(new),
                    reason: if reason.is_empty() {
                        "outputs and recorded reads unchanged".to_owned()
                    } else {
                        reason
                    },
                }
            }
        };
        units.push(entry);
    }
    let recorded_keys: std::collections::BTreeSet<Key> =
        recorded.units.iter().map(|unit| unit.unit_key).collect();
    for unit in &replayed.units {
        if recorded_keys.contains(&unit.unit_key) {
            continue;
        }
        units.push(ReplayUnit {
            package: unit.package.clone(),
            name: unit.name.clone(),
            unit_key: unit.unit_key,
            replayed: true,
            status: ReplayStatus::Diverged,
            recorded_output_key: None,
            replayed_output_key: primary_output_key(unit),
            reason: "the unit was not in the recorded build".to_owned(),
        });
    }
    ReplayReceipt { units }
}

/// The divergences between a recorded unit and its replay, or the empty
/// string when both the outputs and the recorded reads match.
fn divergence_reason(recorded: &UnitRecord, replayed: &UnitRecord) -> String {
    let mut reasons = Vec::new();
    let recorded_outputs: BTreeMap<&PathBuf, Key> = recorded
        .outputs
        .iter()
        .map(|(path, key)| (path, *key))
        .collect();
    let replayed_outputs: BTreeMap<&PathBuf, Key> = replayed
        .outputs
        .iter()
        .map(|(path, key)| (path, *key))
        .collect();
    for (path, old_key) in &recorded_outputs {
        match replayed_outputs.get(path) {
            Some(new_key) if new_key == old_key => {}
            Some(new_key) => reasons.push(format!(
                "output {} changed {old_key} -> {new_key}",
                path.display()
            )),
            None => reasons.push(format!("output {} is missing", path.display())),
        }
    }
    for path in replayed_outputs.keys() {
        if !recorded_outputs.contains_key(path) {
            reasons.push(format!("output {} is new", path.display()));
        }
    }
    let read_diff = explain(&recorded.read_list, &replayed.read_list);
    let changed: Vec<&str> = read_diff
        .changed()
        .iter()
        .map(|group| crate::why::group_name(*group))
        .collect();
    if !changed.is_empty() {
        reasons.push(format!("recorded reads changed: {}", changed.join(", ")));
    }
    reasons.join("; ")
}

/// The unit's primary output key (its first recorded output).
fn primary_output_key(unit: &UnitRecord) -> Option<String> {
    unit.outputs.first().map(|(_, key)| key.to_string())
}
