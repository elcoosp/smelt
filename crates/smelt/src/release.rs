//! The `smelt build --release` command: the §1.4 lifecycle at the release
//! profile, exporting the §2.5.6 release image (§5 W22).
//!
//! > "**W22 · Release export: compact layout + `pwritev` cold · M ·
//! >  deps: W20.** Deliverables: content-hash-order compact layout;
//! >  one-kernel-pass cold write; executable produced from real ingots.
//! >  Acceptance: `m4_release.rs` — `smelt build --release` binary
//! >  executes; build-twice byte-identity (INV-03)."
//!
//! The lifecycle drives the very same §1.4 build lifecycle the `build`
//! command drives — the real worker pool, the real plugin emit (the
//! coordinator locates its driver binary and plugin dylib the same way
//! the run lifecycle does) — at the **release profile** (§1.4: the unit
//! DAG is `package × profile × target`; the request's profile slices the
//! graph) and with the release tier's flags (the W13 `-Copt-level=2` in
//! the unit's `Flags` read-list group; the D-04 v1 subset's
//! `-Cdebug-assertions=no` keeps the Forge-covered bodies emit-able).
//! The emit's per-crate ingot indexes name the released set; the cas
//! `Link::release` core fetches every record by its compile key and
//! builds the compact-layout image — content-hash order, deterministic
//! content UUID — and the cas `export_cold` edge writes it in one
//! `pwritev` pass, read-back verified before the report names the path.
//!
//! The artifact lands at the workspace's release path (`target/smelt/
//! release/smelt.smr`), rewritten per export: cold the first time, then
//! the §2.5.6 incremental export — the previous release cloned and only
//! the changed pages written (§5 W23) — with the staged file renaming
//! over the artifact only after its read-back verification passes. The
//! image's deterministic content UUID makes build-twice byte-identity
//! observable at the bytes (INV-03): the same ingot set produces the
//! same image whatever the export path took. [`execute_artifact`] is the
//! deliverable's executable half:
//! the exported file is the only code source, reopened from its own
//! bytes and executed through the §2.5.4 GOT publish — the machine code
//! executes where it executes (the §6 lane convention, carried into the
//! answers).

use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use smelt_cas::{
    CrateIngotIndex, FileStore, Key, Link, Release, Store, Tag, crate_ingot_index_key, export_cold,
    incremental_export,
};
use smelt_driver::{BuildRequest, DriverError, UnitOutcome, run_build};
use smelt_image::{LinkError, dev_image_for, link_release};

use crate::run::{crate_order, driver_binary, host_answer, plugin_dylib, worker_count};

/// The extra rustc flags the release lifecycle compiles with: the
/// release tier's `-Copt-level=2` (W13 — the tier flag in the compile
/// key and the pass pipeline) and the W12 acceptance's
/// `-Cdebug-assertions=no` (the D-04 v1 subset's arithmetic is the
/// Forge core's unchecked word ops, so overflow-checked MIR would record
/// a fallback reason and no ingots would reach the release).
const RELEASE_FLAGS: [&str; 2] = ["-Cdebug-assertions=no", "-Copt-level=2"];

/// Every way the release lifecycle can fail, naming the step.
#[derive(Debug)]
pub enum ReleaseError {
    /// The build lifecycle (ingest, worker, or storage) failed.
    Driver(String),
    /// The records store the emit published into failed.
    Store(String),
    /// The artifact's reopen, link, or execution failed.
    Image(String),
    /// A filesystem path the lifecycle owns failed.
    Io(String),
}

