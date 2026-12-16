//! Reference model: the plain key → bytes map the store is checked against.
//!
//! §3.6 invariant 1: "The store is a map from key → bytes (reference model).
//! A key that misses an input is a bug; a value is valid by its key or its
//! read-list." [`ReferenceModel`] is that map, kept in a [`BTreeMap`] so the
//! durability oracle can compare it against the store byte-for-byte after
//! every commit, tear, and reopen.

use std::collections::BTreeMap;

use crate::format::Key;

/// A staged and committed key → bytes map used as the oracle's ground truth.
#[derive(Debug, Default)]
pub struct ReferenceModel {
    committed: BTreeMap<Key, (u16, Vec<u8>)>,
    staged: BTreeMap<Key, (u16, Vec<u8>)>,
}

impl ReferenceModel {
    /// An empty model with nothing staged or committed.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stage a record. Visible to [`ReferenceModel::iter`] only after
    /// [`ReferenceModel::commit`], mirroring the store.
    pub fn insert(&mut self, key: Key, tag: u16, bytes: &[u8]) {
        self.staged.insert(key, (tag, bytes.to_vec()));
    }

    /// Fold the staged records into the committed set.
    pub fn commit(&mut self) {
        self.committed.append(&mut self.staged);
    }

    /// Number of committed records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.committed.len()
    }

    /// Whether no record is committed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.committed.is_empty()
    }

    /// Iterate committed `(key, bytes)` pairs in key order.
    pub fn iter(&self) -> impl Iterator<Item = (Key, Vec<u8>)> + '_ {
        self.committed
            .iter()
            .map(|(key, (_, bytes))| (*key, bytes.clone()))
    }
}
