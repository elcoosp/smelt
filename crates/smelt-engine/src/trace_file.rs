//! The `SMELT_TRACE` debug seam (W95): write one build's scheduler trace,
//! unit outcomes, and phase breakdown as a self-describing JSON object so
//! a build can be inspected offline.
//!
//! `SMELT_TRACE` names the file (`1` means `<root>/target/smelt/trace.json`;
//! a relative path resolves against the build root). The write is additive:
//! it never changes the build's answer, and a failure is reported on stderr
//! without failing the build. Unset or empty means no file and no work.

use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use smelt_cas::{Class, Phase};

use crate::pool::BuildReport;
use crate::sched::{PollBoundary, SchedRun};

/// The schema string every trace file carries (`"schema"` in the object).
pub const TRACE_SCHEMA: &str = "smelt.trace.v1";

/// The environment variable that enables the trace file.
const TRACE_ENV: &str = "SMELT_TRACE";

/// Resolve the trace path from the process environment: `None` when
/// `SMELT_TRACE` is unset or empty, `<root>/target/smelt/trace.json` for
/// `1`, and otherwise the named path resolved against `root` when relative.
#[must_use]
pub fn trace_path(root: &Path) -> Option<PathBuf> {
    let value = std::env::var_os(TRACE_ENV)?;
    if value.is_empty() {
        return None;
    }
    if value == "1" {
        return Some(root.join("target/smelt/trace.json"));
    }
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(root.join(path))
    }
}

/// Write the trace file when `SMELT_TRACE` names one. A failed create or
/// write is reported on stderr and swallowed: the trace is a debug seam,
/// never a build input.
pub fn emit(root: &Path, report: &BuildReport) {
    let Some(path) = trace_path(root) else {
        return;
    };
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        eprintln!(
            "smelt: {TRACE_ENV}: cannot create {}: {error}",
            parent.display()
        );
        return;
    }
    if let Err(error) = std::fs::write(&path, render(report)) {
        eprintln!(
            "smelt: {TRACE_ENV}: cannot write {}: {error}",
            path.display()
        );
    }
}

/// Render one report as the trace JSON text.
#[must_use]
pub fn render(report: &BuildReport) -> String {
    let units = report
        .units
        .iter()
        .map(|unit| {
            Json::Object(vec![
                ("package", Json::str(&unit.package)),
                ("name", Json::str(&unit.name)),
                ("kind", Json::str(unit.kind.label())),
                ("profile", Json::str(unit.profile.label())),
                ("rlib", Json::str(&unit.rlib.display().to_string())),
                ("output_key", Json::str(&unit.output_key.to_string())),
                ("rebuilt", Json::Bool(unit.rebuilt)),
            ])
        })
        .collect();
    let phases = report
        .phases
        .iter()
        .map(|row| {
            Json::Object(vec![
                ("phase", Json::str(row.phase)),
                ("us", Json::Uint(row.us)),
                ("bytes", Json::Uint(row.bytes)),
                ("count", Json::Uint(row.count)),
            ])
        })
        .collect();
    let runs = report.trace.runs.iter().map(run_json).collect();
    let fe_deps = report
        .trace
        .fe_deps
        .iter()
        .map(|deps| Json::Array(deps.iter().map(|d| Json::Uint(*d as u64)).collect()))
        .collect();
    let poll_commits = report
        .trace
        .poll_commits
        .iter()
        .map(|commit| {
            let boundary = match commit.boundary {
                PollBoundary::Poll => "poll",
                PollBoundary::Harvest => "harvest",
            };
            Json::Object(vec![
                ("unit", Json::Uint(commit.unit as u64)),
                ("package", Json::str(&commit.package)),
                ("name", Json::str(&commit.name)),
                ("latency_us", Json::Uint(commit.latency_us)),
                ("boundary", Json::str(boundary)),
            ])
        })
        .collect();
    Json::Object(vec![
        ("schema", Json::str(TRACE_SCHEMA)),
        ("generation", Json::Uint(report.generation)),
        ("already_built", Json::Bool(report.already_built)),
        ("fe_cap", Json::Uint(u64::from(report.trace.fe_cap))),
        ("units", Json::Array(units)),
        ("phases", Json::Array(phases)),
        ("runs", Json::Array(runs)),
        ("fe_deps", Json::Array(fe_deps)),
        ("poll_commits", Json::Array(poll_commits)),
    ])
    .to_string()
}

fn run_json(run: &SchedRun) -> Json {
    let phase = match run.phase {
        Phase::Fe => "fe",
        Phase::Cg => "cg",
    };
    let class = match run.class {
        Class::P => "P",
        Class::E => "E",
    };
    Json::Object(vec![
        ("unit", Json::Uint(run.unit as u64)),
        ("graph_index", Json::Uint(run.graph_index as u64)),
        ("package", Json::str(&run.package)),
        ("name", Json::str(&run.name)),
        ("phase", Json::str(phase)),
        ("class", Json::str(class)),
        ("start_us", Json::Uint(run.start_us)),
        ("commit_us", Json::Uint(run.commit_us)),
        ("dispatched", Json::Bool(run.dispatched)),
        ("joint", Json::Bool(run.joint)),
        ("speculated", Json::Bool(run.speculated)),
        (
            "session_wall_us",
            run.session_wall_us.map_or(Json::Null, Json::Uint),
        ),
    ])
}

/// A minimal ordered JSON value: the workspace carries no JSON crate, and
/// the trace is one flat self-describing object.
enum Json {
    Null,
    Bool(bool),
    Uint(u64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(&'static str, Json)>),
}

impl Json {
    fn str(value: &str) -> Self {
        Self::Str(value.to_owned())
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("null"),
            Self::Bool(value) => f.write_str(if *value { "true" } else { "false" }),
            Self::Uint(value) => write!(f, "{value}"),
            Self::Str(value) => {
                f.write_char('"')?;
                for ch in value.chars() {
                    match ch {
                        '"' => f.write_str("\\\""),
                        '\\' => f.write_str("\\\\"),
                        '\n' => f.write_str("\\n"),
                        '\r' => f.write_str("\\r"),
                        '\t' => f.write_str("\\t"),
                        c if u32::from(c) < 0x20 => write!(f, "\\u{:04x}", u32::from(c)),
                        c => f.write_char(c),
                    }?;
                }
                f.write_char('"')
            }
            Self::Array(items) => {
                f.write_char('[')?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        f.write_char(',')?;
                    }
                    write!(f, "{item}")?;
                }
                f.write_char(']')
            }
            Self::Object(fields) => {
                f.write_char('{')?;
                for (index, (key, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        f.write_char(',')?;
                    }
                    write!(f, "\"{key}\":{value}")?;
                }
                f.write_char('}')
            }
        }
    }
}
