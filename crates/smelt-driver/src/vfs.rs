//! The CAS-backed source VFS, wired into the rustc front-end.
//!
//! §2.3.3 of `docs/ARCHITECTURE.md`:
//!
//! > "`rustc_interface::Config.file_loader = Some(Box<CasFileLoader>)`.
//! >  `CasFileLoader::file_exists/read_file/read_binary_file` serve source
//! >  bytes from the shared CAS/VFS RAM arena. **No source file is read
//! >  from disk on the hot path.**"
//!
//! The sans-IO half of the seam lives in `smelt-cas`
//! ([`CasFileLoader`](smelt_cas::CasFileLoader) owns the path→key table and
//! records every served read). This module is the real I/O edge: it
//! materializes the job's table out of the shared CAS mapping into the
//! session's RAM arena and implements the **rustc**
//! `rustc_span::source_map::FileLoader` trait — the external interface the
//! plan assigns, boxed into `Config.file_loader` by the worker. Every
//! served read is recorded under the plan's `source` group, so the session
//! hands its coordinator a read-list that [`explain`](smelt_cas::explain)
//! diffs for `smelt why`.

use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use rustc_span::source_map::FileLoader as RustcFileLoader;
use smelt_cas::{Error, Key, ReadList, Store, Tag};

/// The session's RAM arena: every path the front-end may open, with the
/// bytes the shared CAS mapping served and the key those bytes verify
/// against. A session's arena is created by [`materialize`]; the worker
/// clones it into `Config.file_loader` — clones share the session's
/// read-list sink, so every read the front-end serves is recorded once
/// (§3.6 invariant 1: a value is valid by its key _or_ its read-list).
/// A new session materializes a new arena with a new sink, honoring the
/// §2.3.1 session-recycling invariant: nothing session-scoped outlives
/// the `compiler_entrypoint` session.
#[derive(Clone, Debug, Default)]
pub struct RamVfs {
    files: Arc<SourceTable>,
    reads: Arc<Mutex<ReadList>>,
}

/// The path→(key, bytes) table a session's arena serves. The key rides
/// beside the bytes so every served read is recorded under its content key
/// (§3.6 invariant 1), and `RamVfs::register` verifies the bytes against it.
type SourceTable = BTreeMap<PathBuf, (Key, Arc<[u8]>)>;

impl RamVfs {
    /// An empty arena.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `bytes` as the source at `path`, verifying `key`: the
    /// materialization of the job's CAS table. The bytes came from the
    /// shared mapping, never from a disk read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongBytes`] when the bytes do not hash to `key` —
    /// a torn mapping serves nothing, never wrong bytes (§3.6 invariant 5).
    pub fn register(
        &mut self,
        path: impl Into<PathBuf>,
        key: Key,
        bytes: Arc<[u8]>,
    ) -> Result<(), Error> {
        if Key::of(&bytes) != key {
            return Err(Error::WrongBytes);
        }
        Arc::make_mut(&mut self.files).insert(normalize(&path.into()), (key, bytes));
        Ok(())
    }

    /// The read-list this session recorded so far, under the plan's
    /// `source` group. Shared by every clone of this arena.
    #[must_use]
    pub fn read_list(&self) -> ReadList {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn record(&self, key: Key) {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(smelt_cas::Group::Source, key);
    }

    /// The table entry the request resolves to, if any. Lookups go through
    /// the same lexical normalization registrations do, so a path rustc
    /// resolved relatively (`include_str!("../Cargo.toml")` against
    /// `pkg/src/lib.rs` → `pkg/src/../Cargo.toml`) reaches the entry the
    /// registration filed under its clean name — a real filesystem's `open`
    /// resolves `..` at the boundary, and this arena serves the same
    /// surface (§2.3.3).
    fn lookup(&self, path: &Path) -> Option<&(Key, Arc<[u8]>)> {
        self.files.get(&normalize(path))
    }
}

/// The lexical normalization the arena applies at its boundary: `.` drops
/// and `..` pops (`..` past the root stays, mirroring how an OS keeps a
/// leading `..` it cannot resolve). A RAM arena has no symlinks, so lexical
/// resolution is the whole story — and rustc joins relative include paths
/// against the including file's directory without normalizing, so the
/// loader must normalize or the resolved spelling never matches the
/// registered name.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            component => out.push(component.as_os_str()),
        }
    }
    out
}

/// Serve the front-end's file questions from the RAM arena. This is the
/// type `Config.file_loader` boxes (§2.3.3).
impl RustcFileLoader for RamVfs {
    fn file_exists(&self, path: &Path) -> bool {
        self.lookup(path).is_some()
    }

    fn read_file(&self, path: &Path) -> io::Result<String> {
        let (key, bytes) = self.lookup(path).ok_or_else(not_found(path))?;
        self.record(*key);
        String::from_utf8(bytes.to_vec()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not UTF-8", path.display()),
            )
        })
    }

    fn read_binary_file(&self, path: &Path) -> io::Result<Arc<[u8]>> {
        let (key, bytes) = self.lookup(path).ok_or_else(not_found(path))?;
        self.record(*key);
        Ok(Arc::clone(bytes))
    }

    fn current_directory(&self) -> io::Result<PathBuf> {
        std::env::current_dir()
    }
}