impl fmt::Display for ReleaseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Driver(message) => write!(formatter, "the build lifecycle failed: {message}"),
            Self::Store(message) => write!(formatter, "the records store failed: {message}"),
            Self::Image(message) => write!(formatter, "the release artifact failed: {message}"),
            Self::Io(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for ReleaseError {}

impl From<DriverError> for ReleaseError {
    fn from(error: DriverError) -> Self {
        Self::Driver(error.to_string())
    }
}

impl From<smelt_cas::Error> for ReleaseError {
    fn from(error: smelt_cas::Error) -> Self {
        Self::Store(error.to_string())
    }
}

impl From<LinkError> for ReleaseError {
    fn from(error: LinkError) -> Self {
        Self::Image(error.to_string())
    }
}

/// One executed body's facts, read back from the exported artifact: the
/// stable §2.5.6 symbol it was published under and the answer its GOT
/// entry served — `None` where the host cannot execute the linked
/// dialect (the §6 lane honesty: the machine code executes where it
/// executes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAnswer {
    /// The stable symbol id the body is published under.
    pub symbol: u64,
    /// The answer the GOT entry served, when this host executes it.
    pub answer: Option<u32>,
}

/// Which export path the lifecycle took (§2.5.6: "`pwritev` cold (one
/// kernel pass) or `clonefile(prev)` + `pwrite` changed pages ... full
/// link only cold or layout-changing").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportMode {
    /// The cold export: the whole image in one `pwritev` batch. First
    /// export (no previous release) — the §5 W22 path.
    Cold {
        /// `pwritev` syscalls the batch took (one on a filesystem that
        /// accepts the whole iovec chain).
        kernel_passes: u32,
    },
    /// The incremental export: the previous release cloned (the §2.2.4
    /// ladder's zero-copy rung, byte-copy when the filesystem refuses)
    /// and only the changed pages `pwrite`d — the §5 W23 path. The
    /// code-signature rehash term counts zero pages on this format: the
    /// §2.5.6 release carries no code-signature section (the ad-hoc
    /// signature is macOS's, §2.5.2), so there is nothing to rehash and
    /// the report says so.
    Incremental {
        /// Pages written because they differ from the previous release.
        pages_patched: usize,
        /// Bytes the patch pass moved (the changed pages only).
        bytes_patched: usize,
        /// Code-signature pages rehashed (zero on this format — see the
        /// variant's doc).
        signature_pages_rehashed: usize,
    },
}

/// One completed release export: the facts the command reports and the
/// public record the tests and the example assert against.
#[derive(Clone, Debug)]
pub struct ReleaseExport {
    /// The build lifecycle's answer (the same unit rows `smelt build`
    /// renders, at the release profile).
    pub units: Vec<UnitOutcome>,
    /// The committed generation.
    pub generation: u64,
    /// Whether the build lifecycle answered from the no-op path (the
    /// stored reads still explain the inputs).
    pub already_built: bool,
    /// The exported artifact's path (`target/smelt/release/smelt.smr`) —
    /// the workspace's current release, rewritten per export.
    pub artifact: PathBuf,
    /// The image's deterministic content UUID.
    pub uuid: Key,
    /// How many ingot records the image carries.
    pub ingot_count: u32,
    /// Bytes on disk.
    pub bytes: usize,
    /// The export path the lifecycle took (cold first, incremental after).
    pub mode: ExportMode,
}

