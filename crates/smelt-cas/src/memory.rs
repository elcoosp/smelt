//! RAM-resident store: the reference in-memory backend.
//!
//! [`MemoryStore`] owns the head and segment arena in a single [`Vec`], so a
//! lookup is a memory probe with no syscalls. It is the backend the durability
//! oracle drives and the cheapest way to round-trip a store: [`into_bytes`]
//! then [`MemoryStore::from_bytes`] is byte-identical.
//!
//! [`into_bytes`]: MemoryStore::into_bytes

use crate::engine::{Engine, Store};
use crate::error::Error;
use crate::format::Key;

/// A content-addressed store held entirely in RAM.
#[derive(Debug)]
pub struct MemoryStore {
    engine: Engine,
}

impl MemoryStore {
    /// A fresh empty store with verification on.
    #[must_use]
    pub fn new() -> Self {
        Self {
            engine: Engine::new(true),
        }
    }

    /// Reopen a store from its serialized mapping.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Torn`] when a head slot decodes but no segment matches.
    pub fn from_bytes(arena: Vec<u8>) -> Result<Self, Error> {
        Ok(Self {
            engine: Engine::from_bytes(arena, true)?,
        })
    }

    /// The serialized mapping, consuming the store.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.engine.into_arena()
    }

    /// A store whose slot CRC verification follows `verify`. The durability
    /// oracle passes `false` to plant the slot-CRC bug.
    pub(crate) fn with_verify(verify: bool) -> Self {
        Self {
            engine: Engine::new(verify),
        }
    }

    /// Corrupt the active slot's CRC byte. The planted-bug lever for the DST.
    pub(crate) fn tear_active_slot_crc(&mut self) {
        self.engine.tear_active_slot_crc();
    }

    /// Flip one payload byte of the key's committed record, inside the
    /// segment (§5 W43's planted control): the serve-time record CRC must
    /// refuse the bytes even with the tip cache warm (§3.6 invariant 5).
    pub fn tear_record_payload(&mut self, key: &Key) {
        self.engine.tear_record_payload(key);
    }
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl Store for MemoryStore {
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
