//! The plugin's CAS handle and fallback-record edge (§2.4.1, D-03).
//!
//! §2.4.1: "the coordinator sets `SMELT_CAS=<arena path>` in the worker
//! env; the plugin reopens the mapping once into a process-global
//! `Arc<SharedCas>` outside session globals (INV-08)." The reopen is
//! process-global: the path is resolved once per process through a
//! `OnceLock`, and every session's backend reads through it — nothing
//! session-scoped holds the handle.
//!
//! The fallback record (§2.4.5 "the plugin records the reason") is the
//! other edge this module owns: the coordinator names the records store
//! via `SMELT_FALLBACKS`, and the plugin writes one cas
//! [`FallbackRecord`] per crate it declines under
//! [`plugin_fallback_key`]. The driver consults the same key before
//! honoring a re-invocation — an unrecorded fallback is refused, never
//! served (INV-01).
//!
//! The third edge is the W08 serve journal: when the backend's metadata
//! bridge serves a dependency's bytes out of the `SMELT_CAS` mapping, it
//! journals the serve under [`metadata_serve_key`] — the cross-process
//! evidence that the session's metadata read came from the CAS mapping
//! and never from disk (the worker cannot carry the bridge's reads over
//! the pipe; the plugin is dlopen'd inside rustc).
//!
//! [`FallbackRecord`]: smelt_cas::FallbackRecord
//! [`plugin_fallback_key`]: smelt_cas::plugin_fallback_key
//! [`metadata_serve_key`]: smelt_cas::metadata_serve_key

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use smelt_cas::{
    CrateIngotIndex, Error, FallbackRecord, FileStore, IdentityRecord, Ingot, Key, MixedEmitRecord,
    SelectionRecord, Store, Tag, crate_identity_key, crate_ingot_index_key,
    crate_ingot_write_count_key, harness_selection_key, metadata_serve_count_key,
    metadata_serve_key, mixed_emit_count_key, mixed_emit_key, plugin_fallback_count_key,
    plugin_fallback_key, selection_key,
};

use crate::forge::CrateIngots;

/// The arena path the coordinator handed this process (§2.4.1: the
/// coordinator sets `SMELT_CAS=<arena path>`). Resolved once, process
/// global; `None` when the process was not spawned by the pool.
#[must_use]
pub fn arena_path() -> Option<&'static PathBuf> {
    static ARENA: OnceLock<Option<PathBuf>> = OnceLock::new();
    ARENA
        .get_or_init(|| std::env::var_os("SMELT_CAS").map(PathBuf::from))
        .as_ref()
}

/// The records store the coordinator names for the fallback record
/// (§2.4.5). Resolved once, process global.
#[must_use]
pub fn fallbacks_path() -> Option<&'static PathBuf> {
    static FALLBACKS: OnceLock<Option<PathBuf>> = OnceLock::new();
    FALLBACKS
        .get_or_init(|| std::env::var_os("SMELT_FALLBACKS").map(PathBuf::from))
        .as_ref()
}

/// The cross-process write lock every plugin store commit takes
/// (§2.3.6): the two-phase pool runs P-class front-end sessions
/// concurrently, and two processes committing a snapshot-per-commit
/// store would each append their own live-set image — the second
/// commit's snapshot replaces the first's records, and a fallback
/// reason (INV-01) or an ingot index the other session wrote is lost.
/// The lock is an exclusive `flock(2)` on a sibling `<store>.lock` file
/// spanning open → insert → commit → flush, so serialized commits each
/// carry the records their predecessors landed.
struct CommitLock(libc::c_int);

impl CommitLock {
    /// Acquire the exclusive lock on `store`'s sibling lock file,
    /// creating the file when missing. Blocking: a concurrent front-end's
    /// commit is milliseconds of work, and the session cannot proceed
    /// without its record landing.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic when the lock file cannot be opened or the
    /// lock cannot be taken.
    fn acquire(store: &Path) -> Result<Self, String> {
        let mut lock_path = store.as_os_str().to_os_string();
        lock_path.push(".lock");
        let lock_path = PathBuf::from(lock_path);
        // `open(2)` takes a NUL-terminated C string: the path crosses the
        // FFI as a `CString`, never as a bare byte slice — an unterminated
        // buffer's open reads past the path and fails intermittently
        // (W37's plugin-default builds exercise this lock on every lib
        // unit, which is how the latent shape surfaced).
        let c_path =
            std::ffi::CString::new(lock_path.as_os_str().as_encoded_bytes()).map_err(|_| {
                format!(
                    "{}: the commit lock path carries a NUL",
                    lock_path.display()
                )
            })?;
        // SAFETY: `open(2)` with O_CREAT|O_RDWR on a NUL-terminated path;
        // the descriptor is stored and closed in `Drop`. No invariants are
        // involved.
        let fd = unsafe { libc::open(c_path.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600) };
        if fd < 0 {
            let errno = std::io::Error::last_os_error();
            return Err(format!(
                "{}: the commit lock failed to open: {errno}",
                lock_path.display()
            ));
        }
        // SAFETY: `flock(2)` applies to the descriptor acquired above and
        // is released in `Drop`; no invariants are involved.
        let locked = unsafe { libc::flock(fd, libc::LOCK_EX) };
        if locked != 0 {
            // SAFETY: the descriptor this call owns, closed before the
            // error returns.
            unsafe { libc::close(fd) };
            return Err(format!(
                "{}: the commit lock failed to take",
                lock_path.display()
            ));
        }
        Ok(Self(fd))
    }
}

