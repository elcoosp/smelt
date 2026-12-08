//! Store engine: the two-slot flip commit, seal, lookup, and compaction that
//! every backing buffer shares.
//!
//! The head is two 64-byte slots a sector apart. A commit appends a new
//! immutable segment built from the live record set, then flips the inactive
//! slot to point at it. The newest slot whose segment verifies is the
//! committed generation; an older slot is served only when a newer one is
//! torn. `verify = false` skips the slot [`Slot::decode`] CRC — the planted-bug
//! lever the durability oracle pulls to prove the check is load-bearing.
//!
//! The arena itself sits behind the [`Backing`] seam: a [`Vec`] for the RAM
//! backends, one §1.3 `MAP_SHARED` file mapping for the mapped store. Every
//! engine access goes through the seam, so a commit writes identical bytes
//! whichever backing holds the arena.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::crc::crc32c;
use crate::error::Error;
use crate::format::{ARENA_OFF, Key, SLOT_LEN, SLOT0_OFF, SLOT1_OFF, Slot, Tag};
use crate::index::lookup;
use crate::segment::{self, Record};

/// First eight bytes of a segment digest, packed as the slot's `seg_id`.
fn digest_id(digest: &[u8; 32]) -> u64 {
    let mut buf = [0_u8; 8];
    buf.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(buf)
}

/// Byte offset of the slot for `generation`: slot 0 at the head start, slot 1
/// a sector later. The commit flips the inactive slot (`generation % 2`).
fn slot_offset(generation: u64) -> usize {
    if generation.is_multiple_of(2) {
        0
    } else {
        SLOT1_OFF
    }
}

/// The content-addressed store contract: a map from [`Key`] to bytes.
///
/// A value is served only when its head slot, tip segment, and record
/// checksums all agree. Anything torn is an [`Error`], never a silent byte.
pub trait Store {
    /// Last committed generation. Zero before the first commit.
    fn generation(&self) -> u64;
    /// Stage a record under `key`. It is invisible to [`Store::get`] until
    /// [`Store::commit`] flips it into a segment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::WrongBytes`] when a content-addressed tag is given a
    /// key that is not the BLAKE3 of `bytes`.
    fn insert(&mut self, key: Key, tag: u16, bytes: &[u8]) -> Result<(), Error>;
    /// Append a cumulative segment from the live set and flip the head slot.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sealed`] after [`Store::seal`].
    fn commit(&mut self) -> Result<u64, Error>;
    /// Freeze the store so no further commit can land.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sealed`] if already sealed.
    fn seal(&mut self) -> Result<(), Error>;
    /// Whether `key` is part of the committed generation.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Torn`] when no committed generation verifies.
    fn contains(&self, key: &Key) -> Result<bool, Error>;
    /// Committed `(tag, bytes)` for `key`, or `None` when absent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Torn`] when no committed generation verifies, and
    /// [`Error::Integrity`] when the tip segment or the record checksum fails.
    fn get(&self, key: &Key) -> Result<Option<(u16, Vec<u8>)>, Error>;
    /// Drop historical segments, keeping only the live tip. Returns the bytes
    /// reclaimed from the mapping.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Torn`] when no committed generation verifies.
    fn compact(&mut self) -> Result<usize, Error>;
    /// Reclaim every record outside `keep`: the survivors are rewritten into
    /// one cumulative tip segment, historical segments are dropped, and
    /// staged-but-kept records stay staged. The generation is preserved —
    /// collection is not a commit — and the next commit never resurrects a
    /// collected record. Returns the bytes reclaimed from the mapping.
    ///
    /// This is `smelt gc`'s rewrite step (`crate::gc` computes the keep set).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] or [`Error::Layout`] when the survivor
    /// segment cannot be built, and the mapping errors otherwise.
    fn collect(&mut self, keep: &std::collections::BTreeSet<Key>) -> Result<usize, Error>;
    /// Number of records in the committed generation.
    ///
    /// This probe is unchecked: a store with no verifying generation reports
    /// zero, indistinguishable from empty. Checked reads go through
    /// [`Store::get`] and [`Store::contains`], which return the torn-store
    /// error instead.
    fn len(&self) -> usize;
    /// Whether no record is committed.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Byte storage behind the engine: a [`Vec`] for the RAM backends, or one
/// §1.3 `MAP_SHARED` file mapping for the mapped store. Every engine access
/// goes through this seam, so the mapped arena serves the same bytes the RAM
/// arena writes.
pub(crate) trait Backing: fmt::Debug {
    /// The whole arena: the head, then the segments.
    fn as_slice(&self) -> &[u8];
    /// Mutable whole-arena view: slot writes and the tear lever go here.
    fn as_mut_slice(&mut self) -> &mut [u8];
    /// Append `bytes`, growing the storage.
    ///
    /// # Errors
    ///
    /// Returns the concrete backing's growth error.
    fn extend(&mut self, bytes: &[u8]) -> Result<(), Error>;
    /// Swap in a rebuilt arena (compaction, collection): the storage takes
    /// exactly `arena.len()` bytes.
    ///
    /// # Errors
    ///
    /// Returns the concrete backing's resize error.
    fn replace(&mut self, arena: Vec<u8>) -> Result<(), Error>;
    /// Durability barrier: mapped backings `msync`, RAM is always current.
    ///
    /// # Errors
    ///
    /// Returns the concrete backing's sync error.
    fn sync(&self) -> Result<(), Error>;
    /// A copy of the arena bytes, for byte-identity checks.
    fn to_vec(&self) -> Vec<u8>;
    /// Consume the backing, returning the arena bytes.
    fn into_vec(self: Box<Self>) -> Vec<u8>;
}

/// The [`Vec`] backing: what [`MemoryStore`](crate::MemoryStore) and
/// [`FileStore`](crate::FileStore) hold.
#[derive(Debug)]
pub(crate) struct VecBacking(Vec<u8>);

impl VecBacking {
    /// A fresh arena: the head, zeroed.
    pub(crate) fn new() -> Self {
        Self(vec![0; ARENA_OFF])
    }
}

impl Backing for VecBacking {
    fn as_slice(&self) -> &[u8] {
        &self.0
    }
    fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.0
    }
    fn extend(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }
    fn replace(&mut self, arena: Vec<u8>) -> Result<(), Error> {
        self.0 = arena;
        Ok(())
    }
    fn sync(&self) -> Result<(), Error> {
        Ok(())
    }
    fn to_vec(&self) -> Vec<u8> {
        self.0.clone()
    }
    fn into_vec(self: Box<Self>) -> Vec<u8> {
        self.0
    }
}

