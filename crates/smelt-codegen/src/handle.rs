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
//! [`FallbackRecord`]: smelt_cas::FallbackRecord
//! [`plugin_fallback_key`]: smelt_cas::plugin_fallback_key

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use smelt_cas::{Error, FallbackRecord, FileStore, Store, Tag, plugin_fallback_key};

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
    store
        .commit()
        .map_err(|error| format!("the fallback record failed to commit: {error}"))?;
    store
        .flush()
        .map_err(|error| format!("the fallback record failed to flush: {error}"))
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
    let mut store = open_or_create(path)?;
    record_fallback_at(&mut store, crate_name)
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

/// Whether the plugin recorded a fallback reason for `crate_name` in the
/// store the coordinator named. A missing store reads as *not recorded*:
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
