//! `smelt clean [--dry-run] [--json]` — remove this checkout's own smelt
//! artifacts under `target/`.
//!
//! The three artifact categories are the records store arena
//! (`target/smelt/records.cas`, the path `verify` and `stats` locate), the
//! wrap cache (`target/smelt/wrap-cas`), and the per-crate incremental
//! session directories the codegen plugin writes under
//! `target/smelt/incremental`: rustc names each session directory
//! `s-<timestamp>-<random>-working` and the plugin's publish step renames
//! it to `...-final` (`smelt-codegen`'s `finalize_incremental_session`),
//! so only those session directories are clean's business — the
//! per-crate parents stay.
//!
//! The command never touches anything outside `target/`: every section
//! path is built by joining `root` with a literal `target/...` suffix,
//! and the acceptance test plants a file outside `target` and asserts it
//! survives a real clean. A category whose path does not exist is reported
//! as absent with zero files and zero bytes; `--dry-run` reports the same
//! counts and removes nothing. Exit 0 when clean (including a
//! nothing-to-remove run), 1 on an I/O failure.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

/// One artifact category's row in the text report and `--json` object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanSection {
    /// The stable section name (`records`, `wrap-cas`, `incremental`).
    pub name: &'static str,
    /// The path the section covers, under the checkout's `target/`.
    pub path: PathBuf,
    /// Whether the category's artifact exists.
    pub present: bool,
    /// Regular files the category holds.
    pub files: u64,
    /// Logical bytes the files hold.
    pub bytes: u64,
    /// Whether the real run actually removed the category's artifacts.
    pub removed: bool,
}

/// The structured answer `smelt clean` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanOutcome {
    /// The checkout root the clean ran against.
    pub root: PathBuf,
    /// True when nothing was removed (only reported).
    pub dry_run: bool,
    /// One row per artifact category, in fixed order.
    pub sections: Vec<CleanSection>,
}

/// The rendered answer plus the process exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanAnswer {
    /// The stdout text (text report or one JSON object, newline-terminated).
    pub output: String,
    /// 0 when clean, 1 on an I/O failure.
    pub code: i32,
}

impl CleanOutcome {
    /// The deterministic text report: one line per section plus a total.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = String::new();
        let mode = if self.dry_run { " (dry run)" } else { "" };
        let _ = writeln!(text, "smelt clean {}{mode}", self.root.display());
        for section in &self.sections {
            let action = if section.removed {
                format!("removed {}", section.path.display())
            } else if section.present && self.dry_run {
                format!("would remove {}", section.path.display())
            } else {
                format!("nothing to remove {}", section.path.display())
            };
            let presence = if section.present { "present" } else { "absent" };
            let _ = writeln!(
                text,
                "{}: {presence}, {} files, {} bytes, {action}",
                section.name, section.files, section.bytes
            );
        }
        let files: u64 = self.sections.iter().map(|section| section.files).sum();
        let bytes: u64 = self.sections.iter().map(|section| section.bytes).sum();
        let removed = self
            .sections
            .iter()
            .filter(|section| section.removed)
            .count();
        let _ = writeln!(
            text,
            "total: {files} files, {bytes} bytes, {removed} sections{}",
            if self.dry_run {
                " would remove"
            } else {
                " removed"
            }
        );
        text
    }
}

/// Run `smelt clean` over the working directory.
///
/// # Errors
///
/// Returns the I/O failure message when a category cannot be inspected or
/// removed.
pub fn run(dry_run: bool, json: bool) -> Result<CleanAnswer, String> {
    let root = std::env::current_dir()
        .map_err(|error| format!("the working directory is unreadable: {error}"))?;
    run_at(&root, dry_run, json)
}

/// Run `smelt clean` over an explicit root.
///
/// # Errors
///
/// Returns the I/O failure message when a category cannot be inspected or
/// removed.
pub fn run_at(root: &Path, dry_run: bool, json: bool) -> Result<CleanAnswer, String> {
    let outcome = collect(root, dry_run)?;
    let mut output = if json {
        crate::json::clean_object(&outcome).to_string()
    } else {
        outcome.render()
    };
    if !output.ends_with('\n') {
        output.push('\n');
    }
    Ok(CleanAnswer { output, code: 0 })
}

/// Inspect (and unless `dry_run`, remove) each category under `root`.
fn collect(root: &Path, dry_run: bool) -> Result<CleanOutcome, String> {
    let sections = vec![
        clean_records(root, dry_run)?,
        clean_wrap(root, dry_run)?,
        clean_incremental(root, dry_run)?,
    ];
    Ok(CleanOutcome {
        root: root.to_path_buf(),
        dry_run,
        sections,
    })
}

