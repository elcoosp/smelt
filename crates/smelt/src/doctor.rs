//! `smelt doctor` — a read-only environment readiness report (W75).
//!
//! Five rows, each `ok` / `missing` / `warn` with a one-line reason:
//!
//! * the pinned toolchain (`rust-toolchain.toml`'s channel) vs the
//!   `rustc --version` the checkout resolves;
//! * whether the `rustc-dev` component is present (the rustc sysroot's
//!   `librustc_driver-*` libraries);
//! * whether the codegen plugin dylib exists under `target`;
//! * whether the records store path is writable;
//! * whether the wrap cache directory exists.
//!
//! The report never writes anything. It exits 0 unless a row names
//! something that stops a build (a missing `rustc` or `rustc-dev`), in
//! which case it exits 1.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One readiness row's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowStatus {
    /// The check holds.
    Ok,
    /// Something the build needs or produces is absent.
    Missing,
    /// Something is present but not in its expected state.
    Warn,
}

impl RowStatus {
    /// The CLI's spelling of the status.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Missing => "missing",
            Self::Warn => "warn",
        }
    }
}

/// One environment readiness row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorRow {
    /// Stable row name (`toolchain`, `rustc-dev`, ...).
    pub name: &'static str,
    /// `ok` / `missing` / `warn`.
    pub status: RowStatus,
    /// One-line explanation.
    pub reason: String,
    /// Whether this row names a condition that stops a build.
    pub blocking: bool,
}

/// The structured environment report `smelt doctor` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorReport {
    /// The checkout the checks ran over.
    pub root: PathBuf,
    /// The five readiness rows, in report order.
    pub rows: Vec<DoctorRow>,
}

impl DoctorReport {
    /// True when no blocking row is missing or warning.
    #[must_use]
    pub fn ready(&self) -> bool {
        !self.rows.iter().any(|row| row.blocking)
    }

    /// The deterministic text report.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "smelt doctor {}", self.root.display());
        for row in &self.rows {
            let _ = writeln!(
                text,
                "{}: {} — {}",
                row.name,
                row.status.label(),
                row.reason
            );
        }
        let ok = self
            .rows
            .iter()
            .filter(|row| row.status == RowStatus::Ok)
            .count();
        let missing = self
            .rows
            .iter()
            .filter(|row| row.status == RowStatus::Missing)
            .count();
        let warn = self
            .rows
            .iter()
            .filter(|row| row.status == RowStatus::Warn)
            .count();
        let _ = writeln!(
            text,
            "summary: {} checks, {} ok, {} missing, {} warn; {}",
            self.rows.len(),
            ok,
            missing,
            warn,
            if self.ready() { "ready" } else { "not ready" }
        );
        text
    }
}

/// The rendered answer plus the process exit code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorAnswer {
    /// The stdout text (text report or one JSON object, newline-terminated).
    pub output: String,
    /// 0 when ready, 1 when a blocking check is missing.
    pub code: i32,
}

/// Run `smelt doctor` over the working directory.
#[must_use]
pub fn run(json: bool) -> DoctorAnswer {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    run_at(&root, json)
}

/// Run `smelt doctor` over an explicit root.
#[must_use]
pub fn run_at(root: &Path, json: bool) -> DoctorAnswer {
    let report = collect(root);
    let mut output = if json {
        crate::json::doctor_object(&report).to_string()
    } else {
        report.render()
    };
    if !output.ends_with('\n') {
        output.push('\n');
    }
    DoctorAnswer {
        output,
        code: i32::from(!report.ready()),
    }
}

/// Gather the five readiness rows.
fn collect(root: &Path) -> DoctorReport {
    DoctorReport {
        root: root.to_path_buf(),
        rows: vec![
            toolchain_row(root),
            rustc_dev_row(root),
            plugin_row(root),
            records_store_row(root),
            wrap_cache_row(root),
        ],
    }
}

/// Run a command in `root` and return trimmed stdout when it succeeds.
fn stdout_of(program: &str, args: &[&str], root: &Path) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|text| text.trim().to_owned())
}

/// The pinned `channel = "..."` value from `root/rust-toolchain.toml`.
fn pinned_channel(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join("rust-toolchain.toml")).ok()?;
    text.lines().find_map(|line| {
        let line = line.trim();
        let value = line.strip_prefix("channel")?.trim_start();
        let value = value.strip_prefix('=')?.trim();
        let value = value.strip_prefix('"')?.strip_suffix('"')?;
        Some(value.to_owned())
    })
}

/// The `rustc` the checkout resolves, its version, and its sysroot.
struct RustcInfo {
    version: String,
    sysroot: PathBuf,
}

fn rustc_info(root: &Path) -> Option<RustcInfo> {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());
    let version = stdout_of(&rustc, &["--version"], root)?;
    let sysroot = stdout_of(&rustc, &["--print", "sysroot"], root)?;
    Some(RustcInfo {
        version,
        sysroot: PathBuf::from(sysroot),
    })
}