impl Drop for CommitLock {
    fn drop(&mut self) {
        // SAFETY: the descriptor this lock owns is released exactly once,
        // on drop.
        unsafe {
            libc::flock(self.0, libc::LOCK_UN);
            libc::close(self.0);
        }
    }
}

/// The env-edge commit the five plugin record paths share: take the
/// store's cross-process commit lock, open or recreate the store (the
/// same torn-file recovery the coordinator applies, §3.6 invariant 5),
/// run the record write, and drop the lock. The closure's `open →
/// insert → commit → flush` stays inside the lock, so two concurrent
/// front-end sessions' commits serialize with each carrying the other's
/// records.
///
/// # Errors
///
/// Returns the lock's or the store's failure, rendered with its context.
fn commit_locked(
    path: &Path,
    write: impl FnOnce(&mut FileStore) -> Result<(), String>,
) -> Result<(), String> {
    let _lock = CommitLock::acquire(path)?;
    let mut store = open_or_create(path)?;
    write(&mut store)
}

/// Write the per-crate fallback record into `store` under
/// [`plugin_fallback_key`] (§2.4.5 "the plugin records the reason"). The
/// record is the cas core's frame with an empty unit list: the *reason*
/// is what this record carries; unit assignment stays the coordinator's
/// `drive_fallback` business (W12/W15 wire the indices when Forge emits
/// real ingots).
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn record_fallback_at(store: &mut FileStore, crate_name: &str) -> Result<(), String> {
    insert_fallback_at(store, crate_name)?;
    store
        .commit()
        .map_err(|error| format!("the fallback record failed to commit: {error}"))?;
    store
        .flush()
        .map_err(|error| format!("the fallback record failed to flush: {error}"))
}

/// Stage the fallback record and its running count without committing
/// (W121's single-transaction session store).
fn insert_fallback_at(store: &mut FileStore, crate_name: &str) -> Result<(), String> {
    let record = FallbackRecord { units: Vec::new() }
        .encode()
        .map_err(|error| format!("the fallback record failed to encode: {error}"))?;
    store
        .insert(
            plugin_fallback_key(crate_name),
            Tag::Fallback.pack(false),
            &record,
        )
        .map_err(|error| format!("the fallback record failed to insert: {error}"))?;
    bump_count_at(store, &plugin_fallback_count_key(crate_name))
}

/// The env-edge wrapper the backend's `codegen_crate` calls: resolve
/// `SMELT_FALLBACKS`, open or recreate the store (the same torn-file
/// recovery the coordinator applies, §3.6 invariant 5), and write the
/// crate's record.
///
/// # Errors
///
/// Returns a diagnostic naming the missing variable or the store's
/// failure.
pub fn record_fallback(crate_name: &str) -> Result<(), String> {
    let path = fallbacks_path().ok_or_else(|| {
        "smelt-codegen: SMELT_FALLBACKS is not set; the coordinator names the records store"
            .to_owned()
    })?;
    commit_locked(path, |store| record_fallback_at(store, crate_name))
}

/// Write the crate's compile-identity record into `store` (§2.4.2, W10b):
/// the sorted per-item compile-key set under [`crate_identity_key`], no
/// item names and no item order — a rename or a reorder must read as
/// unchanged (INV-04), and a behaviour edit shows as exactly the changed
/// keys. A new derivation replaces the old one: the address is per-crate,
/// not content-addressed.
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn record_identity_at(
    store: &mut FileStore,
    crate_name: &str,
    record: &IdentityRecord,
) -> Result<(), String> {
    insert_identity_at(store, crate_name, record)?;
    store
        .commit()
        .map_err(|error| format!("the identity record failed to commit: {error}"))?;
    store
        .flush()
        .map_err(|error| format!("the identity record failed to flush: {error}"))
}

/// Stage the identity record without committing (W121's single-transaction
/// session store).
fn insert_identity_at(
    store: &mut FileStore,
    crate_name: &str,
    record: &IdentityRecord,
) -> Result<(), String> {
    let encoded = record
        .encode()
        .map_err(|error| format!("the identity record failed to encode: {error}"))?;
    store
        .insert(
            crate_identity_key(crate_name),
            Tag::Identity.pack(false),
            &encoded,
        )
        .map_err(|error| format!("the identity record failed to insert: {error}"))
}

