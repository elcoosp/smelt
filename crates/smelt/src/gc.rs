//! The `smelt gc` command: §1.4's root-scoped collection and §2.2.6's lease
//! protocol.
//!
//! > "collect CAS: roots = live commands' leases + checkout answers'
//! >  read-lists. size-tiered compaction ... keep only what roots reach;
//! >  copy on a lowered thread AFTER the command answers (never blocks a
//! >  build); retired segments unlinked after a grace period." (§1.4)
//!
//! > "Each live command writes `run/leases/<pid>.lease` = `{ generation,
//! >  roots: [Key] }` (its answer's read-list) at answer time, removes it
//! >  at exit; a stale lease (pid dead, verified by `kill(pid,0)`) is
//! >  reapable. GC roots = union of live leases + checkout answers."
//! > (§2.2.6)
//!
//! The decision layer is the cas gc core ([`smelt_cas::collect`],
//! [`smelt_cas::lease`]); this module is the command's real edge around
//! it, per the plan's placement rule (§0: existing cas cores wrapped with
//! the real I/O edge):
//!
//! * the records store (`target/smelt/records.cas`) is the store this
//!   command collects — the store where superseded generations
//!   accumulate per build (the driver's own note points the M4 gc row at
//!   them); the arena's content-deduped source blobs stay with the
//!   shared-mapping runtime's piece, like the multi-segment tips the cas
//!   gc module already defers;
//! * roots are the live leases' keys (scanned with a real `kill(pid, 0)`
//!   liveness probe, stale files reaped on the spot) plus the checkout
//!   answer of record: the certificate pointer and the latest generation
//!   record it names — a prior generation is exactly the superseded
//!   garbage the plan's gc reaps;
//! * the replaced tip segment is retired — written beside the store with
//!   its retirement stamp — and unlinked by a later gc once the grace
//!   period (§7 D-05: 60 s) has elapsed;
//! * the collection itself holds the store's `flock` only for its own
//!   rewrite (§2.2.1's protocol), so a concurrent build commits straight
//!   through — "never blocks a build" is the store's merge-on-commit
//!   contract, and this command holds nothing across it.

use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use smelt_cas::{Error, FileStore, Lease, LeaseScan, Retired, Store, reap};
use smelt_cas::{scan as lease_scan, unify as lease_unify};
use smelt_driver::{Certificate, DriverError, generation_certificate, generation_certificate_key};

/// The grace period a retired segment waits before its unlink (§7 D-05:
/// "60 s default").
pub const GRACE_SECS: u64 = 60;

/// The command's failure surface. Usage mistakes never reach here — the
/// parser refuses them first (§2.1's exit contract: 1 for command failure,
/// 3 for store corruption detected).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GcError {
    /// A filesystem path the command owns failed.
    Io(String),
    /// The records store refused an operation that is not corruption.
    Store(String),
    /// The store's bytes are torn or inconsistent: reported, never served
    /// (§3.6 invariant 5). The CLI maps this to exit 3.
    Corruption(String),
    /// The driver's records edge (the certificate chain) failed.
    Driver(String),
}

impl GcError {
    /// Whether the failure is store corruption: the §2.1 contract's exit-3
    /// class ("store corruption detected (never serve wrong bytes, INV-05)").
    #[must_use]
    pub fn is_corruption(&self) -> bool {
        matches!(self, Self::Corruption(_))
    }
}

impl fmt::Display for GcError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "{message}"),
            Self::Store(message) => write!(formatter, "the records store failed: {message}"),
            Self::Corruption(message) => {
                write!(formatter, "store corruption detected: {message}")
            }
            Self::Driver(message) => write!(formatter, "the records edge failed: {message}"),
        }
    }
}

impl std::error::Error for GcError {}

impl From<Error> for GcError {
    fn from(error: Error) -> Self {
        // INV-05's class, classified by the store error itself so this
        // edge and the driver edge agree on exactly which bytes count.
        if error.is_corruption() {
            Self::Corruption(error.to_string())
        } else {
            Self::Store(error.to_string())
        }
    }
}

impl From<DriverError> for GcError {
    fn from(error: DriverError) -> Self {
        match error {
            // The typed store error keeps its §2.1 exit-3 class through
            // the driver edge (`DriverError::Store`, INV-05); the gc
            // command drives the driver's certificate chain, so a torn
            // store reached through it must still report corruption.
            DriverError::Store(store) if store.is_corruption() => {
                Self::Corruption(store.to_string())
            }
            other => Self::Driver(other.to_string()),
        }
    }
}