/// In-RAM store state shared by every backing buffer.
#[derive(Debug)]
pub(crate) struct Engine {
    /// The head plus the segment arena.
    pub arena: Box<dyn Backing>,
    /// Cumulative live record set, keyed for sorted segment builds.
    pub live: BTreeMap<Key, (u16, Vec<u8>)>,
    /// Last committed generation. Zero before the first commit.
    pub generation: u64,
    pub sealed: bool,
    /// `false` skips the slot CRC — the planted-bug control.
    pub verify: bool,
}

impl Engine {
    /// A fresh empty store with the head zeroed.
    pub(crate) fn new(verify: bool) -> Self {
        Self {
            arena: Box::new(VecBacking::new()),
            live: BTreeMap::new(),
            generation: 0,
            sealed: false,
            verify,
        }
    }

    /// Reopen a store from its serialized mapping. The tip segment repopulates
    /// the live set; a head with no verifying slot reopens empty.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Torn`] when a slot decodes but no segment matches it.
    pub(crate) fn from_bytes(mut arena: Vec<u8>, verify: bool) -> Result<Self, Error> {
        if arena.len() < ARENA_OFF {
            arena.resize(ARENA_OFF, 0);
        }
        Self::from_backing(Box::new(VecBacking(arena)), verify)
    }

    /// Reopen a store from an existing backing. The backing must already
    /// cover the head.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the backing is shorter than the
    /// head, and [`Error::Torn`] when a slot decodes but no segment matches
    /// it.
    pub(crate) fn from_backing(arena: Box<dyn Backing>, verify: bool) -> Result<Self, Error> {
        if arena.as_slice().len() < ARENA_OFF {
            return Err(Error::Truncated);
        }
        let mut engine = Self {
            arena,
            live: BTreeMap::new(),
            generation: 0,
            sealed: false,
            verify,
        };
        if let Some((off, slot)) = engine.committed_tip()? {
            engine.generation = slot.generation;
            let parsed = segment::parse(engine.arena.as_slice(), off)?;
            for entry in parsed.index {
                let (tag, bytes) = segment::payload(parsed.bytes, entry)?;
                engine
                    .live
                    .insert(Key::from_bytes(entry.key), (tag, bytes.to_vec()));
            }
        }
        Ok(engine)
    }