/// The env-edge wrapper the backend's `codegen_crate` calls: resolve
/// `SMELT_FALLBACKS`, open or recreate the store (the same torn-file
/// recovery `record_fallback` applies, §3.6 invariant 5), and write the
/// crate's identity record.
///
/// # Errors
///
/// Returns a diagnostic naming the missing variable or the store's
/// failure.
pub fn record_identity(crate_name: &str, record: &IdentityRecord) -> Result<(), String> {
    let path = fallbacks_path().ok_or_else(|| {
        "smelt-codegen: SMELT_FALLBACKS is not set; the coordinator names the records store"
            .to_owned()
    })?;
    commit_locked(path, |store| record_identity_at(store, crate_name, record))
}

/// Write the crate's behaviour-selection record into `store` (§2.4.2,
/// W26): the per-body compile-key→`CodeId` bindings and the per-`#[test]`
/// entered-code sets under the session kind's key — the lib sessions'
/// records under [`selection_key`] (the changed set's current side) and a
/// `--test` harness session's record under [`harness_selection_key`] (its
/// bindings fold the `cfg(test)` items, so it must never ride the lib
/// record's key the next run diffs against). No item names in the
/// identities and no item order (INV-04) — a rename or a reorder must
/// read as unchanged, and a behaviour edit shows as exactly the changed
/// bindings. A new derivation replaces the old one: the address is
/// per-crate, not content-addressed.
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn record_selection_at(
    store: &mut FileStore,
    crate_name: &str,
    record: &SelectionRecord,
    harness: bool,
) -> Result<(), String> {
    insert_selection_at(store, crate_name, record, harness)?;
    store
        .commit()
        .map_err(|error| format!("the selection record failed to commit: {error}"))?;
    store
        .flush()
        .map_err(|error| format!("the selection record failed to flush: {error}"))
}

/// Stage the selection record without committing (W121's single-transaction
/// session store).
fn insert_selection_at(
    store: &mut FileStore,
    crate_name: &str,
    record: &SelectionRecord,
    harness: bool,
) -> Result<(), String> {
    let encoded = record
        .encode()
        .map_err(|error| format!("the selection record failed to encode: {error}"))?;
    let key = if harness {
        harness_selection_key(crate_name)
    } else {
        selection_key(crate_name)
    };
    store
        .insert(key, Tag::Selection.pack(false), &encoded)
        .map_err(|error| format!("the selection record failed to insert: {error}"))
}

/// The env-edge wrapper the backend's `codegen_crate` calls: resolve
/// `SMELT_FALLBACKS`, open or recreate the store (the same torn-file
/// recovery `record_fallback` applies, §3.6 invariant 5), and write the
/// crate's selection record under the session kind's key.
///
/// # Errors
///
/// Returns a diagnostic naming the missing variable or the store's
/// failure.
pub fn record_selection(
    crate_name: &str,
    record: &SelectionRecord,
    harness: bool,
) -> Result<(), String> {
    let path = fallbacks_path().ok_or_else(|| {
        "smelt-codegen: SMELT_FALLBACKS is not set; the coordinator names the records store"
            .to_owned()
    })?;
    commit_locked(path, |store| {
        record_selection_at(store, crate_name, record, harness)
    })
}

/// The selection record the plugin last derived for `crate_name` from
/// `store`, or `None` when the crate carries none.
///
/// # Errors
///
/// Returns the store's read failure; a missing store reads as `Ok(None)`.
pub fn selection_record_at(
    store: &FileStore,
    crate_name: &str,
) -> Result<Option<SelectionRecord>, String> {
    let Some((_, bytes)) = store
        .get(&selection_key(crate_name))
        .map_err(|error| format!("the selection record failed to read: {error}"))?
    else {
        return Ok(None);
    };
    SelectionRecord::decode(&bytes)
        .map(Some)
        .map_err(|error| format!("the selection record failed to decode: {error}"))
}

/// The selection record another crate's session committed for
/// `crate_name`, read from the store the coordinator named — the edge a
/// dependent crate's entered-closure walk resolves its cross-crate
/// callees through (§2.4.2/W26: the identities are computed from CAS,
/// never guessed). A missing store or an absent record reads as `None`.
///
/// # Errors
///
/// Returns the read's failure, rendered with its context.
pub fn read_selection(crate_name: &str) -> Result<Option<SelectionRecord>, String> {
    let Some(path) = fallbacks_path() else {
        return Ok(None);
    };
    if !path.exists() {
        return Ok(None);
    }
    let Ok(store) = FileStore::open(path) else {
        return Ok(None);
    };
    selection_record_at(&store, crate_name)
}

