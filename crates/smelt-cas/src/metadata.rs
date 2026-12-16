//! The `MetadataLoader` CAS bridge: dependency metadata served from the
//! arena, the honest boundary.
//!
//! §2.3.4 "`MetadataLoader` CAS bridge (the honest boundary)" of
//! `docs/ARCHITECTURE.md`:
//!
//! > "`CodegenBackend::metadata_loader() -> Box<dyn MetadataLoader+Sync>`;
//! >  `get_rlib_metadata(target, path) -> MetadataRef` returns bytes from
//! >  the CAS mapping (zero disk I/O, at most one memcpy). **The front-end
//! >  still decodes these into `CrateMetadata` — that decode (~0.5–1.5 ms)
//! >  is inherent to stock rustc and is floor #1.** No public trait removes
//! >  it."
//!
//! [`CasMetadataLoader`] is that loader as a stable seam. The coordinator
//! ingests each dependency's `.rmeta` bytes once — [`Key::of`] the content
//! under [`Tag::Metadata`] — and registers the `(target, path)` pair in a
//! RAM table; the backend's two getters (`get_rlib_metadata`,
//! `get_dylib_metadata`) are then answered from the [`Store`] arena alone.
//! The loader holds no file descriptors and never calls `std::fs`: the
//! only bytes it can serve are the ones a generation committed, which
//! makes "zero disk I/O, at most one memcpy" a structural property rather
//! than a promise. The target is part of the registration key (§2.4.2:
//! "the triple is part of the key so a cross-compiled artifact never
//! aliases its sibling target"), and one content key is reachable from any
//! number of tables — the same `.rmeta` registered under two targets
//! serves identical bytes without a second record. The nightly
//! `rustc_metadata::MetadataLoader` trait itself, and the
//! `CodegenBackend::metadata_loader()` wiring that boxes this loader into
//! a session, are the nightly engine's piece; the two-method contract is
//! the seam this module owns, shaped identically so the wiring is a call,
//! not a port.
//!
//! The floor is stated, not hidden. The seam removes the disk I/O — the
//! bytes arrive at most one memcpy from the mapping — but the front-end
//! still decodes them into `CrateMetadata`, and that decode (~0.5–1.5 ms
//! for a small dependency closure, §1.2 floor #1) is inherent to stock
//! rustc. The module's honesty contract is §1.2's: "`MetadataLoader` gives
//! zero-I/O metadata bytes from the CAS; the front-end's `CStore`
//! _decodes_ them into tables."
//!
//! Serving is also the observability point: every successful read records
//! the record's content key in a [`ReadList`] under the plan's `deps`
//! group (§3.6 invariant 1 — "a value is valid by its key _or_ its
//! read-list"). That read-list is exactly what [`explain`] diffs (§1.4
//! `smelt why`: "Answers 'why did this rerun' from recorded reads, never
//! by guessing"), so a dependency whose metadata changed surfaces as a
//! changed `deps` group.
//!
//! [`Tag::Metadata`]: crate::Tag::Metadata
//! [`explain`]: crate::explain

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::Store;
use crate::content_key::Target;
use crate::error::Error;
use crate::format::{Key, Tag};
use crate::why::{Group, ReadList};

/// The metadata-serving contract the codegen backend's session consumes,
/// boxed as `metadata_loader() -> Box<dyn MetadataLoader+Sync>` (§2.3.4).
/// The methods mirror `rustc_metadata::MetadataLoader`'s two getters; the
/// nightly trait itself stays out of this stable seam. Its `Send + Sync`
/// bound rides on the process-global CAS handle the resident workers share
/// (§2.3.1, "a process-global `Arc<SharedCas>` outside session globals");
/// the backends this crate ships are single-owner arenas, so the stable
/// stand-in is the plain trait and the bound belongs to the nightly
/// wiring, exactly as the [`FileLoader`](crate::FileLoader) seam reads.
pub trait MetadataLoader {
    /// The committed metadata bytes of the rlib at `path`, built for
    /// `target`, from the arena.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the pair is unknown or its bytes
    /// are not part of the committed generation.
    fn get_rlib_metadata(&self, target: &Target, path: &Path) -> Result<Arc<[u8]>, Error>;
    /// The committed metadata bytes of the dylib at `path`, built for
    /// `target`, from the arena.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the pair is unknown or its bytes
    /// are not part of the committed generation.
    fn get_dylib_metadata(&self, target: &Target, path: &Path) -> Result<Arc<[u8]>, Error>;
}

