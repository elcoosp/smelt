//! The `smelt du` command: §1.4 filesystem private-byte accounting.
//!
//! §1.4 `smelt du [dir]`:
//!
//! > "walk target dirs; for each artifact query the filesystem's private-byte
//! >  count (APFS: per-file exclusive bytes via clone accounting; Linux: stat
//! >  + reflink extent sharing). Report logical vs on-disk, and dedup savings.
//! >  Counts shared clones ONCE."
//!
//! The walk and the per-artifact accounting are `smelt-cas`'s `du` module
//! (row M1's chunk tier and restore ladder share that crate); this module is
//! the command around it: it resolves the `[dir]` argument, runs the walk,
//! and renders the report the plan's sentence demands — logical, on-disk,
//! savings, exact decomposition. Every number is printed both in human units
//! and in exact bytes, so scripts (and the acceptance test) can check the
//! raw counts.

use std::fmt::Write as _;
use std::path::PathBuf;

use smelt_cas::Usage;

use crate::json::{self, JsonValue};

/// One KiB, the ladder's first step.
const KIB: u64 = 1024;
/// One MiB.
const MIB: u64 = 1024 * KIB;
/// One GiB.
const GIB: u64 = 1024 * MIB;

/// The resolved invocation of `smelt du [dir]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuReport {
    /// The directory the report walked (the argument, or `.` when omitted).
    pub dir: PathBuf,
    /// What the walk counted.
    pub usage: Usage,
}

impl DuReport {
    /// Walk `dir` and account every regular file beneath it.
    ///
    /// # Errors
    ///
    /// Returns the walk's [`smelt_cas::Error::Io`] when a directory cannot be
    /// read; the CLI prints the path with the source message.
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self, smelt_cas::Error> {
        let dir = dir.into();
        let usage = smelt_cas::usage(&dir)?;
        Ok(Self { dir, usage })
    }

    /// The savings percent, in tenths of a percent (integer arithmetic, so
    /// the printed value and the byte decomposition can never disagree at a
    /// float's mercy). `500` renders as `50.0%`.
    #[must_use]
    pub fn savings_tenths(&self) -> u64 {
        let logical = self.usage.logical;
        if logical == 0 {
            return 0;
        }
        self.usage.shared * 1_000 / logical
    }

    /// The report as the §2.1 contract's `--json` answer: one schema'd
    /// JSON object (`schema/cli.v1.json`) carrying the same numbers the
    /// text report prints, rendered by [`json::du_object`].
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        json::du_object(self)
    }

    /// The report as the CLI prints it: one `label: value` line per number
    /// in the plan's sentence, each byte count exact in parentheses.
    #[must_use]
    pub fn to_text(&self) -> String {
        let usage = &self.usage;
        let mut text = String::new();
        let _ = writeln!(text, "smelt du {}", self.dir.display());
        let _ = writeln!(text, "files:  {}", usage.file_count);
        let _ = writeln!(
            text,
            "logical: {} ({})",
            human(usage.logical),
            exact(usage.logical)
        );
        let _ = writeln!(
            text,
            "on-disk: {} ({})",
            human(usage.on_disk),
            exact(usage.on_disk)
        );
        let _ = writeln!(
            text,
            "shared: {} ({}) = sparse {} + shared extents {}",
            human(usage.shared),
            exact(usage.shared),
            exact(usage.sparse),
            exact(usage.shared_extents)
        );
        let tenths = self.savings_tenths();
        let _ = writeln!(text, "savings: {}.{:01}%", tenths / 10, tenths % 10);
        text
    }
}

/// Exact byte count as the report prints it: `2097152 B`.
fn exact(bytes: u64) -> String {
    format!("{bytes} B")
}

/// Human byte count: `2.0 MiB`. Integer tenths, no float rounding.
fn human(bytes: u64) -> String {
    let (unit, divisor) = if bytes >= GIB {
        ("GiB", GIB)
    } else if bytes >= MIB {
        ("MiB", MIB)
    } else if bytes >= KIB {
        ("KiB", KIB)
    } else {
        return format!("{bytes} B");
    };
    let whole = bytes / divisor;
    let tenths = (bytes % divisor) * 10 / divisor;
    format!("{whole}.{tenths:01} {unit}")
}