/// Write the crate's W12 ingot set into `store` (§2.4.4): one `Tag::Ingot`
/// record per emitted body, keyed by the ingot's own §2.4.2 compile key
/// (the header vouches for it, INV-01), plus the crate's `Tag::IngotIndex`
/// under [`crate_ingot_index_key`] — the sorted key set the acceptance and
/// the coordinator read. A new derivation replaces the index; the ingot
/// records themselves are content-keyed, so a re-emission of the same
/// body writes the same bytes at the same address.
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn record_ingots_at(
    store: &mut FileStore,
    crate_name: &str,
    ingots: &CrateIngots,
) -> Result<(), String> {
    insert_ingots_at(store, crate_name, ingots)?;
    store
        .commit()
        .map_err(|error| format!("the ingot records failed to commit: {error}"))?;
    store
        .flush()
        .map_err(|error| format!("the ingot records failed to flush: {error}"))
}

/// Stage the ingot records, the crate's index, and the emit counter without
/// committing (W121's single-transaction session store).
fn insert_ingots_at(
    store: &mut FileStore,
    crate_name: &str,
    ingots: &CrateIngots,
) -> Result<(), String> {
    for (key, ingot) in ingots.ingots() {
        store
            .insert(*key, Tag::Ingot.pack(false), &ingot.to_bytes())
            .map_err(|error| format!("the ingot record failed to insert: {error}"))?;
    }
    let index = CrateIngotIndex::new(ingots.ingots().iter().map(|(key, _)| *key).collect());
    let encoded = index
        .encode()
        .map_err(|error| format!("the ingot index failed to encode: {error}"))?;
    store
        .insert(
            crate_ingot_index_key(crate_name),
            Tag::IngotIndex.pack(false),
            &encoded,
        )
        .map_err(|error| format!("the ingot index failed to insert: {error}"))?;
    bump_count_at(store, &crate_ingot_write_count_key(crate_name))
}

/// The env-edge wrapper the backend's `codegen_crate` calls: resolve
/// `SMELT_FALLBACKS`, open or recreate the store (the same torn-file
/// recovery `record_fallback` applies, §3.6 invariant 5), and write the
/// crate's ingot set.
///
/// # Errors
///
/// Returns a diagnostic naming the missing variable or the store's
/// failure.
pub fn record_ingots(crate_name: &str, ingots: &CrateIngots) -> Result<(), String> {
    let path = fallbacks_path().ok_or_else(|| {
        "smelt-codegen: SMELT_FALLBACKS is not set; the coordinator names the records store"
            .to_owned()
    })?;
    commit_locked(path, |store| record_ingots_at(store, crate_name, ingots))
}

/// The prior emit's evidence store, opened ONCE for the derivation (W50
/// NOUN B's selective retention): the derivation consults it per body,
/// and one read view serves the whole walk — a per-body re-open would
/// ride the structural open walk per body and turn the warm cycle into
/// the store-open cost the W45 resident path eliminated. `None` when the
/// coordinator named no store or the open failed torn: the caller
/// re-derives everything, never serves a wrong byte (INV-01).
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn prior_ingot_store() -> Result<Option<FileStore>, String> {
    let Some(path) = fallbacks_path() else {
        return Ok(None);
    };
    // W50 NOUN A: the open's own wall rides the session clock as its own
    // row — the derivation's read view is the whole store's ingest (read +
    // index), and the warm cycle's decomposition needs the open/walk split
    // to name where the span went.
    let open_started = std::time::Instant::now();
    let opened = (|| {
        for attempt in 0..=2 {
            match FileStore::open(path) {
                Ok(store) => return Ok(Some(store)),
                Err(Error::Torn) if attempt < 2 => {
                    std::thread::sleep(std::time::Duration::from_millis(
                        20 * u64::try_from(attempt + 1).unwrap_or(1),
                    ));
                }
                Err(error) => return Err(format!("the evidence store failed to open: {error}")),
            }
        }
        Ok(None)
    })();
    smelt_cas::session_clock::note("prior_store_open", open_started);
    opened
}

/// The per-session evidence store (W121): ONE open serves the retention's
/// prior reads and every record the attempt writes — identity, selection,
/// fallback, ingot set, and covered/mixed emit — landed in one locked
/// commit+flush. The W55 warm cycle measured each record path opening the
/// whole ~93 MB records store (full file read + index rebuild) and the six
/// opens per leaf attempt were ~45 % of its FE evidence span; the prior
/// read view is the same store's, and the final `FileStore::flush` adopts
/// any concurrent writer's tail before the delta lands (§2.2.1), so the
/// single transaction keeps the cross-process merge the per-record
/// `CommitLock` gave.
pub struct SessionStore {
    path: PathBuf,
    store: FileStore,
}

