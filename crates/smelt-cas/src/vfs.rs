//! The custom `FileLoader` VFS: sources served from the CAS, never disk.
//!
//! §2.3.3 "Custom `FileLoader` VFS" of `docs/ARCHITECTURE.md`:
//!
//! > "`rustc_interface::Config.file_loader = Some(Box<CasFileLoader>)`.
//! >  `CasFileLoader::file_exists/read_file/read_binary_file` serve source
//! >  bytes from the shared CAS/VFS RAM arena. **No source file is read
//! >  from disk on the hot path.**"
//!
//! [`CasFileLoader`] is that loader as a stable seam. The coordinator
//! ingests each source's bytes once — [`Key::of`] the content under
//! [`Tag::Blob`] — and registers the path in a RAM table; the front-end's
//! three questions (`file_exists`, `read_file`, `read_binary_file`) are
//! then answered from the [`Store`] arena alone. The loader holds no file
//! descriptors and never calls `std::fs`: the only bytes it can serve are
//! the ones a generation committed, which makes "no source file is read
//! from disk on the hot path" a structural property rather than a promise.
//! The `rustc_span::source_map::FileLoader` trait itself, and the
//! `Config.file_loader` wiring that boxes this loader into a session, are
//! the nightly engine's piece; the three-method contract is the seam this
//! module owns, shaped identically so the wiring is a call, not a port.
//!
//! Serving is also the observability point: every successful read records
//! the file's content key in a [`ReadList`] under the plan's `source`
//! group (§3.6 invariant 1 — "a value is valid by its key _or_ its
//! read-list"). That read-list is exactly what [`explain`] diffs (§1.4
//! `smelt why`: "Answers 'why did this rerun' from recorded reads, never
//! by guessing"), so an edit to any served file surfaces as a changed
//! `source` group.
//!
//! [`Tag::Blob`]: crate::Tag::Blob
//! [`explain`]: crate::explain

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::Store;
use crate::error::Error;
use crate::format::{Key, Tag};
use crate::why::{Group, ReadList};

/// The source-serving contract the front-end's session consumes, boxed as
/// `Config.file_loader = Some(Box<dyn FileLoader>)` (§2.3.3). The methods
/// mirror `rustc_span::source_map::FileLoader`'s three questions; the
/// nightly trait itself stays out of this stable seam.
pub trait FileLoader {
    /// Whether `path` is registered and its bytes are committed.
    fn file_exists(&self, path: &Path) -> bool;
    /// The committed bytes of the source at `path`, from the arena.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the path is unknown or its bytes
    /// are not part of the committed generation.
    fn read_file(&self, path: &Path) -> Result<Arc<[u8]>, Error>;
    /// The committed bytes of the binary blob at `path`, from the arena.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the path is unknown or its bytes
    /// are not part of the committed generation.
    fn read_binary_file(&self, path: &Path) -> Result<Arc<[u8]>, Error>;
}

/// The CAS-backed source VFS: a path→content-key table over a [`Store`].
///
/// The table is the "VFS RAM arena" bookkeeping: sources live in the store
/// under their content keys — so the §2.2.1 two-slot commit, the segment
/// checksums, and GC all cover them like any other record — and the table
/// maps a path to the key the front-end's questions resolve to. One
/// content key can be reachable under several paths: a moved or re-exported
/// file ingested twice serves identical bytes without a second record.
pub struct CasFileLoader<S: Store> {
    arena: S,
    files: BTreeMap<PathBuf, Key>,
    reads: Mutex<ReadList>,
}

impl<S: Store> CasFileLoader<S> {
    /// A loader over `arena` with no registered sources and no reads.
    #[must_use]
    pub fn new(arena: S) -> Self {
        Self {
            arena,
            files: BTreeMap::new(),
            reads: Mutex::new(ReadList::new()),
        }
    }

    /// Ingest `bytes` as the source at `path`: insert the content key under
    /// [`Tag::Blob`] and register `path` → key in the table. The record is
    /// staged until the next [`commit`](Self::commit) — the coordinator
    /// flips generations (§1.4 build step 6), and the loader serves only
    /// committed bytes.
    ///
    /// # Errors
    ///
    /// Returns the [`Store::insert`] failure when the arena rejects the
    /// record (a torn or sealed arena); the path is not registered on
    /// failure, so a rejected source is absent, never half-present.
    pub fn ingest_source(&mut self, path: impl AsRef<Path>, bytes: &[u8]) -> Result<Key, Error> {
        let key = Key::of(bytes);
        self.arena.insert(key, Tag::Blob.pack(false), bytes)?;
        self.files.insert(path.as_ref().to_path_buf(), key);
        Ok(key)
    }

    /// Flip the staged sources into the committed generation. Delegates to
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
    /// `source` group. Feed it to [`explain`] to answer "why did this
    /// rerun" from recorded reads (§1.4 `smelt why`).
    ///
    /// [`explain`]: crate::explain
    #[must_use]
    pub fn read_list(&self) -> ReadList {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The registered table: every ingested path with its content key, in
    /// path order. A generation certificate's read-list keeps these digests
    /// alive as roots (§1.4 `smelt build` step 6).
    #[must_use]
    pub fn sources(&self) -> Vec<(&Path, Key)> {
        self.files.iter().map(|(p, k)| (p.as_path(), *k)).collect()
    }
}

impl<S: Store> FileLoader for CasFileLoader<S> {
    fn file_exists(&self, path: &Path) -> bool {
        let Some(key) = self.files.get(path) else {
            return false;
        };
        // A torn store serves absence, not a claim of existence (§3.6
        // invariant 5): an unprobeable arena reports the file as absent.
        self.arena.contains(key).unwrap_or(false)
    }

    fn read_file(&self, path: &Path) -> Result<Arc<[u8]>, Error> {
        self.serve(path)
    }

    fn read_binary_file(&self, path: &Path) -> Result<Arc<[u8]>, Error> {
        self.serve(path)
    }
}

impl<S: Store> CasFileLoader<S> {
    /// The one serving path both reads share: table lookup, committed
    /// record, one copy into the returned buffer, read recorded. rustc
    /// splits `read_file` from `read_binary_file` because a source file
    /// carries session state (BOM handling, normalization); the bytes
    /// themselves come off the same arena, so the seam shares this path
    /// and keeps the trait shape.
    fn serve(&self, path: &Path) -> Result<Arc<[u8]>, Error> {
        let key = self.files.get(path).ok_or(Error::NotFound)?;
        let Some((_, bytes)) = self.arena.get(key)? else {
            return Err(Error::NotFound);
        };
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Group::Source, *key);
        Ok(Arc::from(bytes))
    }
}
