//! File-backed store: a durable mapping written and re-read as bytes.
//!
//! [`FileStore`] wraps an [`Engine`] over a file path. [`FileStore::create`]
//! starts empty; [`FileStore::flush`] persists the arena; [`FileStore::open`]
//! reads it back. The M0 gate "byte-identical re-open" is a create → commit →
//! flush → open round-trip that yields the same bytes for every key.
//!
//! The mapping is read into RAM on open and written from RAM on flush; an
//! `mmap`-backed file is the §1.3 optimization, deferred until the bounds
//! harness of M6 measures it.

use std::fs;
use std::path::{Path, PathBuf};

use crate::engine::{Engine, Store};
use crate::error::Error;
use crate::format::Key;

/// A content-addressed store backed by a file.
#[derive(Debug)]
pub struct FileStore {
    engine: Engine,
    path: PathBuf,
}

impl FileStore {
    /// Start a fresh empty store at `path`. Nothing is written until
    /// [`FileStore::flush`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the path cannot be canonicalized.
    pub fn create(path: &Path) -> Result<Self, Error> {
        Ok(Self {
            engine: Engine::new(true),
            path: path.to_path_buf(),
        })
    }

    /// Open an existing store by reading its mapping.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot be read, and [`Error::Torn`]
    /// when a head slot decodes but no segment matches.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let arena = fs::read(path)?;
        Ok(Self {
            engine: Engine::from_bytes(arena, true)?,
            path: path.to_path_buf(),
        })
    }

    /// Persist the arena to the file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the write fails.
    pub fn flush(&mut self) -> Result<(), Error> {
        fs::write(&self.path, &self.engine.arena)?;
        Ok(())
    }
}

impl Store for FileStore {
    fn generation(&self) -> u64 {
        self.engine.generation
    }
    fn insert(&mut self, key: Key, tag: u16, bytes: &[u8]) -> Result<(), Error> {
        self.engine.insert(key, tag, bytes)
    }
    fn commit(&mut self) -> Result<u64, Error> {
        self.engine.commit()
    }
    fn seal(&mut self) -> Result<(), Error> {
        self.engine.seal()
    }
    fn contains(&self, key: &Key) -> Result<bool, Error> {
        self.engine.contains(key)
    }
    fn get(&self, key: &Key) -> Result<Option<(u16, Vec<u8>)>, Error> {
        self.engine.get(key)
    }
    fn compact(&mut self) -> Result<usize, Error> {
        self.engine.compact()
    }
    fn collect(&mut self, keep: &std::collections::BTreeSet<Key>) -> Result<usize, Error> {
        self.engine.collect(keep)
    }
    fn len(&self) -> usize {
        self.engine.len()
    }
}