impl SessionStore {
    /// Open the session's evidence store when the coordinator named one:
    /// the same torn-file retry the prior-store read used, one
    /// `prior_store_open` clock row. `Ok(None)` when `SMELT_FALLBACKS` is
    /// unset; the caller then falls back to the per-record env edge.
    ///
    /// # Errors
    ///
    /// Returns the store's failure rendered with its context.
    pub fn open() -> Result<Option<Self>, String> {
        let Some(path) = fallbacks_path() else {
            return Ok(None);
        };
        let open_started = std::time::Instant::now();
        let opened = (|| {
            for attempt in 0..=2 {
                match FileStore::open(path) {
                    Ok(store) => {
                        return Ok(Some(Self {
                            path: path.clone(),
                            store,
                        }));
                    }
                    Err(Error::Torn) if attempt < 2 => {
                        std::thread::sleep(std::time::Duration::from_millis(
                            20 * u64::try_from(attempt + 1).unwrap_or(1),
                        ));
                    }
                    Err(error) => {
                        return Err(format!("the evidence store failed to open: {error}"));
                    }
                }
            }
            Ok(None)
        })();
        smelt_cas::session_clock::note("prior_store_open", open_started);
        opened
    }

    /// The prior emit's bytes at `key` through this session's one view.
    #[must_use]
    pub fn prior(&self, key: &Key) -> Option<Vec<u8>> {
        self.store
            .get(key)
            .ok()
            .flatten()
            .map(|(_tag, bytes)| bytes)
    }

    /// Stage the crate's identity record.
    ///
    /// # Errors
    ///
    /// Returns the encode or insert failure.
    pub fn insert_identity(
        &mut self,
        crate_name: &str,
        record: &IdentityRecord,
    ) -> Result<(), String> {
        insert_identity_at(&mut self.store, crate_name, record)
    }

    /// Stage the crate's selection record.
    ///
    /// # Errors
    ///
    /// Returns the encode or insert failure.
    pub fn insert_selection(
        &mut self,
        crate_name: &str,
        record: &SelectionRecord,
        harness: bool,
    ) -> Result<(), String> {
        insert_selection_at(&mut self.store, crate_name, record, harness)
    }

    /// Stage the crate's fallback record and its running count.
    ///
    /// # Errors
    ///
    /// Returns the encode or insert failure.
    pub fn insert_fallback(&mut self, crate_name: &str) -> Result<(), String> {
        insert_fallback_at(&mut self.store, crate_name)
    }

    /// Stage the crate's ingot set, its index, and the emit counter.
    ///
    /// # Errors
    ///
    /// Returns the encode or insert failure.
    pub fn insert_ingots(&mut self, crate_name: &str, ingots: &CrateIngots) -> Result<(), String> {
        insert_ingots_at(&mut self.store, crate_name, ingots)
    }

    /// Stage the crate's covered-emit record.
    ///
    /// # Errors
    ///
    /// Returns the encode or insert failure.
    pub fn insert_covered_emit(
        &mut self,
        crate_name: &str,
        record: &IdentityRecord,
    ) -> Result<(), String> {
        insert_covered_emit_at(&mut self.store, crate_name, record)
    }

    /// Stage the crate's mixed-emit record and its running count.
    ///
    /// # Errors
    ///
    /// Returns the encode or insert failure.
    pub fn insert_mixed_emit(
        &mut self,
        crate_name: &str,
        record: &MixedEmitRecord,
    ) -> Result<(), String> {
        insert_mixed_emit_at(&mut self.store, crate_name, record)
    }

    /// Land every staged record of the session in ONE locked commit+flush:
    /// the cross-process `CommitLock` serializes against a concurrent
    /// session's transaction, and the flush adopts the concurrent tail
    /// before appending this session's delta (§2.2.1).
    ///
    /// # Errors
    ///
    /// Returns the lock, commit, or flush failure.
    pub fn commit(&mut self) -> Result<(), String> {
        let _lock = CommitLock::acquire(&self.path)?;
        self.store
            .commit()
            .map_err(|error| format!("the session records failed to commit: {error}"))?;
        self.store
            .flush()
            .map_err(|error| format!("the session records failed to flush: {error}"))
    }
}

/// Write the crate's covered-emit record (§5 W46's coverage telemetry)
/// into `store`: the 32-byte content key of the identity derivation this
/// attempt's full-coverage ingot index belongs to, under
/// [`smelt_cas::covered_emit_key`]. The record lands only when
/// `record_ingots` committed a complete emit — a fallen-back crate never
/// writes it, and a later refusing attempt leaves the previous one in
/// place, which is exactly the staleness the driver's gate must detect:
/// the live identity record re-encodes deterministically, so its content
/// key moves when the source moved, and the gate's vouching fails.
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn record_covered_emit_at(
    store: &mut FileStore,
    crate_name: &str,
    record: &IdentityRecord,
) -> Result<(), String> {
    insert_covered_emit_at(store, crate_name, record)?;
    store
        .commit()
        .map_err(|error| format!("the covered-emit record failed to commit: {error}"))?;
    store
        .flush()
        .map_err(|error| format!("the covered-emit record failed to flush: {error}"))
}