/// The toolchain row: pinned channel vs the active rustc.
fn toolchain_row(root: &Path) -> DoctorRow {
    let Some(info) = rustc_info(root) else {
        return DoctorRow {
            name: "toolchain",
            status: RowStatus::Missing,
            reason: "rustc is not runnable".to_owned(),
            blocking: true,
        };
    };
    let Some(channel) = pinned_channel(root) else {
        return DoctorRow {
            name: "toolchain",
            status: RowStatus::Warn,
            reason: format!("no rust-toolchain.toml; active {}", info.version),
            blocking: false,
        };
    };
    let sysroot_name = info
        .sysroot
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let matched = sysroot_name.contains(&channel) || info.version.contains(&channel);
    if matched {
        DoctorRow {
            name: "toolchain",
            status: RowStatus::Ok,
            reason: format!("pinned {channel} matches {}", info.version),
            blocking: false,
        }
    } else {
        DoctorRow {
            name: "toolchain",
            status: RowStatus::Warn,
            reason: format!("pinned {channel} but active {}", info.version),
            blocking: false,
        }
    }
}

/// The rustc-dev row: the sysroot's rustc private compiler libraries.
fn rustc_dev_row(root: &Path) -> DoctorRow {
    let Some(info) = rustc_info(root) else {
        return DoctorRow {
            name: "rustc-dev",
            status: RowStatus::Missing,
            reason: "rustc is not runnable, so the sysroot cannot be probed".to_owned(),
            blocking: true,
        };
    };
    match find_rustc_dev(&info.sysroot) {
        Some(path) => DoctorRow {
            name: "rustc-dev",
            status: RowStatus::Ok,
            reason: format!("{} present", path.display()),
            blocking: false,
        },
        None => DoctorRow {
            name: "rustc-dev",
            status: RowStatus::Missing,
            reason: format!(
                "no librustc_driver library under {}",
                info.sysroot.join("lib").display()
            ),
            blocking: true,
        },
    }
}

/// The first `librustc_driver-*` library the rustc-dev component installed.
fn find_rustc_dev(sysroot: &Path) -> Option<PathBuf> {
    let lib = sysroot.join("lib");
    if let Some(path) = first_compiler_lib(&lib) {
        return Some(path);
    }
    let entries = fs::read_dir(lib.join("rustlib")).ok()?;
    entries
        .flatten()
        .find_map(|entry| first_compiler_lib(&entry.path().join("lib")))
}

/// First `librustc_driver-*` file directly under `dir`.
fn first_compiler_lib(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("librustc_driver-") {
            let path = entry.path();
            let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
            if matches!(extension, "rlib" | "so" | "dylib" | "dll") && path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// The codegen plugin dylib row: `target/{debug,release}/libsmelt_codegen.*`.
fn plugin_row(root: &Path) -> DoctorRow {
    let file = format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    );
    for profile in ["debug", "release"] {
        let candidate = root.join("target").join(profile).join(&file);
        if candidate.is_file() {
            return DoctorRow {
                name: "codegen-plugin",
                status: RowStatus::Ok,
                reason: format!("{} exists", candidate.display()),
                blocking: false,
            };
        }
    }
    DoctorRow {
        name: "codegen-plugin",
        status: RowStatus::Missing,
        reason: format!("{file} absent under target/ (built on demand)"),
        blocking: false,
    }
}

/// The records store row: the store path is writable (or creatable).
fn records_store_row(root: &Path) -> DoctorRow {
    let path = root.join("target/smelt/records.cas");
    if path.exists() {
        return match fs::OpenOptions::new().write(true).open(&path) {
            Ok(_) => DoctorRow {
                name: "records-store",
                status: RowStatus::Ok,
                reason: format!("{} is writable", path.display()),
                blocking: false,
            },
            Err(error) => DoctorRow {
                name: "records-store",
                status: RowStatus::Warn,
                reason: format!("{} is not writable: {error}", path.display()),
                blocking: false,
            },
        };
    }
    let dir = root.join("target/smelt");
    if dir.is_dir() {
        let readonly =
            fs::metadata(&dir).map_or(true, |metadata| metadata.permissions().readonly());
        if readonly {
            return DoctorRow {
                name: "records-store",
                status: RowStatus::Warn,
                reason: format!("{} is not writable", dir.display()),
                blocking: false,
            };
        }
        return DoctorRow {
            name: "records-store",
            status: RowStatus::Ok,
            reason: format!(
                "{} is writable; store file is created on the next build",
                dir.display()
            ),
            blocking: false,
        };
    }
    DoctorRow {
        name: "records-store",
        status: RowStatus::Warn,
        reason: format!("{} is absent; created on the next build", path.display()),
        blocking: false,
    }
}

/// The wrap cache row: `target/smelt/wrap-cas` exists.
fn wrap_cache_row(root: &Path) -> DoctorRow {
    let dir = root.join("target/smelt/wrap-cas");
    if dir.is_dir() {
        DoctorRow {
            name: "wrap-cache",
            status: RowStatus::Ok,
            reason: format!("{} exists", dir.display()),
            blocking: false,
        }
    } else {
        DoctorRow {
            name: "wrap-cache",
            status: RowStatus::Missing,
            reason: format!(
                "{} is absent (created on the first wrapped build)",
                dir.display()
            ),
            blocking: false,
        }
    }
}