fn io_failure(what: &str, error: &std::io::Error) -> GcError {
    GcError::Io(format!("{what}: {error}"))
}

/// The lease directory §2.2.6 names: `run/leases/` under the root's
/// `target/smelt` store directory — `run/leases/<pid>.lease` per command.
#[must_use]
pub fn leases_dir(root: &Path) -> PathBuf {
    root.join("target/smelt/run/leases")
}

/// The real liveness probe §2.2.6 names: `kill(pid, 0)`. Signal 0 changes
/// nothing; `ESRCH` says the pid is dead, `EPERM` says it lives under
/// another uid — only a dead pid is stale.
fn pid_alive(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    // SAFETY: `kill` reads only its two arguments; signal 0 performs the
    // existence probe the plan names and changes no process state.
    let sent = unsafe { libc::kill(raw, 0) };
    sent == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The checkout answer of record (§2.2.6's "checkout answers"): the
/// generation the records store committed and the latest generation
/// record's key — `None` before the first build.
///
/// # Errors
///
/// Returns [`GcError`] when the records edge fails or the store's bytes
/// are corrupt.
pub fn checkout_answer(root: &Path) -> Result<Option<(u64, smelt_cas::Key)>, GcError> {
    let records_path = root.join("target/smelt/records.cas");
    if !records_path.exists() {
        return Ok(None);
    }
    let Some(certificate) = generation_certificate(root)? else {
        return Ok(None);
    };
    let store = FileStore::open(&records_path)?;
    Ok(Some((store.generation(), certificate.latest)))
}

/// The answer-time lease write (§2.2.6): hold the command's answer of
/// record under the process's pid and remove it at exit. The guard is the
/// protocol's whole write side — every command that answers from a
/// generation holds one across its answer's lifetime.
#[derive(Debug)]
pub struct LeaseGuard {
    path: PathBuf,
}

impl LeaseGuard {
    /// Write `run/leases/<pid>.lease` for this process: the plan's
    /// `{ generation, roots }` body under the pid's file name.
    ///
    /// # Errors
    ///
    /// Returns [`GcError::Io`] when the lease directory or file cannot be
    /// written.
    pub fn hold_at(
        root: &Path,
        generation: u64,
        roots: Vec<smelt_cas::Key>,
    ) -> Result<Self, GcError> {
        let pid = std::process::id();
        let lease = Lease {
            pid,
            generation,
            roots,
        };
        let dir = leases_dir(root);
        std::fs::create_dir_all(&dir)
            .map_err(|error| io_failure("the lease dir failed", &error))?;
        let path = dir.join(format!("{pid}.lease"));
        std::fs::write(&path, lease.encode())
            .map_err(|error| io_failure("the lease file failed", &error))?;
        Ok(Self { path })
    }

    /// Hold the command's answer lease: the generation and record key of
    /// record, resolved here so every command leases the same thing. A
    /// root with no committed answer leases nothing (`None`).
    ///
    /// # Errors
    ///
    /// Returns [`GcError`] when the answer's records edge fails.
    pub fn hold_answer(root: &Path) -> Result<Option<Self>, GcError> {
        let Some((generation, answer)) = checkout_answer(root)? else {
            return Ok(None);
        };
        Self::hold_at(root, generation, vec![answer]).map(Some)
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        // §2.2.6: "removes it at exit" — the guard's drop is the exit.
        let _ = std::fs::remove_file(&self.path);
    }
}

/// How much grace the command grants retired segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcLimits {
    /// Retired segments younger than this stay; older ones unlink (D-05).
    pub grace: Duration,
}

impl Default for GcLimits {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(GRACE_SECS),
        }
    }
}

/// What one `smelt gc` answered: the lease scan, the collection's counts,
/// and the retire edge's bookkeeping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcReport {
    /// Live leases whose roots joined the collection's.
    pub leases_live: usize,
    /// Stale leases reaped: the file is unlinked, the roots ignored.
    pub leases_stale: usize,
    /// Leases whose bytes refused to decode: reported, never guessed,
    /// left for their writer to clean up.
    pub leases_refused: usize,
    /// Root keys the collection kept through (leases + the answer of
    /// record).
    pub roots: usize,
    /// Records still committed after the collection.
    pub kept: usize,
    /// Committed records the collection dropped.
    pub collected: usize,
    /// Bytes reclaimed from the store file.
    pub reclaimed: usize,
    /// Retired segment files unlinked after their grace period.
    pub retired_unlinked: usize,
    /// Retired segment files still within their grace period.
    pub retired_pending: usize,
    /// The records store's generation after the command.
    pub generation: u64,
}

