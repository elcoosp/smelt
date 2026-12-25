//! `smelt stats` — a cumulative usage report over the checkout's smelt
//! artifacts (W69).
//!
//! The snapshot is read-only and never fails on absent artifacts: a
//! missing wrap cache, records store or build report is an honest zero or
//! `null` row, not an error. Three sections:
//!
//! * the wrap cache (`target/smelt/wrap-cas/`): entry count and total
//!   bytes over the entry directories;
//! * the records store (`target/smelt/records.cas` and `arena.cas`): file
//!   sizes, plus the record count when a store opens;
//! * the most recent recorded build report (`target/smelt/records.cas`,
//!   read through the same [`smelt_driver::run_why`] reader `why` uses):
//!   the generation's unit count and its reused/rebuilt split.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use smelt_cas::{FileStore, MappedStore, Store};

/// The read-only usage snapshot `smelt stats` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatsReport {
    /// The checkout the snapshot was taken over.
    pub root: PathBuf,
    /// Number of entry directories under `target/smelt/wrap-cas/`.
    pub wrap_entries: u64,
    /// Total bytes of the files inside those entry directories.
    pub wrap_bytes: u64,
    /// Whether either records store file exists.
    pub store_present: bool,
    /// Total size of the existing records store files (`records.cas` and
    /// `arena.cas`).
    pub store_bytes: u64,
    /// Committed record count of `records.cas`, when it opens.
    pub store_records: Option<u64>,
    /// Committed record count of `arena.cas`, when it opens.
    pub store_arena_records: Option<u64>,
    /// Whether a recorded build generation is on disk.
    pub report_present: bool,
    /// Units in the latest recorded generation, when present.
    pub report_units: Option<u64>,
    /// Units reused (not rebuilt) in the latest recorded generation.
    pub report_reused: Option<u64>,
    /// Units rebuilt in the latest recorded generation.
    pub report_rebuilt: Option<u64>,
}

impl StatsReport {
    /// Gather the snapshot for `root`. Missing or unreadable artifacts
    /// become zero or `None` rows; this never fails.
    #[must_use]
    pub fn collect(root: &Path) -> Self {
        let smelt_dir = root.join("target/smelt");
        let (wrap_entries, wrap_bytes) = scan_wrap(&smelt_dir.join("wrap-cas"));
        let records_path = smelt_dir.join("records.cas");
        let arena_path = smelt_dir.join("arena.cas");
        let records_bytes = file_len(&records_path);
        let arena_bytes = file_len(&arena_path);
        let store_present = records_path.exists() || arena_path.exists();
        let (report_present, report_units, report_reused, report_rebuilt) =
            build_report_counts(root);
        Self {
            root: root.to_path_buf(),
            wrap_entries,
            wrap_bytes,
            store_present,
            store_bytes: records_bytes.saturating_add(arena_bytes),
            store_records: store_count(&records_path),
            store_arena_records: arena_count(&arena_path),
            report_present,
            report_units,
            report_reused,
            report_rebuilt,
        }
    }

    /// The deterministic text report: one line per section, no timings and
    /// no colours.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "smelt stats {}", self.root.display());
        let _ = writeln!(
            text,
            "wrap cache: {} entries, {} bytes",
            self.wrap_entries, self.wrap_bytes
        );
        if self.store_present {
            let _ = writeln!(
                text,
                "records store: {} bytes, {}",
                self.store_bytes,
                records_line(self.store_records, self.store_arena_records)
            );
        } else {
            let _ = writeln!(text, "records store: absent");
        }
        if self.report_present {
            let _ = writeln!(
                text,
                "build report: {} units, {} reused, {} rebuilt",
                self.report_units.unwrap_or(0),
                self.report_reused.unwrap_or(0),
                self.report_rebuilt.unwrap_or(0)
            );
        } else {
            let _ = writeln!(text, "build report: absent");
        }
        text
    }
}

/// The records-store line's record-count portion.
fn records_line(records: Option<u64>, arena: Option<u64>) -> String {
    match (records, arena) {
        (Some(records), Some(arena)) => format!("{records} records, {arena} arena records"),
        (Some(records), None) => format!("{records} records"),
        (None, Some(arena)) => format!("{arena} arena records"),
        (None, None) => "records unavailable".to_owned(),
    }
}

/// Run `smelt stats` over the working directory and return the rendered
/// output (text or the schema'd JSON object), newline-terminated.
#[must_use]
pub fn run(json: bool) -> String {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    run_at(&root, json)
}

/// Run `smelt stats` over an explicit root (the tests' entry).
#[must_use]
pub fn run_at(root: &Path, json: bool) -> String {
    let report = StatsReport::collect(root);
    let mut output = if json {
        crate::json::stats_object(&report).to_string()
    } else {
        report.render()
    };
    if !output.ends_with('\n') {
        output.push('\n');
    }
    output
}

/// Count the wrap cache's entry directories and sum their file bytes.
fn scan_wrap(wrap_root: &Path) -> (u64, u64) {
    let Ok(entries) = fs::read_dir(wrap_root) else {
        return (0, 0);
    };
    let mut count = 0_u64;
    let mut bytes = 0_u64;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() || entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        count += 1;
        bytes = bytes.saturating_add(dir_bytes(&entry.path()));
    }
    (count, bytes)
}

/// Total bytes of every regular file under `dir`, absent directories
/// reporting zero.
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut bytes = 0_u64;
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            bytes = bytes.saturating_add(dir_bytes(&entry.path()));
        } else if metadata.is_file() {
            bytes = bytes.saturating_add(metadata.len());
        }
    }
    bytes
}

/// One store file's size, zero when absent.
fn file_len(path: &Path) -> u64 {
    fs::metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map_or(0, |metadata| metadata.len())
}

/// The committed record count of a records store file, when it opens.
fn store_count(path: &Path) -> Option<u64> {
    if !path.exists() {
        return None;
    }
    let store = FileStore::open(path).ok()?;
    Some(u64::try_from(store.len()).unwrap_or(u64::MAX))
}

/// The committed record count of a mapped arena file, when it opens.
fn arena_count(path: &Path) -> Option<u64> {
    if !path.exists() {
        return None;
    }
    let store = MappedStore::open(path).ok()?;
    Some(u64::try_from(store.len()).unwrap_or(u64::MAX))
}

/// The latest recorded build generation's unit/reused/rebuilt counts,
/// read through the same recorded-reads reader `smelt why` uses. Absent
/// or unreadable reports return zero values and `false`.
fn build_report_counts(root: &Path) -> (bool, Option<u64>, Option<u64>, Option<u64>) {
    let Ok(summary) = smelt_driver::run_why(root) else {
        return (false, None, None, None);
    };
    let units = u64::try_from(summary.units.len()).unwrap_or(u64::MAX);
    let rebuilt =
        u64::try_from(summary.units.iter().filter(|unit| unit.rebuilt).count()).unwrap_or(u64::MAX);
    let reused = units.saturating_sub(rebuilt);
    (true, Some(units), Some(reused), Some(rebuilt))
}