/// Stage the covered-emit record without committing (W121's
/// single-transaction session store).
fn insert_covered_emit_at(
    store: &mut FileStore,
    crate_name: &str,
    record: &IdentityRecord,
) -> Result<(), String> {
    let encoded = record
        .encode()
        .map_err(|error| format!("the identity record failed to encode: {error}"))?;
    let identity_key = smelt_cas::Key::of(&encoded);
    store
        .insert(
            smelt_cas::covered_emit_key(crate_name),
            Tag::CoveredEmit.pack(false),
            identity_key.as_bytes(),
        )
        .map_err(|error| format!("the covered-emit record failed to insert: {error}"))
}

/// The env-edge wrapper the backend's `codegen_crate` calls: resolve
/// `SMELT_FALLBACKS`, open or recreate the store (the same torn-file
/// recovery `record_fallback` applies, §3.6 invariant 5), and write the
/// crate's covered-emit record.
///
/// # Errors
///
/// Returns a diagnostic naming the missing variable or the store's
/// failure.
pub fn record_covered_emit(crate_name: &str, record: &IdentityRecord) -> Result<(), String> {
    let path = fallbacks_path().ok_or_else(|| {
        "smelt-codegen: SMELT_FALLBACKS is not set; the coordinator names the records store"
            .to_owned()
    })?;
    commit_locked(path, |store| {
        record_covered_emit_at(store, crate_name, record)
    })
}

/// Write the crate's mixed-emit record (§5 W58): the per-function backend
/// mixing telemetry — the identity derivation the attempt's PARTIAL ingot
/// index belongs to, the covered-body count, and every refused body with
/// its reason. Domain-keyed under [`smelt_cas::mixed_emit_key`] and
/// latest-wins like the covered-emit record; the driver's mixed gate
/// vouches the partial index against the live identity key, so a stale
/// partial index never serves old covered bodies.
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn record_mixed_emit_at(
    store: &mut FileStore,
    crate_name: &str,
    record: &MixedEmitRecord,
) -> Result<(), String> {
    insert_mixed_emit_at(store, crate_name, record)?;
    store
        .commit()
        .map_err(|error| format!("the mixed-emit record failed to commit: {error}"))?;
    store
        .flush()
        .map_err(|error| format!("the mixed-emit record failed to flush: {error}"))
}

/// Stage the mixed-emit record and its running count without committing
/// (W121's single-transaction session store).
fn insert_mixed_emit_at(
    store: &mut FileStore,
    crate_name: &str,
    record: &MixedEmitRecord,
) -> Result<(), String> {
    let encoded = record
        .encode()
        .map_err(|error| format!("the mixed-emit record failed to encode: {error}"))?;
    store
        .insert(
            mixed_emit_key(crate_name),
            Tag::MixedEmit.pack(false),
            &encoded,
        )
        .map_err(|error| format!("the mixed-emit record failed to insert: {error}"))?;
    bump_count_at(store, &mixed_emit_count_key(crate_name))
}

/// The env-edge wrapper the backend's `codegen_crate` calls: resolve
/// `SMELT_FALLBACKS`, open or recreate the store, and write the crate's
/// mixed-emit record.
///
/// # Errors
///
/// Returns a diagnostic naming the missing variable or the store's
/// failure.
pub fn record_mixed_emit(crate_name: &str, record: &MixedEmitRecord) -> Result<(), String> {
    let path = fallbacks_path().ok_or_else(|| {
        "smelt-codegen: SMELT_FALLBACKS is not set; the coordinator names the records store"
            .to_owned()
    })?;
    commit_locked(path, |store| {
        record_mixed_emit_at(store, crate_name, record)
    })
}

/// The mixed-emit record the plugin last wrote for `crate_name` from
/// `store`, or `None` when the crate carries none.
///
/// # Errors
///
/// Returns the store's read failure or a decode fault, rendered with its
/// context; a missing store reads as `Ok(None)`.
pub fn mixed_emit_at(
    store: &FileStore,
    crate_name: &str,
) -> Result<Option<MixedEmitRecord>, String> {
    let Some((tag, bytes)) = store
        .get(&mixed_emit_key(crate_name))
        .map_err(|error| format!("the mixed-emit record failed to read: {error}"))?
    else {
        return Ok(None);
    };
    if !matches!(Tag::unpack(tag), Some((Tag::MixedEmit, _))) {
        return Err("the record at a mixed-emit key is not a mixed-emit record".to_owned());
    }
    MixedEmitRecord::decode(&bytes)
        .map(Some)
        .map_err(|error| format!("the mixed-emit record failed to decode: {error}"))
}