/// Materialize the job's source table out of `store`: every record is
/// looked up in the committed generation, verified, and placed in a fresh
/// [`RamVfs`]. This is the worker's per-session arena build — the only
/// CAS edge a compile reads.
///
/// # Errors
///
/// Returns [`Error::NotFound`] when a table entry is not part of the
/// committed generation, [`Error::Integrity`] when the record's tag is not
/// [`Tag::Blob`], and [`Error::WrongBytes`] when bytes fail their key.
pub fn materialize(store: &impl Store, table: &BTreeMap<PathBuf, Key>) -> Result<RamVfs, Error> {
    let mut vfs = RamVfs::new();
    for (path, key) in table {
        let Some((tag, bytes)) = store.get(key)? else {
            return Err(Error::NotFound);
        };
        let (kind, _) = Tag::unpack(tag).ok_or(Error::Integrity)?;
        if kind != Tag::Blob {
            return Err(Error::Integrity);
        }
        vfs.register(path.clone(), *key, Arc::from(bytes))?;
    }
    Ok(vfs)
}

fn not_found(path: &Path) -> impl FnOnce() -> io::Error + '_ {
    move || {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is not in the session's CAS arena", path.display()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{RamVfs, RustcFileLoader, materialize};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use smelt_cas::{Group, Key, MemoryStore, Store, Tag};

    fn utf8(bytes: &[u8]) -> String {
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[test]
    fn the_front_end_reads_only_committed_source_bytes() {
        let mut store = MemoryStore::new();
        let source = b"pub fn anchor() -> i32 { 17 }";
        let key = Key::of(source);
        store.insert(key, Tag::Blob.pack(false), source).unwrap();
        store.commit().unwrap();

        let mut table = BTreeMap::new();
        table.insert(PathBuf::from("liba/src/lib.rs"), key);
        let vfs = materialize(&store, &table).unwrap();

        let path = PathBuf::from("liba/src/lib.rs");
        assert!(RustcFileLoader::file_exists(&vfs, &path));
        assert_eq!(
            RustcFileLoader::read_file(&vfs, &path).unwrap(),
            utf8(source)
        );
        assert_eq!(
            &*RustcFileLoader::read_binary_file(&vfs, &path).unwrap(),
            source
        );
        // The unknown path is absent, never invented.
        assert!(!RustcFileLoader::file_exists(&vfs, &PathBuf::from("nope")));
        assert!(RustcFileLoader::read_file(&vfs, &PathBuf::from("nope")).is_err());

        let reads = vfs.read_list();
        assert_eq!(
            reads.group(Group::Source),
            &[key],
            "every served read is recorded"
        );
    }

    #[test]
    fn an_uncommitted_table_entry_is_refused() {
        let store = MemoryStore::new();
        let mut table = BTreeMap::new();
        table.insert(PathBuf::from("a.rs"), Key::of(b"never inserted"));
        assert!(matches!(
            materialize(&store, &table),
            Err(smelt_cas::Error::NotFound)
        ));
    }

    #[test]
    fn wrong_bytes_never_serve() {
        let mut store = MemoryStore::new();
        let key = Key::of(b"honest bytes");
        // Insert under the right tag but lie about the key: the store
        // refuses content-addressed mismatches, and so must we.
        let insert = store.insert(key, Tag::Blob.pack(false), b"other bytes");
        assert!(insert.is_err(), "the CAS refuses a torn record");
        // A register call with mismatching bytes fails the same way.
        let mut vfs = RamVfs::new();
        let lie = vfs.register("a.rs", key, Arc::from(&b"other bytes"[..]));
        assert!(matches!(lie, Err(smelt_cas::Error::WrongBytes)));
    }

    #[test]
    fn sessions_are_recyclable_arenas() {
        // §2.3.1: each session materializes a fresh arena; clones of one
        // session's arena share that session's read sink, so a read served
        // through the boxed loader is visible to the worker that reports.
        let mut store = MemoryStore::new();
        let key = Key::of(b"bytes");
        store.insert(key, Tag::Blob.pack(false), b"bytes").unwrap();
        store.commit().unwrap();
        let mut table = BTreeMap::new();
        table.insert(PathBuf::from("a.rs"), key);
        let vfs = materialize(&store, &table).unwrap();
        let boxed = vfs.clone(); // what Config.file_loader receives
        let _ = RustcFileLoader::read_file(&boxed, &PathBuf::from("a.rs")).unwrap();
        assert_eq!(
            vfs.read_list().group(Group::Source),
            &[key],
            "the session sees every read its clone served"
        );
        // A second materialization is a new session with a new sink.
        let other = materialize(&store, &table).unwrap();
        assert_eq!(
            other.read_list().group(Group::Source).len(),
            0,
            "a new session's sink starts empty"
        );
    }
}