/// The CAS-backed metadata bridge: a `(target, path)` → content-key table
/// over a [`Store`].
///
/// The table is the zero-I/O bookkeeping: metadata lives in the store under
/// its content key — so the §2.2.1 two-slot commit, the segment checksums,
/// and GC all cover it like any other record — and the table maps a
/// `(target, path)` pair to the key the backend's getters resolve to. The
/// target is part of the table key, not of the record key: one `.rmeta` is
/// one content-addressed record, reachable from every `(target, path)`
/// pair the coordinator registered it under.
pub struct CasMetadataLoader<S: Store> {
    arena: S,
    tables: BTreeMap<(Target, PathBuf), Key>,
    reads: Mutex<ReadList>,
}

impl<S: Store> CasMetadataLoader<S> {
    /// A loader over `arena` with no registered metadata and no reads.
    #[must_use]
    pub fn new(arena: S) -> Self {
        Self {
            arena,
            tables: BTreeMap::new(),
            reads: Mutex::new(ReadList::new()),
        }
    }

    /// Ingest `bytes` as the metadata record at `path` for `target`:
    /// insert the content key under [`Tag::Metadata`] and register the
    /// `(target, path)` pair in the table. The record is staged until the
    /// next [`commit`](Self::commit) — the coordinator flips generations
    /// (§1.4 build step 6), and the loader serves only committed bytes.
    ///
    /// # Errors
    ///
    /// Returns the [`Store::insert`] failure when the arena rejects the
    /// record (a torn or sealed arena); the pair is not registered on
    /// failure, so a rejected record is absent, never half-present.
    pub fn ingest_metadata(
        &mut self,
        target: Target,
        path: impl AsRef<Path>,
        bytes: &[u8],
    ) -> Result<Key, Error> {
        let key = Key::of(bytes);
        self.arena.insert(key, Tag::Metadata.pack(false), bytes)?;
        self.tables
            .insert((target, path.as_ref().to_path_buf()), key);
        Ok(key)
    }

    /// Flip the staged metadata into the committed generation. Delegates to
    /// [`Store::commit`] — the loader adds no publication of its own, so
    /// the §2.2.1 two-slot commit stays the only visibility point.
    ///
    /// # Errors
    ///
    /// Returns the [`Store::commit`] failure ([`Error::Sealed`] after a
    /// seal).
    pub fn commit(&mut self) -> Result<u64, Error> {
        self.arena.commit()
    }

    /// A snapshot of the read-list every served read recorded under the
    /// `deps` group. Feed it to [`explain`] to answer "why did this rerun"
    /// from recorded reads (§1.4 `smelt why`).
    ///
    /// [`explain`]: crate::explain
    #[must_use]
    pub fn read_list(&self) -> ReadList {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The registered table: every ingested `(target, path)` pair with its
    /// content key, in target-then-path order. A generation certificate's
    /// read-list keeps these digests alive as roots (§1.4 `smelt build`
    /// step 6).
    #[must_use]
    pub fn metadata(&self) -> Vec<(Target, &Path, Key)> {
        self.tables
            .iter()
            .map(|((target, path), key)| (*target, path.as_path(), *key))
            .collect()
    }
}

impl<S: Store> MetadataLoader for CasMetadataLoader<S> {
    fn get_rlib_metadata(&self, target: &Target, path: &Path) -> Result<Arc<[u8]>, Error> {
        self.serve(*target, path)
    }