    /// The serialized mapping. Re-feeding it to [`Engine::from_bytes`] is
    /// byte-identical to the store that produced it.
    pub(crate) fn into_arena(self) -> Vec<u8> {
        self.arena.into_vec()
    }

    /// A copy of the arena bytes, for byte-identity checks on backings that
    /// are not RAM.
    pub(crate) fn arena_bytes(&self) -> Vec<u8> {
        self.arena.to_vec()
    }

    /// The durability barrier. RAM backings are always current; the mapped
    /// backing `msync`s.
    ///
    /// # Errors
    ///
    /// Returns the backing's sync error.
    pub(crate) fn sync(&self) -> Result<(), Error> {
        self.arena.sync()
    }

    pub(crate) fn insert(&mut self, key: Key, tag: u16, bytes: &[u8]) -> Result<(), Error> {
        let Some((kind, _)) = Tag::unpack(tag) else {
            return Err(Error::Integrity);
        };
        if kind.content_addressed() && Key::of(bytes) != key {
            return Err(Error::WrongBytes);
        }
        self.live.insert(key, (tag, bytes.to_vec()));
        Ok(())
    }

    pub(crate) fn commit(&mut self) -> Result<u64, Error> {
        if self.sealed {
            return Err(Error::Sealed);
        }
        // The snapshot-per-commit segment format grows the mapping by one
        // live-set image per commit; §2.2.6's watermark shape bounds it —
        // when the history outgrows four live sets (and at least a floor
        // the small stores of M0's gates never reach), the mapping is
        // rewritten to its committed tip before the next append, so a long
        // build's mapping stays bounded by the records it carries. Staged
        // records live in `self.live` across the rewrite and join the next
        // segment; uncommitted work was never durable (§2.3.2). W14's
        // CORPUS-50 build — fifty front-end commits against a growing
        // evidence set — is the first workload the unbounded history
        // bites: the arena ended such a build at 13× its live bytes.
        let live_bytes: usize = self
            .live
            .values()
            .map(|(_, bytes)| bytes.len().saturating_add(64))
            .sum();
        let floor = 64 * 1024 * 1024;
        if self.arena.as_slice().len() > live_bytes.saturating_mul(4).max(floor) {
            self.compact()?;
        }
        let records: Vec<Record<'_>> = self
            .live
            .iter()
            .map(|(key, (tag, bytes))| Record {
                key: *key,
                tag: *tag,
                bytes: bytes.as_slice(),
            })
            .collect();
        let built = segment::build(&records)?;
        self.arena.extend(&built.bytes)?;
        let new_gen = self.generation.checked_add(1).ok_or(Error::Overflow)?;
        let slot = Slot {
            generation: new_gen,
            seg_id: digest_id(&built.digest),
            seg_len: u64::try_from(built.bytes.len()).map_err(|_| Error::Overflow)?,
            seg_crc: built.crc,
        };
        let slot_off = slot_offset(new_gen);
        let encoded = slot.encode();
        let arena = self.arena.as_mut_slice();
        arena[slot_off..slot_off + encoded.len()].copy_from_slice(&encoded);
        self.generation = new_gen;
        Ok(new_gen)
    }

    pub(crate) fn seal(&mut self) -> Result<(), Error> {
        if self.sealed {
            return Err(Error::Sealed);
        }
        self.sealed = true;
        Ok(())
    }

    /// Corrupt the active slot's CRC byte, leaving `seg_id` intact. The
    /// reference model must roll back: this is the planted-bug lever.
    pub(crate) fn tear_active_slot_crc(&mut self) {
        if self.generation == 0 {
            return;
        }
        let slot_off = slot_offset(self.generation);
        let crc_byte = slot_off + 60;
        let arena = self.arena.as_mut_slice();
        if crc_byte < arena.len() {
            arena[crc_byte] ^= 0xFF;
        }
    }

    pub(crate) fn contains(&self, key: &Key) -> Result<bool, Error> {
        Ok(self
            .tip()?
            .is_some_and(|parsed| lookup(parsed.index, key).is_some()))
    }

    pub(crate) fn get(&self, key: &Key) -> Result<Option<(u16, Vec<u8>)>, Error> {
        let Some(parsed) = self.tip()? else {
            return Ok(None);
        };
        let Some(idx) = lookup(parsed.index, key) else {
            return Ok(None);
        };
        let (tag, bytes) = segment::payload(parsed.bytes, &parsed.index[idx])?;
        Ok(Some((tag, bytes.to_vec())))
    }

