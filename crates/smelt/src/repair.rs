//! `smelt repair` — the W80 CLI surface over `smelt_cas::repair_store`.
//!
//! The repair trims a torn tail and resets corrupt head slots over the
//! checkout's records store arena (`target/smelt/records.cas`, the path
//! convention `verify` locates). An absent store is not an error: it is
//! reported as absent and exits 0. A clean store is also not an error: it
//! reports nothing to repair and exits 0. Findings that remain after the
//! repair (record damage is left in the file, never dropped) exit 3; a
//! store that cannot be read at all exits 1.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use smelt_cas::{Error, repair_store};

use crate::verify::{VerifyFindingRow, kind_name};

/// The structured answer `smelt repair` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepairOutcome {
    /// The records store file that was repaired.
    pub path: PathBuf,
    /// Whether the store file exists.
    pub present: bool,
    /// Bytes trimmed from a torn tail, zero when no tail was trimmed.
    pub trimmed_bytes: u64,
    /// Whether a head slot that failed its CRC or decoder was reset.
    pub head_reset: bool,
    /// Problems the verify walk still finds after the repair.
    pub findings: Vec<VerifyFindingRow>,
}

/// The rendered answer plus the process exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepairAnswer {
    /// The stdout text (text report or one JSON object, newline-terminated).
    pub output: String,
    /// 0 when clean, 3 when findings remain after the repair.
    pub code: i32,
}

impl RepairOutcome {
    /// True when no damage remains after the repair.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }

    /// The deterministic text report: what was repaired, one line per
    /// remaining finding, and a summary line.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "smelt repair {}", self.path.display());
        if !self.present {
            let _ = writeln!(text, "records store: absent");
            let _ = writeln!(text, "repair: nothing to repair");
            let _ = writeln!(text, "summary: clean, absent store");
            return text;
        }
        let _ = writeln!(text, "records store: present");
        if self.trimmed_bytes == 0 && !self.head_reset && self.findings.is_empty() {
            let _ = writeln!(text, "repair: nothing to repair");
        } else {
            let _ = writeln!(
                text,
                "repair: {} bytes trimmed, head reset: {}",
                self.trimmed_bytes, self.head_reset
            );
        }
        for finding in &self.findings {
            let _ = writeln!(text, "finding: {} offset {}", finding.kind, finding.offset);
        }
        let _ = writeln!(
            text,
            "summary: {}, {} findings remain",
            if self.findings.is_empty() {
                "clean"
            } else {
                "damaged"
            },
            self.findings.len()
        );
        text
    }
}

/// Run `smelt repair` over the working directory.
///
/// # Errors
///
/// Returns the read failure when the store exists but cannot be read.
pub fn run(json: bool) -> Result<RepairAnswer, String> {
    let root = std::env::current_dir()
        .map_err(|error| format!("the working directory is unreadable: {error}"))?;
    run_at(&root, json)
}

/// Run `smelt repair` over an explicit root.
///
/// # Errors
///
/// Returns the read failure when the store exists but cannot be read.
pub fn run_at(root: &Path, json: bool) -> Result<RepairAnswer, String> {
    let outcome = collect(root)?;
    let mut output = if json {
        crate::json::repair_object(&outcome).to_string()
    } else {
        outcome.render()
    };
    if !output.ends_with('\n') {
        output.push('\n');
    }
    Ok(RepairAnswer {
        output,
        code: if outcome.is_clean() { 0 } else { 3 },
    })
}

/// Repair the records store arena under `root`; absent and clean are both
/// clean outcomes with nothing to repair.
fn collect(root: &Path) -> Result<RepairOutcome, String> {
    let path = root.join("target/smelt/records.cas");
    if !path.exists() {
        return Ok(RepairOutcome {
            path,
            present: false,
            trimmed_bytes: 0,
            head_reset: false,
            findings: Vec::new(),
        });
    }
    let (trimmed_bytes, head_reset, findings) = match repair_store(&path) {
        Ok(report) => (
            u64::try_from(report.trimmed_bytes).unwrap_or(u64::MAX),
            report.head_reset,
            report
                .findings
                .iter()
                .map(|finding| VerifyFindingRow {
                    kind: kind_name(finding.kind),
                    offset: finding.offset,
                })
                .collect(),
        ),
        Err(Error::Clean) => (0, false, Vec::new()),
        Err(error) => {
            return Err(format!(
                "cannot read the records store {}: {error}",
                path.display()
            ));
        }
    };
    Ok(RepairOutcome {
        path,
        present: true,
        trimmed_bytes,
        head_reset,
        findings,
    })
}