impl GcReport {
    /// The text the command prints.
    #[must_use]
    pub fn render(&self, root: &Path) -> String {
        let mut text = String::new();
        let _ = writeln!(text, "smelt gc {}", root.display());
        let _ = writeln!(
            text,
            "leases: {} live, {} stale reaped, {} refused",
            self.leases_live, self.leases_stale, self.leases_refused
        );
        let _ = writeln!(text, "roots: {}", self.roots);
        let _ = writeln!(
            text,
            "records: kept {}, collected {}, reclaimed {} bytes",
            self.kept, self.collected, self.reclaimed
        );
        let _ = writeln!(
            text,
            "retired: {} unlinked, {} within grace",
            self.retired_unlinked, self.retired_pending
        );
        let _ = writeln!(text, "generation {}", self.generation);
        text
    }
}

/// Run `smelt gc` over an explicit root with explicit limits.
///
/// # Errors
///
/// Returns [`GcError::Corruption`] when the store's bytes are torn or the
/// head carries no verifying slot (§2.1's exit-3 class), [`GcError::Store`]
/// for the collection's own failures, [`GcError::Driver`] for the
/// certificate chain, and [`GcError::Io`] for the lease and retire edges.
pub fn run_with(root: &Path, limits: GcLimits) -> Result<GcReport, GcError> {
    let smelt_dir = root.join("target/smelt");
    let records_path = smelt_dir.join("records.cas");

    // The retire edge first: segments retired by earlier collections whose
    // grace period has elapsed unlink now. The cas `reap` decision decides
    // which — the survivors stay in the decision set, every other file
    // unlinks.
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0_u128, |elapsed| elapsed.as_nanos()),
    )
    .unwrap_or(u64::MAX);
    let grace = u64::try_from(limits.grace.as_nanos()).unwrap_or(GRACE_SECS * 1_000_000_000);
    let files = retired_files(&smelt_dir)?;
    let mut decision: Vec<Retired> = files.iter().map(|(segment, _)| *segment).collect();
    let unlinked = reap(&mut decision, now, grace);
    for (segment, path) in &files {
        if decision
            .iter()
            .all(|kept| kept.retired_at != segment.retired_at)
        {
            let _ = std::fs::remove_file(path);
        }
    }
    let (retired_unlinked, retired_pending) = (unlinked, decision.len());

    // The lease scan (§2.2.6): real liveness, stale files reaped, refused
    // leases reported and left alone.
    let scan = scan_leases(root)?;
    for pid in &scan.stale {
        let _ = std::fs::remove_file(leases_dir(root).join(format!("{pid}.lease")));
    }
    let lease_counts = (scan.live.len(), scan.stale.len(), scan.refused.len());
    let zero_work = GcReport {
        leases_live: lease_counts.0,
        leases_stale: lease_counts.1,
        leases_refused: lease_counts.2,
        retired_unlinked,
        retired_pending,
        ..GcReport::default()
    };

    // The store must exist and carry a committed generation: the driver
    // writes records.cas only through §2.2.1's flip, so a file whose head
    // verifies no slot is a clobbered store — corruption, reported, never
    // collected from (§3.6 invariant 5).
    if !records_path.exists() {
        return Ok(zero_work);
    }
    let mut store = FileStore::open(&records_path)?;
    if store.generation() == 0 {
        return Err(GcError::Corruption(
            "the records head carries no verifying slot".to_owned(),
        ));
    }

    // The checkout answers (§2.2.6): the certificate pointer and the
    // answer of record it names. No certificate for this root means the
    // answer of record is unknown — the command answers zero work rather
    // than collect against roots it cannot name.
    if generation_certificate(root)?.is_none() {
        return Ok(zero_work);
    }
    let leased = lease_unify(&scan);
    let cert_key = generation_certificate_key(root);
    let roots: Vec<smelt_cas::Key> = leased.keys().chain(std::iter::once(cert_key)).collect();

    // The collection (§1.4): keep only what the roots reach, in one
    // locked fresh-read-collect-write step ([`FileStore::collect_persist`]
    // — the §2.2.1 protocol's shape, so a concurrent build's commit joins
    // the fresh set and the answer of record is re-resolved inside the
    // lock from the certificate body it names). The pre-collection bytes
    // are the retiring segment; they are preserved beside the store when
    // the rewrite actually reclaims, and a later gc unlinks them after
    // the grace period.
    let retiring = std::fs::read(&records_path)
        .map_err(|error| io_failure("the records read failed", &error))?;
    // The expansion: the certificate pointer's body names the answer of
    // record — the one generation record a quiet collection keeps; every
    // earlier one is the plan's superseded garbage. A lease's roots are
    // direct record keys: nothing to expand. The closure owns its key.
    let expand = move |key: smelt_cas::Key, record: Option<(u16, Vec<u8>)>| {
        if key == cert_key {
            match record {
                Some((_, bytes)) => Certificate::decode(&bytes)
                    .map(|fresh| vec![fresh.latest])
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        }
    };
    let collected = store.collect_persist(&roots, &expand)?;
    if collected.reclaimed > 0 {
        let path = smelt_dir.join(format!("records.cas.retired-{now}"));
        std::fs::write(&path, &retiring)
            .map_err(|error| io_failure("the retired segment failed", &error))?;
    }

    Ok(GcReport {
        leases_live: lease_counts.0,
        leases_stale: lease_counts.1,
        leases_refused: lease_counts.2,
        roots: roots.len(),
        kept: collected.kept,
        collected: collected.collected,
        reclaimed: collected.reclaimed,
        retired_unlinked,
        retired_pending,
        generation: store.generation(),
    })
}