    pub(crate) fn len(&self) -> usize {
        match self.tip() {
            Ok(Some(parsed)) => parsed.index.len(),
            _ => 0,
        }
    }

    pub(crate) fn compact(&mut self) -> Result<usize, Error> {
        let Some(parsed) = self.tip()? else {
            return Ok(0);
        };
        let mut compacted = vec![0_u8; ARENA_OFF + parsed.bytes.len()];
        compacted[ARENA_OFF..ARENA_OFF + parsed.bytes.len()].copy_from_slice(parsed.bytes);
        let slot_off = slot_offset(self.generation);
        let active = self
            .arena
            .as_slice()
            .get(slot_off..slot_off + SLOT_LEN)
            .ok_or(Error::Truncated)?;
        compacted[slot_off..slot_off + SLOT_LEN].copy_from_slice(active);
        let reclaimed = self.arena.as_slice().len().saturating_sub(compacted.len());
        self.arena.replace(compacted)?;
        Ok(reclaimed)
    }

    pub(crate) fn collect(&mut self, keep: &BTreeSet<Key>) -> Result<usize, Error> {
        // Collection acts on committed generations; a staged-only store keeps
        // its staged set (filtered) and its (empty) arena.
        self.live.retain(|key, _| keep.contains(key));
        if self.generation == 0 {
            return Ok(0);
        }
        let survivors: Vec<Record<'_>> = self
            .live
            .iter()
            .map(|(key, (tag, bytes))| Record {
                key: *key,
                tag: *tag,
                bytes: bytes.as_slice(),
            })
            .collect();
        let before = self.arena.as_slice().len();
        let built = segment::build(&survivors)?;
        let mut arena = vec![0_u8; ARENA_OFF];
        arena.extend_from_slice(&built.bytes);
        // The head must keep pointing at the tip: re-encode the active slot
        // against the rewritten segment, preserving the generation.
        let slot_off = slot_offset(self.generation);
        let slot = Slot {
            generation: self.generation,
            seg_id: digest_id(&built.digest),
            seg_len: u64::try_from(built.bytes.len()).map_err(|_| Error::Overflow)?,
            seg_crc: built.crc,
        };
        let encoded = slot.encode();
        arena[slot_off..slot_off + encoded.len()].copy_from_slice(&encoded);
        let reclaimed = before.saturating_sub(arena.len());
        self.arena.replace(arena)?;
        Ok(reclaimed)
    }

    /// Parsed tip segment, or `None` when the store has no verifying slot.
    fn tip(&self) -> Result<Option<segment::Parsed<'_>>, Error> {
        let Some((off, _slot)) = self.committed_tip()? else {
            return Ok(None);
        };
        segment::parse(self.arena.as_slice(), off).map(Some)
    }

    /// The highest-generation slot whose segment verifies, with its offset.
    fn committed_tip(&self) -> Result<Option<(usize, Slot)>, Error> {
        let mut best: Option<(usize, Slot)> = None;
        let mut decoded_any = false;
        let arena = self.arena.as_slice();
        for slot_off in [SLOT0_OFF, SLOT1_OFF] {
            let Some(raw) = arena.get(slot_off..slot_off + SLOT_LEN) else {
                continue;
            };
            let Ok(slot) = Slot::decode(raw, !self.verify) else {
                continue;
            };
            decoded_any = true;
            let Some(off) = find_segment(arena, slot.seg_id, slot.seg_len, slot.seg_crc) else {
                continue;
            };
            match best {
                Some((_, prior)) if prior.generation >= slot.generation => {}
                _ => best = Some((off, slot)),
            }
        }
        if best.is_none() && decoded_any && arena.len() > ARENA_OFF {
            return Err(Error::Torn);
        }
        Ok(best)
    }
}

/// Walks the arena for the segment whose digest prefix, length, and CRC match
/// the slot's claim. Absent when no segment agrees.
fn find_segment(arena: &[u8], seg_id: u64, seg_len: u64, seg_crc: u32) -> Option<usize> {
    let end = segment::discover_end(arena);
    let mut off = ARENA_OFF;
    while off < end {
        let parsed = segment::parse(arena, off).ok()?;
        let len_matches = u64::try_from(parsed.bytes.len()).is_ok_and(|n| n == seg_len);
        if len_matches && digest_id(&parsed.digest) == seg_id && crc32c(parsed.bytes) == seg_crc {
            return Some(off);
        }
        off += parsed.bytes.len();
    }
    None
}