    fn get_dylib_metadata(&self, target: &Target, path: &Path) -> Result<Arc<[u8]>, Error> {
        self.serve(*target, path)
    }
}

impl<S: Store> CasMetadataLoader<S> {
    /// The one serving path both getters share: table lookup, committed
    /// record, one copy into the returned buffer, read recorded. rustc
    /// splits `get_rlib_metadata` from `get_dylib_metadata` because the two
    /// containers differ in how the front-end opens them; the bytes
    /// themselves come off the same arena, so the seam shares this path
    /// and keeps the trait shape. "At most one memcpy" (§2.3.4) is the
    /// single copy into the returned `Arc<[u8]>` — the mapping is never
    /// handed out, so a later GC or commit cannot move bytes under a
    /// served reference.
    fn serve(&self, target: Target, path: &Path) -> Result<Arc<[u8]>, Error> {
        let key = self
            .tables
            .get(&(target, path.to_path_buf()))
            .ok_or(Error::NotFound)?;
        let Some((_, bytes)) = self.arena.get(key)? else {
            return Err(Error::NotFound);
        };
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Group::Deps, *key);
        Ok(Arc::from(bytes))
    }
}

/// The domain label under which a dependency's committed metadata record
/// lives: `metadata_key(rlib_path)` is the one fixed address both sides of
/// the §2.3.4 seam derive. The coordinator commits a unit's `.rmeta` bytes
/// under its output rlib's path (W08's ingest edge); the backend's bridge
/// probes the same key when the front-end asks for that rlib's metadata —
/// no table has to cross the dylib boundary for the serve to resolve.
///
/// [`Tag::Metadata`] is not content-addressed, so a rebuilt dependency
/// re-commits fresh bytes under the same address; the probe always names
/// the generation the coordinator last committed for that path.
///
/// [`Tag::Metadata`]: crate::Tag::Metadata
pub const METADATA_LABEL: &str = "smelt metadata 1";

/// The domain label under which the live bridge journals one CAS serve
/// (W08's zero-disk-read instrumentation). The record's payload is the
/// served bytes' content key: only the loaded plugin's bridge writes it,
/// and only when the bytes came out of the arena probe, so a journal entry
/// is the cross-process proof that a session's metadata read never
/// touched the disk supply.
pub const METADATA_SERVE_LABEL: &str = "smelt metadata serve 1";

/// The domain label under which the live bridge journals one CAS serve's
/// running count (§5 W45's per-cycle breakdown): the record's payload is
/// the little-endian u64 number of serves the bridge performed for the
/// path, incremented at every serve — the per-cycle delta IS the
/// dep-metadata traffic that cycle. Beside the serve journal (whose
/// record is latest-wins and cannot count), this is what the probe's
/// per-cycle row reads.
pub const METADATA_SERVE_COUNT_LABEL: &str = "smelt metadata serve count 1";

/// The record address a dependency's committed metadata lives under.
#[must_use]
pub fn metadata_key(rlib_path: &Path) -> Key {
    Key::domain(METADATA_LABEL, &[rlib_path.as_os_str().as_encoded_bytes()])
}

/// The journal address one dependency path's CAS serve is recorded under.
#[must_use]
pub fn metadata_serve_key(rlib_path: &Path) -> Key {
    Key::domain(
        METADATA_SERVE_LABEL,
        &[rlib_path.as_os_str().as_encoded_bytes()],
    )
}

/// The journal address one dependency path's CAS serve count is recorded
/// under (§5 W45).
#[must_use]
pub fn metadata_serve_count_key(rlib_path: &Path) -> Key {
    Key::domain(
        METADATA_SERVE_COUNT_LABEL,
        &[rlib_path.as_os_str().as_encoded_bytes()],
    )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{Path, metadata_key, metadata_serve_key};

    #[test]
    fn the_metadata_key_domain_is_path_stable_and_alias_free() {
        let path = Path::new("/fixture/target/smelt/out/libliba.rlib");
        let same_path = PathBuf::from("/fixture/target/smelt/out/libliba.rlib");
        assert_eq!(
            metadata_key(path),
            metadata_key(&same_path),
            "the same path resolves the same record address"
        );
        assert_ne!(
            metadata_key(path),
            metadata_key(Path::new("/fixture/other/libliba.rlib")),
            "a different path never aliases the record"
        );
        assert_ne!(
            metadata_serve_key(path),
            metadata_key(path),
            "the journal namespace is distinct from the record namespace"
        );
        // The labels are the §2.3.4 seam's own names; changing one would
        // orphan every committed record, so they are pinned here.
        assert_eq!(super::METADATA_LABEL, "smelt metadata 1");
        assert_eq!(super::METADATA_SERVE_LABEL, "smelt metadata serve 1");
    }
}