/// The ingot index the plugin last emitted for `crate_name` from `store`,
/// or `None` when the crate carries none (a fallen-back crate emits no
/// ingots, §2.4.5).
///
/// # Errors
///
/// Returns the store's read failure; a missing store reads as `Ok(None)`.
pub fn ingot_index_at(
    store: &FileStore,
    crate_name: &str,
) -> Result<Option<CrateIngotIndex>, String> {
    let Some((_, bytes)) = store
        .get(&crate_ingot_index_key(crate_name))
        .map_err(|error| format!("the ingot index failed to read: {error}"))?
    else {
        return Ok(None);
    };
    CrateIngotIndex::decode(&bytes)
        .map(Some)
        .map_err(|error| format!("the ingot index failed to decode: {error}"))
}

/// The ingot record `key` names in `store`, or `None` when no such record
/// exists.
///
/// # Errors
///
/// Returns the store's read failure; a missing record reads as `Ok(None)`.
pub fn ingot_at(store: &FileStore, key: &Key) -> Result<Option<Ingot>, String> {
    let Some((tag, bytes)) = store
        .get(key)
        .map_err(|error| format!("the ingot record failed to read: {error}"))?
    else {
        return Ok(None);
    };
    let (kind, _) = Tag::unpack(tag)
        .ok_or_else(|| "the record at an ingot key carries an unknown tag".to_owned())?;
    if kind != Tag::Ingot {
        return Err("the record at an ingot key is not an ingot".to_owned());
    }
    Ingot::from_bytes(&bytes)
        .map(Some)
        .map_err(|error| format!("the ingot record failed to decode: {error}"))
}

/// The identity record the plugin last derived for `crate_name` from
/// `store`, or `None` when the crate carries none.
///
/// # Errors
///
/// Returns the store's read failure; a missing store reads as `Ok(None)`.
pub fn identity_record_at(
    store: &FileStore,
    crate_name: &str,
) -> Result<Option<IdentityRecord>, String> {
    let Some((_, bytes)) = store
        .get(&crate_identity_key(crate_name))
        .map_err(|error| format!("the identity record failed to read: {error}"))?
    else {
        return Ok(None);
    };
    IdentityRecord::decode(&bytes)
        .map(Some)
        .map_err(|error| format!("the identity record failed to decode: {error}"))
}

/// Whether the plugin recorded a fallback reason for `crate_name` in
/// `store` — the check the driver runs before honoring a re-invocation
/// (INV-01: a key missing an input is a bug, and an unrecorded fallback is
/// never served).
#[must_use]
pub fn fallback_recorded_at(store: &FileStore, crate_name: &str) -> bool {
    store
        .get(&plugin_fallback_key(crate_name))
        .is_ok_and(|hit| hit.is_some())
}

/// Whether the plugin recorded a fallback reason for `crate_name` in
/// the store the coordinator named. A missing store reads as *not recorded*:
/// the driver then refuses the re-invocation (INV-01).
#[must_use]
pub fn fallback_recorded(crate_name: &str) -> bool {
    let Some(path) = fallbacks_path() else {
        return false;
    };
    let Ok(store) = FileStore::open(path) else {
        return false;
    };
    fallback_recorded_at(&store, crate_name)
}

/// Journal one CAS metadata serve into `store` (§2.3.4, W08): the record
/// under [`metadata_serve_key`] carries the served bytes' content key.
/// Only the loaded plugin's bridge writes it, and only when the bytes came
/// out of the arena probe — never for a stock-delegated lookup — so an
/// entry is the cross-process evidence that a session's metadata read was
/// zero-disk-read. The worker cannot carry the bridge's reads over the
/// pipe (the plugin is dlopen'd inside rustc), so this journal is the
/// observable trace the acceptance instruments.
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn record_metadata_serve_at(
    store: &mut FileStore,
    rlib_path: &Path,
    served: Key,
) -> Result<(), String> {
    store
        .insert(
            metadata_serve_key(rlib_path),
            Tag::Metadata.pack(false),
            served.as_bytes(),
        )
        .map_err(|error| format!("the metadata serve journal failed to insert: {error}"))?;
    // The serve count (§5 W45's per-cycle breakdown): a running
    // little-endian u64 under [`metadata_serve_count_key`], incremented at
    // every serve — the serve journal above is latest-wins and cannot
    // count, so the per-cycle delta reads here. A missing count is the
    // first serve; a payload that is not 8 bytes is refused (never
    // re-zeroed — a torn count must fail loudly, not silently restart).
    let previous: u64 = match store.get(&metadata_serve_count_key(rlib_path)) {
        Ok(Some((_, bytes))) => {
            let raw: [u8; 8] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| "the metadata serve count record is not 8 bytes".to_owned())?;
            u64::from_le_bytes(raw)
        }
        Ok(None) => 0,
        Err(error) => {
            return Err(format!("the metadata serve count failed to read: {error}"));
        }
    };
    store
        .insert(
            metadata_serve_count_key(rlib_path),
            Tag::Metadata.pack(false),
            &previous.wrapping_add(1).to_le_bytes(),
        )
        .map_err(|error| format!("the metadata serve count failed to insert: {error}"))?;
    store
        .commit()
        .map_err(|error| format!("the metadata serve journal failed to commit: {error}"))?;
    store
        .flush()
        .map_err(|error| format!("the metadata serve journal failed to flush: {error}"))
}