/// Run a dry-run of `smelt gc` over an explicit root with explicit limits:
/// the same report numbers `run_with` computes, reaping nothing. The lease
/// scan and retired-segment decision are read-only; the collection's
/// `kept`/`collected`/`reclaimed` counts come from running the same
/// `collect_persist` step on a temporary copy of the store, leaving the
/// real store (and every other file under the root) untouched.
///
/// # Errors
///
/// Returns [`GcError`] as [`run_with`].
pub fn dry_run_with(root: &Path, limits: GcLimits) -> Result<GcReport, GcError> {
    let smelt_dir = root.join("target/smelt");
    let records_path = smelt_dir.join("records.cas");

    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0_u128, |elapsed| elapsed.as_nanos()),
    )
    .unwrap_or(u64::MAX);
    let grace = u64::try_from(limits.grace.as_nanos()).unwrap_or(GRACE_SECS * 1_000_000_000);
    let files = retired_files(&smelt_dir)?;
    let mut decision: Vec<Retired> = files.iter().map(|(segment, _)| *segment).collect();
    let unlinked = reap(&mut decision, now, grace);
    let (retired_unlinked, retired_pending) = (unlinked, decision.len());

    let scan = scan_leases(root)?;
    let lease_counts = (scan.live.len(), scan.stale.len(), scan.refused.len());
    let zero_work = GcReport {
        leases_live: lease_counts.0,
        leases_stale: lease_counts.1,
        leases_refused: lease_counts.2,
        retired_unlinked,
        retired_pending,
        ..GcReport::default()
    };

    if !records_path.exists() {
        return Ok(zero_work);
    }
    let store = FileStore::open(&records_path)?;
    if store.generation() == 0 {
        return Err(GcError::Corruption(
            "the records head carries no verifying slot".to_owned(),
        ));
    }
    if generation_certificate(root)?.is_none() {
        return Ok(zero_work);
    }
    let leased = lease_unify(&scan);
    let cert_key = generation_certificate_key(root);
    let roots: Vec<smelt_cas::Key> = leased.keys().chain(std::iter::once(cert_key)).collect();

    // The same collection step against a temporary copy of the store: the
    // numbers match `run_with` without modifying the checkout's store.
    let scratch =
        std::env::temp_dir().join(format!("smelt-gc-dry-{}-{now}.cas", std::process::id()));
    std::fs::copy(&records_path, &scratch)
        .map_err(|error| io_failure("the dry-run store copy failed", &error))?;
    let expand = move |key: smelt_cas::Key, record: Option<(u16, Vec<u8>)>| {
        if key == cert_key {
            match record {
                Some((_, bytes)) => Certificate::decode(&bytes)
                    .map(|fresh| vec![fresh.latest])
                    .unwrap_or_default(),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        }
    };
    let collection = (|| {
        let mut copy = FileStore::open(&scratch)?;
        copy.collect_persist(&roots, &expand)
    })();
    let _ = std::fs::remove_file(&scratch);
    let collected = collection?;

    Ok(GcReport {
        leases_live: lease_counts.0,
        leases_stale: lease_counts.1,
        leases_refused: lease_counts.2,
        roots: roots.len(),
        kept: collected.kept,
        collected: collected.collected,
        reclaimed: collected.reclaimed,
        retired_unlinked,
        retired_pending,
        generation: store.generation(),
    })
}