fn clean_records(root: &Path, dry_run: bool) -> Result<CleanSection, String> {
    let path = root.join("target/smelt/records.cas");
    let present = path.symlink_metadata().is_ok();
    if !present {
        return Ok(CleanSection {
            name: "records",
            path,
            present: false,
            files: 0,
            bytes: 0,
            removed: false,
        });
    }
    let meta = path
        .metadata()
        .map_err(|error| io_error("the records store", &error))?;
    let bytes = meta.len();
    let mut removed = false;
    if !dry_run {
        std::fs::remove_file(&path).map_err(|error| io_error("the records store", &error))?;
        removed = true;
    }
    Ok(CleanSection {
        name: "records",
        path,
        present: true,
        files: 1,
        bytes,
        removed,
    })
}

fn clean_wrap(root: &Path, dry_run: bool) -> Result<CleanSection, String> {
    let path = root.join("target/smelt/wrap-cas");
    let present = path.symlink_metadata().is_ok();
    if !present {
        return Ok(CleanSection {
            name: "wrap-cas",
            path,
            present: false,
            files: 0,
            bytes: 0,
            removed: false,
        });
    }
    let meta = path
        .metadata()
        .map_err(|error| io_error("the wrap cache", &error))?;
    let (files, bytes) = if meta.is_dir() {
        walk_size(&path).map_err(|error| io_error("the wrap cache", &error))?
    } else {
        (1, meta.len())
    };
    let mut removed = false;
    if !dry_run {
        if meta.is_dir() {
            std::fs::remove_dir_all(&path).map_err(|error| io_error("the wrap cache", &error))?;
        } else {
            std::fs::remove_file(&path).map_err(|error| io_error("the wrap cache", &error))?;
        }
        removed = true;
    }
    Ok(CleanSection {
        name: "wrap-cas",
        path,
        present: true,
        files,
        bytes,
        removed,
    })
}

fn clean_incremental(root: &Path, dry_run: bool) -> Result<CleanSection, String> {
    let path = root.join("target/smelt/incremental");
    let present = path.symlink_metadata().is_ok();
    if !present {
        return Ok(CleanSection {
            name: "incremental",
            path,
            present: false,
            files: 0,
            bytes: 0,
            removed: false,
        });
    }
    let sessions =
        session_dirs(&path).map_err(|error| io_error("the incremental store", &error))?;
    let mut files = 0_u64;
    let mut bytes = 0_u64;
    for session in &sessions {
        let (session_files, session_bytes) =
            walk_size(session).map_err(|error| io_error("the incremental store", &error))?;
        files = files.saturating_add(session_files);
        bytes = bytes.saturating_add(session_bytes);
    }
    let mut removed = false;
    if !dry_run {
        for session in &sessions {
            std::fs::remove_dir_all(session)
                .map_err(|error| io_error("the incremental store", &error))?;
            removed = true;
        }
    }
    Ok(CleanSection {
        name: "incremental",
        path,
        present: true,
        files,
        bytes,
        removed,
    })
}

/// The per-crate incremental session directories: under
/// `target/smelt/incremental/<crate>-<hash>/`, rustc writes the session
/// directory as `s-...-working`, and the plugin renames it to `s-...-final`
/// on publish. Only those directories qualify.
fn session_dirs(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut sessions = Vec::new();
    let Ok(crates) = std::fs::read_dir(root) else {
        return Ok(sessions);
    };
    let mut crate_dirs: Vec<PathBuf> = Vec::new();
    for entry in crates {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            crate_dirs.push(entry.path());
        }
    }
    crate_dirs.sort();
    for crate_dir in crate_dirs {
        let Ok(entries) = std::fs::read_dir(&crate_dir) else {
            continue;
        };
        let mut names: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry?;
            let is_dir = entry.file_type()?.is_dir();
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let session =
                name.starts_with("s-") && (name.ends_with("-working") || name.ends_with("-final"));
            if is_dir && session {
                names.push(entry.path());
            }
        }
        names.sort();
        sessions.extend(names);
    }
    Ok(sessions)
}

/// Count regular files and logical bytes under `path`.
fn walk_size(path: &Path) -> io::Result<(u64, u64)> {
    let mut files = 0_u64;
    let mut bytes = 0_u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                let meta = entry.metadata()?;
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    Ok((files, bytes))
}

fn io_error(what: &str, error: &io::Error) -> String {
    format!("{what} failed: {error}")
}