/// The running serve count the bridge has journaled for `rlib_path`, or
/// `None` when the path was never served (§5 W45's per-cycle evidence).
///
/// # Errors
///
/// Returns the store's read failure; a missing store reads as `Ok(None)`.
///
/// # Panics
///
/// Panics when a present count record is not 8 bytes — the writer above
/// only ever writes 8, so a short record is a store corruption the caller
/// must see.
pub fn metadata_serve_count_at(store: &FileStore, rlib_path: &Path) -> Result<Option<u64>, String> {
    let Some((_, bytes)) = store
        .get(&metadata_serve_count_key(rlib_path))
        .map_err(|error| format!("the metadata serve count failed to read: {error}"))?
    else {
        return Ok(None);
    };
    let raw: [u8; 8] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| "the metadata serve count record is not 8 bytes".to_owned())?;
    Ok(Some(u64::from_le_bytes(raw)))
}

/// The key whose bytes the bridge last served for `rlib_path` from the
/// CAS arena, or `None` when that path was never served (or only ever
/// delegated to the stock loader).
///
/// # Errors
///
/// Returns the store's read failure; a missing store reads as `Ok(None)`.
pub fn metadata_served_at(store: &FileStore, rlib_path: &Path) -> Result<Option<Key>, String> {
    let Some((_, bytes)) = store
        .get(&metadata_serve_key(rlib_path))
        .map_err(|error| format!("the metadata serve journal failed to read: {error}"))?
    else {
        return Ok(None);
    };
    let raw: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| "a serve journal entry is not a 32-byte key".to_owned())?;
    Ok(Some(Key::from_bytes(raw)))
}

/// Bump the 8-byte little-endian running count under `key` by one (§5
/// W45's per-cycle evidence): the latest-wins records cannot count, so
/// the per-cycle deltas read these counters. A missing count is the first
/// bump; a present count that is not 8 bytes is refused — never re-zeroed.
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
fn bump_count_at(store: &mut FileStore, key: &Key) -> Result<(), String> {
    let previous: u64 = match store.get(key) {
        Ok(Some((_, bytes))) => {
            let raw: [u8; 8] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| "a running count record is not 8 bytes".to_owned())?;
            u64::from_le_bytes(raw)
        }
        Ok(None) => 0,
        Err(error) => return Err(format!("a running count failed to read: {error}")),
    };
    store
        .insert(
            *key,
            Tag::Metadata.pack(false),
            &previous.wrapping_add(1).to_le_bytes(),
        )
        .map_err(|error| format!("a running count failed to insert: {error}"))
}

/// The running count under `key`, or `None` when never written (§5 W45's
/// per-cycle evidence reads).
///
/// # Errors
///
/// Returns the store's read failure.
pub fn read_count_at(store: &FileStore, key: &Key) -> Result<Option<u64>, String> {
    let Some((_, bytes)) = store
        .get(key)
        .map_err(|error| format!("a running count failed to read: {error}"))?
    else {
        return Ok(None);
    };
    let raw: [u8; 8] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| "a running count record is not 8 bytes".to_owned())?;
    Ok(Some(u64::from_le_bytes(raw)))
}

/// The env-edge wrapper the bridge's serve path calls: resolve
/// `SMELT_FALLBACKS`, open or recreate the store (the same torn-file
/// recovery `record_fallback` applies, §3.6 invariant 5), and journal the
/// serve.
///
/// # Errors
///
/// Returns a diagnostic naming the missing variable or the store's
/// failure.
pub fn record_metadata_serve(rlib_path: &Path, served: Key) -> Result<(), String> {
    let path = fallbacks_path().ok_or_else(|| {
        "smelt-codegen: SMELT_FALLBACKS is not set; the coordinator names the records store"
            .to_owned()
    })?;
    commit_locked(path, |store| {
        record_metadata_serve_at(store, rlib_path, served)
    })
}

/// Open the records store, recreating it when a previous session left it
/// torn (§3.6 invariant 5: recovery returns committed values or absence,
/// never wrong bytes).
///
/// # Errors
///
/// Returns the store's failure, rendered with its context.
pub fn open_or_create(path: &Path) -> Result<FileStore, String> {
    if !path.exists() {
        return FileStore::create(path).map_err(|error| format!("{}: {error}", path.display()));
    }
    match FileStore::open(path) {
        Ok(store) => Ok(store),
        Err(Error::Torn) => {
            FileStore::create(path).map_err(|error| format!("{}: {error}", path.display()))
        }
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}