/// Run a dry-run of `smelt gc` over an explicit root with the default
/// limits, rendered as the command's report text.
///
/// # Errors
///
/// Returns [`GcError`] as [`dry_run_with`].
pub fn dry_run_at(root: &Path) -> Result<String, GcError> {
    dry_run_with(root, GcLimits::default()).map(|report| report.render(root))
}

/// Run a dry-run of `smelt gc` over the working directory.
///
/// # Errors
///
/// Returns [`GcError`] as [`dry_run_with`].
pub fn dry_run() -> Result<String, GcError> {
    let root = std::env::current_dir()
        .map_err(|error| io_failure("the working directory is unreadable", &error))?;
    dry_run_at(&root)
}

/// Run `smelt gc` over an explicit root with the plan's default limits
/// (§7 D-05's 60 s grace), rendered as the command's report text.
///
/// # Errors
///
/// Returns [`GcError`] as [`run_with`].
pub fn run_at(root: &Path) -> Result<String, GcError> {
    run_with(root, GcLimits::default()).map(|report| report.render(root))
}

/// Run `smelt gc` over the working directory (the argv entry).
///
/// # Errors
///
/// Returns [`GcError`] as [`run_with`].
pub fn run() -> Result<String, GcError> {
    let root = std::env::current_dir()
        .map_err(|error| io_failure("the working directory is unreadable", &error))?;
    run_at(&root)
}

/// Scan the lease directory against the real liveness probe. A missing
/// directory scans as no leases — nothing has answered under this root.
fn scan_leases(root: &Path) -> Result<LeaseScan, GcError> {
    let dir = leases_dir(root);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(LeaseScan::default());
    };
    let mut named: Vec<(u32, Vec<u8>)> = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| io_failure("the lease dir failed", &error))?
            .path();
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(pid) = stem.parse::<u32>() else {
            continue;
        };
        let bytes =
            std::fs::read(&path).map_err(|error| io_failure("the lease read failed", &error))?;
        named.push((pid, bytes));
    }
    let borrowed: Vec<(u32, &[u8])> = named
        .iter()
        .map(|(pid, bytes)| (*pid, bytes.as_slice()))
        .collect();
    Ok(lease_scan(borrowed, &pid_alive))
}

/// The retired segment files beside the records store, parsed from their
/// `records.cas.retired-<nanos>` names into the cas decision's shape.
fn retired_files(smelt_dir: &Path) -> Result<Vec<(Retired, PathBuf)>, GcError> {
    let Ok(entries) = std::fs::read_dir(smelt_dir) else {
        return Ok(Vec::new());
    };
    let mut retired = Vec::new();
    for entry in entries {
        let path = entry
            .map_err(|error| io_failure("the store dir failed", &error))?
            .path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(stamp) = name.strip_prefix("records.cas.retired-") else {
            continue;
        };
        let Ok(retired_at) = stamp.parse::<u64>() else {
            continue;
        };
        let bytes = std::fs::metadata(&path).map_or(0_u64, |meta| meta.len());
        retired.push((
            Retired {
                seg_id: 0,
                bytes,
                retired_at,
            },
            path,
        ));
    }
    Ok(retired)
}

#[cfg(test)]
mod tests {
    use super::{DriverError, Error, GcError};

    // §2.1's exit-3 class must survive both conversion edges the gc
    // command owns: the store error's own class (INV-05) and the typed
    // store error the driver now carries (`DriverError::Store`).
    #[test]
    fn a_typed_store_error_classified_by_the_store_itself() {
        assert!(matches!(GcError::from(Error::Torn), GcError::Corruption(_)));
        assert!(matches!(GcError::from(Error::Full), GcError::Store(_)));
    }

    #[test]
    fn a_corruption_through_the_driver_edge_still_reports_corruption() {
        let corruption = GcError::from(DriverError::Store(Error::WrongBytes));
        assert!(corruption.is_corruption());
        assert!(
            !GcError::from(DriverError::Worker("job refused".to_owned())).is_corruption(),
            "a worker refusal is a command failure, not corruption"
        );
    }
}