/// Run `smelt build --release` over the working directory and render its
/// report.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`ReleaseError`].
pub fn run() -> Result<String, ReleaseError> {
    let root = std::env::current_dir().map_err(|error| {
        ReleaseError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_at(&root)
}

/// Run `smelt build --release` over an explicit root (the tests' entry,
/// and the example's). Same lifecycle, same report.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`ReleaseError`].
pub fn run_at(root: &Path) -> Result<String, ReleaseError> {
    let export = execute_at(root)?;
    Ok(export.render())
}

/// Run `smelt build --release --json` over an explicit root: the same
/// lifecycle, answered as the §2.1 contract's one schema'd JSON object —
/// the build shape at the release profile, with the export's fields.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`ReleaseError`].
pub fn run_json_at(root: &Path) -> Result<String, ReleaseError> {
    let export = execute_at(root)?;
    let mut object = crate::json::release_object(root, &export).to_string();
    object.push('\n');
    Ok(object)
}

/// Run `smelt build --release --json` over the working directory.
///
/// # Errors
///
/// Returns the failing lifecycle step's [`ReleaseError`].
pub fn run_json() -> Result<String, ReleaseError> {
    let root = std::env::current_dir().map_err(|error| {
        ReleaseError::Io(format!("the working directory is unreadable: {error}"))
    })?;
    run_json_at(&root)
}

/// The engine both answers share: the release lifecycle plus the answer's
/// §2.2.6 lease.
fn execute_at(root: &Path) -> Result<ReleaseExport, ReleaseError> {
    let export = release_at(root)?;
    // §2.2.6: the command leases its answer at answer time; the guard's
    // drop at exit removes the file.
    let _lease = crate::gc::LeaseGuard::hold_answer(root)
        .map_err(|error| ReleaseError::Io(error.to_string()))?;
    Ok(export)
}

/// The §5 W22 release lifecycle: build at the release profile, fetch the
/// emitted ingots by their compile keys, build the compact-layout image,
/// export it cold, and leave the `head` pointer on the current artifact.
///
/// # Errors
///
/// Returns [`ReleaseError`] naming the step that failed.
pub fn release_at(root: &Path) -> Result<ReleaseExport, ReleaseError> {
    // §1.4 steps 1–6 at the release profile, through the real pool and
    // the real plugin emit.
    let request = BuildRequest {
        root: root.to_path_buf(),
        workers: worker_count(),
        driver: Some(driver_binary().map_err(|error| ReleaseError::Io(error.to_string()))?),
        plugin: Some(plugin_dylib().map_err(|error| ReleaseError::Io(error.to_string()))?),
        flags: RELEASE_FLAGS
            .iter()
            .map(|flag| (*flag).to_owned())
            .collect(),
        profile: smelt_cas::Profile::Release,
        stock_demand: false,
    };
    let report = run_build(&request)?;

    // The emit's per-crate indexes name the released set (§2.4.4). A
    // crate without an index emitted nothing Forge-covered; its stock
    // rlib remains its artifact of record (§2.4.5), and the release
    // carries what the emit produced — never a guessed record.
    let store = open_emit_store(root)?;
    let mut keys: Vec<Key> = Vec::new();
    for crate_name in crate_order(&report.units) {
        let index_key = crate_ingot_index_key(&crate_name);
        let Some((tag, bytes)) = store.get(&index_key)? else {
            continue;
        };
        if !matches!(Tag::unpack(tag), Some((Tag::IngotIndex, _))) {
            return Err(ReleaseError::Store(format!(
                "the record at the `{crate_name}` index key is not an ingot index"
            )));
        }
        let index = CrateIngotIndex::decode(&bytes)?;
        keys.extend(index.keys().iter().copied());
    }

    // The compact-layout image, fetched from the store by compile key
    // (§2.5.6: content-hash order, deterministic UUID; INV-01 — the
    // release path reads recorded outputs and never host-relative state).
    let release = store.release(&keys)?;

    // The export: cold the first time (no previous release), incremental
    // afterwards — the previous release is cloned (the §2.2.4 ladder's
    // zero-copy rung) and only the changed pages are `pwrite`d. The
    // staged file renames over the artifact only after the export's
    // read-back verification passes, so a killed build never clobbers the
    // served release (§3.6 invariants 3 and 5's discipline).
    let dir = root.join("target/smelt/release");
    std::fs::create_dir_all(&dir)
        .map_err(|error| ReleaseError::Io(format!("{}: {error}", dir.display())))?;
    let artifact = dir.join("smelt.smr");
    let mode = if artifact.is_file() {
        let staged = dir.join("smelt.smr.new");
        let link = incremental_export(&artifact, &release, &staged)?;
        std::fs::rename(&staged, &artifact)
            .map_err(|error| ReleaseError::Io(format!("{}: {error}", artifact.display())))?;
        ExportMode::Incremental {
            pages_patched: link.pages_patched,
            bytes_patched: link.bytes_patched,
            signature_pages_rehashed: link.signature_pages_rehashed,
        }
    } else {
        let cold = export_cold(&release, &artifact)?;
        ExportMode::Cold {
            kernel_passes: cold.kernel_passes,
        }
    };

    Ok(ReleaseExport {
        units: report.units,
        generation: report.generation,
        already_built: report.already_built,
        artifact,
        uuid: release.uuid(),
        ingot_count: release.ingot_count(),
        bytes: release.to_bytes().len(),
        mode,
    })
}

/// The exported artifact's execution half: reopen the file — its bytes
/// are the only code source — and execute every body through its §2.5.4
/// GOT entry, in the deterministic callee-first order the artifact's own
/// call graph induces. The machine code executes where it executes (the
/// §6 lane convention); an unexecutable lane reports `None` answers.
///
/// # Errors
///
/// Returns [`ReleaseError::Io`] when the file cannot be read,
/// [`ReleaseError::Store`] when the bytes are not a release image, and
/// [`ReleaseError::Image`] when the link or an entry handle fails.
pub fn execute_artifact(path: &Path) -> Result<Vec<ReleaseAnswer>, ReleaseError> {
    let bytes = std::fs::read(path)
        .map_err(|error| ReleaseError::Io(format!("reading {}: {error}", path.display())))?;
    let release = Release::from_bytes(&bytes).map_err(|error| {
        ReleaseError::Image(format!(
            "{} does not reopen as a release image: {error}",
            path.display()
        ))
    })?;
    let mut image = dev_image_for(crate::run::host_isa())?;
    let link = link_release(&release, &mut image)?;
    let mut answers = Vec::with_capacity(link.bindings.len());
    for bound in &link.bindings {
        let handle = image
            .entry_handle(bound.binding.symbol)
            .map_err(|error| ReleaseError::Image(error.to_string()))?;
        answers.push(ReleaseAnswer {
            symbol: bound.binding.symbol,
            answer: host_answer(&handle),
        });
    }
    Ok(answers)
}

impl ReleaseExport {
    /// The report the command prints: the build lifecycle's answer (the
    /// same unit rows `smelt build` renders, at the release profile),
    /// then the export section.
    #[must_use]
    pub fn render(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "smelt build --release");
        let _ = writeln!(text, "units:  {}", self.units.len());
        for unit in &self.units {
            let _ = writeln!(text, "{}", crate::build::unit_line(unit));
        }
        let _ = writeln!(
            text,
            "generation {} committed{}",
            self.generation,
            if self.already_built {
                " (already built: the stored reads still explain the inputs)"
            } else {
                ""
            }
        );
        let _ = writeln!(text, "artifact: {}", self.artifact.display());
        let _ = writeln!(text, "ingots:  {}", self.ingot_count);
        let _ = writeln!(text, "bytes:   {}", self.bytes);
        let _ = writeln!(text, "uuid:    {}", self.uuid);
        match &self.mode {
            ExportMode::Cold { kernel_passes } => {
                let _ = writeln!(
                    text,
                    "export:  cold ({} pwritev {})",
                    kernel_passes,
                    if *kernel_passes == 1 {
                        "pass"
                    } else {
                        "passes"
                    }
                );
            }
            ExportMode::Incremental {
                pages_patched,
                bytes_patched,
                signature_pages_rehashed,
            } => {
                let _ = writeln!(
                    text,
                    "export:  incremental ({} {} patched, {} bytes moved; {} signature \
                     {} rehashed — the §2.5.6 release carries no code-signature section)",
                    pages_patched,
                    if *pages_patched == 1 { "page" } else { "pages" },
                    bytes_patched,
                    signature_pages_rehashed,
                    if *signature_pages_rehashed == 1 {
                        "page"
                    } else {
                        "pages"
                    }
                );
            }
        }
        text
    }
}

/// The emit store the released set reads from (§2.4.4, §2.4.5): the same
/// store the plugin's emit wrote — beside the arena, named by the
/// coordinator.
fn open_emit_store(root: &Path) -> Result<FileStore, ReleaseError> {
    let path = root.join("target/smelt/fallbacks.cas");
    FileStore::open(&path)
        .map_err(|error| ReleaseError::Store(format!("{}: {error}", path.display())))
}
