//! `smelt verify` — the W75 CLI surface over `smelt_cas::verify_store`.
//!
//! The walk is read-only and runs over the checkout's records store arena
//! (`target/smelt/records.cas`, the path convention `stats` locates). An
//! absent store is not corruption: it is reported as absent and exits 0.
//! A present store with findings exits 3 (the §2.1 store-corruption class,
//! the same class `exit_for` / `DriverError::is_corruption` answer); a
//! store that cannot be read at all exits 1.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use smelt_cas::{VerifyKind, verify_store};

/// One finding row in the CLI's output and `--json` object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyFindingRow {
    /// The finding class, lowercase hyphenated (`record-crc`, ...).
    pub kind: &'static str,
    /// Byte offset in the store file where the problem was observed.
    pub offset: u64,
}

/// The structured answer `smelt verify` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyOutcome {
    /// The records store file that was walked.
    pub path: PathBuf,
    /// Whether the store file exists.
    pub present: bool,
    /// True when the walk found no problems (an absent store is clean).
    pub clean: bool,
    /// The committed generation named by a verified head slot, zero when
    /// absent or no head verifies.
    pub generation: u64,
    /// Segments whose structure parsed during the walk.
    pub segments_walked: u64,
    /// Records whose CRC and content address were checked.
    pub records_checked: u64,
    /// Every problem the walk found, in file order.
    pub findings: Vec<VerifyFindingRow>,
}

/// The rendered answer plus the process exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyAnswer {
    /// The stdout text (text report or one JSON object, newline-terminated).
    pub output: String,
    /// 0 when clean, 3 when there are findings.
    pub code: i32,
}

impl VerifyOutcome {
    /// The deterministic text report: one line per finding (kind + offset)
    /// and a summary line.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "smelt verify {}", self.path.display());
        if !self.present {
            let _ = writeln!(text, "records store: absent");
            let _ = writeln!(text, "summary: clean, absent store");
            return text;
        }
        let _ = writeln!(text, "records store: present");
        for finding in &self.findings {
            let _ = writeln!(text, "finding: {} offset {}", finding.kind, finding.offset);
        }
        let _ = writeln!(
            text,
            "summary: {}, {} segments walked, {} records checked, generation {}",
            if self.clean {
                "clean".to_owned()
            } else {
                format!("{} findings", self.findings.len())
            },
            self.segments_walked,
            self.records_checked,
            self.generation
        );
        text
    }
}

/// The finding class's stable CLI spelling.
pub(crate) fn kind_name(kind: VerifyKind) -> &'static str {
    match kind {
        VerifyKind::HeadDecode => "head-decode",
        VerifyKind::HeadCrc => "head-crc",
        VerifyKind::HeadClaim => "head-claim",
        VerifyKind::SegmentStructure => "segment-structure",
        VerifyKind::SegmentDigest => "segment-digest",
        VerifyKind::RecordCrc => "record-crc",
        VerifyKind::ContentAddress => "content-address",
        VerifyKind::TornTail => "torn-tail",
    }
}

/// Run `smelt verify` over the working directory.
///
/// # Errors
///
/// Returns the read failure when the store exists but cannot be read.
pub fn run(json: bool) -> Result<VerifyAnswer, String> {
    let root = std::env::current_dir()
        .map_err(|error| format!("the working directory is unreadable: {error}"))?;
    run_at(&root, json)
}

/// Run `smelt verify` over an explicit root.
///
/// # Errors
///
/// Returns the read failure when the store exists but cannot be read.
pub fn run_at(root: &Path, json: bool) -> Result<VerifyAnswer, String> {
    let outcome = collect(root)?;
    let mut output = if json {
        crate::json::verify_object(&outcome).to_string()
    } else {
        outcome.render()
    };
    if !output.ends_with('\n') {
        output.push('\n');
    }
    Ok(VerifyAnswer {
        output,
        code: if outcome.clean { 0 } else { 3 },
    })
}

/// Walk the records store arena under `root`; absent is a clean outcome.
fn collect(root: &Path) -> Result<VerifyOutcome, String> {
    let path = root.join("target/smelt/records.cas");
    if !path.exists() {
        return Ok(VerifyOutcome {
            path,
            present: false,
            clean: true,
            generation: 0,
            segments_walked: 0,
            records_checked: 0,
            findings: Vec::new(),
        });
    }
    let report = verify_store(&path)
        .map_err(|error| format!("cannot read the records store {}: {error}", path.display()))?;
    let findings = report
        .findings
        .iter()
        .map(|finding| VerifyFindingRow {
            kind: kind_name(finding.kind),
            offset: finding.offset,
        })
        .collect();
    Ok(VerifyOutcome {
        path,
        present: true,
        clean: report.is_clean(),
        generation: report.generation,
        segments_walked: u64::try_from(report.segments_walked).unwrap_or(u64::MAX),
        records_checked: u64::try_from(report.records_checked).unwrap_or(u64::MAX),
        findings,
    })
}
