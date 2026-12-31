//! Store engine: the two-slot flip commit, seal, lookup, and compaction that
//! every backing buffer shares.
//!
//! The head is two 64-byte slots a sector apart. A commit appends a new
//! immutable segment built from the STAGED records — the delta the cycle
//! actually added (§5 W43's residual fix: the snapshot-per-commit format
//! re-serialized the whole live set per commit, the measured AFTER row's
//! dominant residual) — then flips the inactive slot to point at it. The
//! committed chain is the tip segment plus every segment it builds on
//! (append order); a lookup walks the chain newest-first, so a delta on
//! top of a big base serves base records from the base and delta records
//! from the delta. The newest slot whose claimed segment verifies is the
//! committed generation; an older slot is served only when a newer one is
//! torn. `verify = false` skips the slot [`Slot::decode`] CRC — the
//! planted-bug lever the durability oracle pulls to prove the check is
//! load-bearing.
//!
//! Open and lookup honesty (§3.6 invariant 5): the chain walk validates
//! each segment's STRUCTURE (header, footer, sorted in-bounds index) and
//! the claimed tip's CRC32C — the slot's own claim covers every byte of
//! the segment it names, so a rotted segment fails its claim and the
//! store rolls back to the previous slot (committed values or absence).
//! The whole-segment BLAKE3 digest is the build time's own check; the
//! per-record CRC and content address re-verify at every serve, so no
//! path serves wrong bytes whatever rots where.
//!
//! The arena itself sits behind the [`Backing`] seam: a [`Vec`] for the RAM
//! backends, one §1.3 `MAP_SHARED` file mapping for the mapped store. Every
//! engine access goes through the seam, so a commit writes identical bytes
//! whichever backing holds the arena.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::mem::size_of;

use crate::crc::crc32c;
use crate::error::Error;
use crate::format::{
    ARENA_OFF, IndexEntry, Key, SLOT_LEN, SLOT0_OFF, SLOT1_OFF, SegHeader, Slot, Tag, align_up,
};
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
pub(crate) fn slot_offset(generation: u64) -> usize {
    if generation.is_multiple_of(2) {
        0
    } else {
        SLOT1_OFF
    }
}

/// The content-addressed store contract: a map from [`Key`] to bytes.
///
/// A value is served only when its head slot, chain segment, and record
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
    /// Append a delta segment of the staged records and flip the head slot.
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
    /// [`Error::Integrity`] when the chain segment or the record checksum
    /// fails.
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

/// One link of the committed chain (§5 W43's residual fix): a segment the
/// claimed tip builds on, with its structurally validated index. The delta
/// commits append one link each; the compaction flattens the chain back to
/// one snapshot link.
#[derive(Clone, Debug)]
struct ChainLink {
    /// The segment's offset in the arena.
    offset: usize,
    /// The segment's byte length (the payload window `payload` reads).
    seg_len: usize,
    /// The segment's index (owned, so lookups borrow nothing but the arena).
    index: Vec<IndexEntry>,
}

/// The committed chain's cached view (§5 W43): the newest-first links and
/// the raw head-slot bytes the cache was built from. Every access re-decodes
/// both head slots (64 bytes each) and compares them with the cache's, so a
/// torn slot, a flip the cache never saw, or a rewrite that moved the chain
/// falls back to the structural walk — the tear controls keep their teeth
/// (the planted-bug lever rides the slot decode, not this cache).
#[derive(Debug)]
struct TipCache {
    /// The raw head-slot bytes the cache was built from.
    slot0: [u8; SLOT_LEN],
    slot1: [u8; SLOT_LEN],
    /// The arena length at build time (a compact/collect rewrite moves the
    /// chain without touching the active slot's bytes).
    arena_len: usize,
    /// The chain's links, newest first.
    links: Vec<ChainLink>,
}

/// A served view of the committed chain, borrowed from the engine for the
/// lookup's lifetime.
struct TipView<'a> {
    /// The chain's links, newest first (the cache's owned copy).
    links: std::cell::Ref<'a, Vec<ChainLink>>,
    /// The arena bytes the segments live in.
    arena: &'a [u8],
}

/// In-RAM store state shared by every backing buffer.
#[derive(Debug)]
pub(crate) struct Engine {
    /// The head plus the segment arena.
    pub arena: Box<dyn Backing>,
    /// Cumulative live record set, keyed for sorted segment builds: the
    /// merged view across the chain. The unchanged-insert guard, the
    /// concurrent-writer merge, the collection, and the compaction read it;
    /// served bytes never come from here — they come from the chain's
    /// segments, so a torn payload is refused at serve time.
    pub live: BTreeMap<Key, (u16, Vec<u8>)>,
    /// Whether `live` carries the committed chain's records. The open path
    /// leaves the map empty and answers lookups from the chain's segments;
    /// the set materializes lazily on the paths that need it whole (the
    /// collection and the compaction), while the unchanged-insert guard
    /// falls back to a verified chain lookup.
    live_loaded: bool,
    /// Records staged since the last commit — the delta's source (§5 W43's
    /// residual fix): a commit appends ONLY these bytes, not the whole live
    /// set the snapshot-per-commit format re-serialized.
    pub(crate) staged: BTreeMap<Key, (u16, Vec<u8>)>,
    /// Last committed generation. Zero before the first commit.
    pub generation: u64,
    pub sealed: bool,
    /// `false` skips the slot CRC — the planted-bug control.
    pub verify: bool,
    /// Whether the last rewrite (compaction, collection) replaced the
    /// arena: the file store's next persist must replace the whole file
    /// instead of appending the delta (the arena's prefix no longer is
    /// the file's prefix). Cleared by the persist that lands the
    /// rewritten arena.
    pub(crate) arena_rewritten: std::cell::Cell<bool>,
    /// The byte range of the LAST commit's delta inside the arena (§2.2.1's
    /// "append manifest" step): the file store's persist appends exactly
    /// these bytes and writes the flipped slot in place — never a
    /// truncating whole-file write, so a partial write costs only the
    /// tail's bytes (the head's previous claim still verifies and the
    /// walk rolls back, §2.2.1) instead of tearing the head and resetting
    /// the store. Cleared by every arena rewrite and reopen.
    last_delta: std::cell::Cell<Option<(usize, usize)>>,
    /// The parsed chain cache; `None` before the first walk and after every
    /// arena rewrite or slot flip this engine did not itself cache.
    tip_cache: std::cell::RefCell<Option<TipCache>>,
}

impl Engine {
    /// A fresh empty store with the head zeroed.
    pub(crate) fn new(verify: bool) -> Self {
        Self {
            arena: Box::new(VecBacking::new()),
            live: BTreeMap::new(),
            live_loaded: true,
            staged: BTreeMap::new(),
            generation: 0,
            sealed: false,
            verify,
            arena_rewritten: std::cell::Cell::new(false),
            last_delta: std::cell::Cell::new(None),
            tip_cache: std::cell::RefCell::new(None),
        }
    }

    /// Reopen a store from its serialized mapping. The committed chain's
    /// index repopulates the tip view; the live set stays lazy until a
    /// path needs it whole, and every served record still verifies its CRC
    /// and content address at serve time. A head with no verifying slot
    /// reopens empty.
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
            live_loaded: false,
            staged: BTreeMap::new(),
            generation: 0,
            sealed: false,
            verify,
            arena_rewritten: std::cell::Cell::new(false),
            last_delta: std::cell::Cell::new(None),
            tip_cache: std::cell::RefCell::new(None),
        };
        if let Some((links, slot)) = engine.committed_chain()? {
            engine.generation = slot.generation;
            // The live set is NOT populated here: the open path only needs
            // the chain's index (the tip cache below), and the eager
            // per-record CRC + copy of a large evidence store was the open
            // edge's dominant cost (W124). `ensure_live` materializes the
            // set when a whole-set path runs; lookups serve from the
            // chain's segments and verify the record at serve time.
            let cache = TipCache {
                slot0: engine.arena.as_slice()[SLOT0_OFF..SLOT0_OFF + SLOT_LEN]
                    .try_into()
                    .expect("the slot is SLOT_LEN bytes"),
                slot1: engine.arena.as_slice()[SLOT1_OFF..SLOT1_OFF + SLOT_LEN]
                    .try_into()
                    .expect("the slot is SLOT_LEN bytes"),
                arena_len: engine.arena.as_slice().len(),
                links,
            };
            *engine.tip_cache.borrow_mut() = Some(cache);
        }
        Ok(engine)
    }

    /// Materialize the committed chain into `live` (oldest link first, so
    /// the newest record wins), keeping any locally inserted records as
    /// the newest. Called by the whole-set paths (compaction, collection,
    /// the rare whole-file merge); every record verifies its CRC and
    /// content address as it enters.
    ///
    /// # Errors
    ///
    /// Returns the committed chain's or a record's integrity failure.
    pub(crate) fn ensure_live(&mut self) -> Result<(), Error> {
        if self.live_loaded {
            return Ok(());
        }
        let own = std::mem::take(&mut self.live);
        if let Some((links, _slot)) = self.committed_chain()? {
            let Self { arena, live, .. } = self;
            let arena = arena.as_slice();
            for link in links.iter().rev() {
                let segment_bytes = &arena[link.offset..link.offset + link.seg_len];
                for entry in &link.index {
                    let (tag, bytes) = segment::payload(segment_bytes, entry)?;
                    live.insert(Key::from_bytes(entry.key), (tag, bytes.to_vec()));
                }
            }
        }
        for (key, record) in own {
            self.live.insert(key, record);
        }
        self.live_loaded = true;
        Ok(())
    }

    /// The live-set bytes estimate the commit watermark reads: the cached
    /// chain's indexed payload lengths plus the locally inserted records.
    /// A restated key counts twice — the estimate errs high, so the
    /// watermark never compacts early.
    fn live_bytes_estimate(&self) -> usize {
        let mut total = 0_usize;
        if let Some(cache) = self.tip_cache.borrow().as_ref() {
            for link in &cache.links {
                for entry in &link.index {
                    total = total.saturating_add(entry.len as usize).saturating_add(64);
                }
            }
        }
        for (_, bytes) in self.live.values() {
            total = total.saturating_add(bytes.len()).saturating_add(64);
        }
        total
    }

    /// The byte range of the last commit's delta inside the arena (the
    /// bytes the file store's persist appends): `None` before the first
    /// commit and after every arena rewrite or reopen.
    pub(crate) fn last_delta_range(&self) -> Option<(usize, usize)> {
        self.last_delta.get()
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
        // The no-change commit's guard (§5 W43): a record the live set
        // already carries unchanged — the warm re-ingest's shape, same
        // bytes, same keys — stages nothing new, so the next commit has
        // nothing to build. When the live set is still lazy the committed
        // record is consulted through its verified chain lookup (W124).
        let unchanged = match self.live.get(&key) {
            Some((staged_tag, staged_bytes)) => {
                *staged_tag == tag && staged_bytes.as_slice() == bytes
            }
            None if self.live_loaded => false,
            None => matches!(
                self.get(&key)?,
                Some((staged_tag, staged_bytes))
                    if staged_tag == tag && staged_bytes.as_slice() == bytes
            ),
        };
        if !unchanged {
            self.staged.insert(key, (tag, bytes.to_vec()));
        }
        self.live.insert(key, (tag, bytes.to_vec()));
        Ok(())
    }

    pub(crate) fn commit(&mut self) -> Result<u64, Error> {
        if self.sealed {
            return Err(Error::Sealed);
        }
        // The no-change commit (§5 W43): nothing staged — no segment, no
        // slot flip, no generation bump. The warm cycle's post-ingest
        // commit (and any caller that re-commits an unchanged set) answered
        // "already built" by building a full segment for it; the durable
        // tip is already the answer, and rewriting it is the cost the row
        // measured. Uncommitted work was never durable (§2.3.2) — there is
        // none here by construction.
        if self.staged.is_empty() {
            // The persist must not re-append a PREVIOUS commit's delta: the
            // durable tip is already the answer.
            self.last_delta.set(None);
            return Ok(self.generation);
        }
        let started = std::time::Instant::now();
        // The delta-per-commit chain grows the mapping by one staged-set
        // image per commit; §2.2.6's watermark shape bounds it — when the
        // history outgrows four live sets (and at least a floor the small
        // stores of M0's gates never reach), the mapping is rewritten to
        // one flattened snapshot before the next append, so a long build's
        // mapping stays bounded by the records it carries. Staged records
        // live in `self.staged` across the rewrite and join the next delta;
        // uncommitted work was never durable (§2.3.2).
        let live_bytes = self.live_bytes_estimate();
        let floor = 64 * 1024 * 1024;
        if self.arena.as_slice().len() > live_bytes.saturating_mul(4).max(floor) {
            self.compact()?;
        }
        let records: Vec<Record<'_>> = self
            .staged
            .iter()
            .map(|(key, (tag, bytes))| Record {
                key: *key,
                tag: *tag,
                bytes: bytes.as_slice(),
            })
            .collect();
        let build_started = std::time::Instant::now();
        let built = segment::build(&records)?;
        crate::stats::add_us(
            crate::stats::SEGMENT_BUILD,
            crate::stats::elapsed_us(build_started.elapsed()),
        );
        crate::stats::add_bytes(crate::stats::SEGMENT_BUILD, built.bytes.len() as u64);
        crate::stats::bump(crate::stats::SEGMENT_BUILD);
        let extend_started = std::time::Instant::now();
        let delta_start = self.arena.as_slice().len();
        self.arena.extend(&built.bytes)?;
        self.last_delta
            .set(Some((delta_start, delta_start + built.bytes.len())));
        crate::stats::add_us(
            crate::stats::ARENA_EXTEND,
            crate::stats::elapsed_us(extend_started.elapsed()),
        );
        crate::stats::add_bytes(crate::stats::ARENA_EXTEND, built.bytes.len() as u64);
        crate::stats::bump(crate::stats::ARENA_EXTEND);
        crate::stats::add_us(
            crate::stats::STORE_COMMIT,
            crate::stats::elapsed_us(started.elapsed()),
        );
        crate::stats::add_bytes(crate::stats::STORE_COMMIT, built.bytes.len() as u64);
        crate::stats::bump(crate::stats::STORE_COMMIT);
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
        {
            let arena = self.arena.as_slice();
            self.refresh_tip_cache_after_commit(built, arena);
        }
        // The delta landed: its staged records are durable in the segment —
        // they JOIN the live set. The invariant is durability's own: every
        // committed record is a live record, and the one path that breaks
        // it is a rebuild's engine swap (`rebuild_from_file`'s short-file
        // arm starts a fresh engine whose live set is empty while the
        // writer's staged intent rides across) — a later compaction or
        // collection built from that empty live set would erase every
        // record committed before the rebuild. The staged values are the
        // newest by construction (the delta IS the staged set), so the
        // fold is idempotent on the normal insert path (which already
        // carries them in `live`), and the next commit stages only what
        // arrives from here.
        for (key, record) in std::mem::take(&mut self.staged) {
            self.live.insert(key, record);
        }
        Ok(new_gen)
    }

    /// The delta's link joins the chain cache (§5 W43's residual fix): the
    /// commit hands the cache the index it just built — no re-walk, no
    /// re-parse. A cache a tear or a rewrite invalidated rebuilds through
    /// the structural walk on the next access.
    fn refresh_tip_cache_after_commit(&self, built: segment::Built, arena: &[u8]) {
        let slot0: [u8; SLOT_LEN] = arena[SLOT0_OFF..SLOT0_OFF + SLOT_LEN]
            .try_into()
            .expect("the slot is SLOT_LEN bytes");
        let slot1: [u8; SLOT_LEN] = arena[SLOT1_OFF..SLOT1_OFF + SLOT_LEN]
            .try_into()
            .expect("the slot is SLOT_LEN bytes");
        let fresh = self
            .tip_cache
            .borrow()
            .as_ref()
            .is_some_and(|cached| cached.slot0 == slot0 && cached.slot1 == slot1);
        if fresh {
            // The delta PREPENDS: the chain's links are newest-first, so a
            // key the delta re-states (the certificate rewrite's shape) is
            // resolved from the delta, never from the base's stale copy.
            let links = std::iter::once(ChainLink {
                offset: arena.len() - built.bytes.len(),
                seg_len: built.bytes.len(),
                index: built.index,
            })
            .chain(
                self.tip_cache
                    .borrow()
                    .as_ref()
                    .expect("the fresh cache holds")
                    .links
                    .iter()
                    .cloned(),
            )
            .collect::<Vec<ChainLink>>();
            *self.tip_cache.borrow_mut() = Some(TipCache {
                slot0,
                slot1,
                arena_len: arena.len(),
                links,
            });
        } else {
            // The cache was absent or stale: the next access rebuilds it
            // through the structural walk. Clear it so the compare never
            // serves a stale chain.
            *self.tip_cache.borrow_mut() = None;
        }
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
        self.tip_cache.borrow_mut().take();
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

    /// Flip one payload byte of the key's committed record, inside the
    /// segment (the slot bytes stay intact). The planted-bug lever for the
    /// chain's per-record guarantee: the serve-time record CRC must
    /// refuse the bytes, cache or no cache (§3.6 invariant 5).
    pub(crate) fn tear_record_payload(&mut self, key: &Key) {
        let start = {
            let Ok(Some(view)) = self.cached_tip() else {
                return;
            };
            let mut found = None;
            for link in view.links.iter() {
                if let Some(idx) = lookup(&link.index, key) {
                    let entry = link.index[idx];
                    let (relative, _) = crate::format::unpack_place(entry.place);
                    found = Some(link.offset + usize::try_from(relative).unwrap_or(usize::MAX));
                    break;
                }
            }
            match found {
                Some(start) => start,
                None => return,
            }
        };
        let arena = self.arena.as_mut_slice();
        if start < arena.len() {
            arena[start] ^= 0xFF;
        }
    }

    pub(crate) fn contains(&self, key: &Key) -> Result<bool, Error> {
        let Some(view) = self.cached_tip()? else {
            return Ok(false);
        };
        Ok(view
            .links
            .iter()
            .any(|link| lookup(&link.index, key).is_some()))
    }

    pub(crate) fn get(&self, key: &Key) -> Result<Option<(u16, Vec<u8>)>, Error> {
        let Some(view) = self.cached_tip()? else {
            return Ok(None);
        };
        // Newest link first: a delta record wins over a base record with the
        // same key (the certificate rewrite's shape).
        for link in view.links.iter() {
            let Some(idx) = lookup(&link.index, key) else {
                continue;
            };
            let entry = &link.index[idx];
            let segment_bytes = &view.arena[link.offset..link.offset + link.seg_len];
            // `payload` re-verifies the record CRC and the content address at
            // serve time — every served byte's integrity holds regardless of
            // the cached index (§3.6 invariant 5: never wrong bytes).
            return segment::payload(segment_bytes, entry)
                .map(|(tag, bytes)| (tag, bytes.to_vec()))
                .map(Some);
        }
        Ok(None)
    }

    pub(crate) fn len(&self) -> usize {
        // The COMMITTED generation's record count, not the RAM live set: a
        // torn slot rolls the served chain back to the prior generation,
        // and this probe must roll back with it (the mmap_arena rollback
        // control pins exactly that). Distinct keys across the chain's
        // links — a delta that re-states a base key counts once.
        match self.cached_tip() {
            Ok(Some(view)) => {
                let mut keys = std::collections::BTreeSet::new();
                for link in view.links.iter() {
                    for entry in &link.index {
                        keys.insert(entry.key);
                    }
                }
                keys.len()
            }
            _ => 0,
        }
    }

    /// The committed chain through the cache (§5 W43). The head slots (64
    /// bytes each) and the arena length are re-read on every access and
    /// compared with what the cache was built from; any mismatch — a torn
    /// slot, a flipped generation, a rewrite that moved the chain —
    /// falls back to the structural walk and repopulates the cache. The
    /// segment bytes themselves are immutable once written (commits
    /// append), so a cache hit serves the same verified view.
    fn cached_tip(&self) -> Result<Option<TipView<'_>>, Error> {
        let arena = self.arena.as_slice();
        let slot0 = arena
            .get(SLOT0_OFF..SLOT0_OFF + SLOT_LEN)
            .ok_or(Error::Truncated)?;
        let slot1 = arena
            .get(SLOT1_OFF..SLOT1_OFF + SLOT_LEN)
            .ok_or(Error::Truncated)?;
        let arena_len = arena.len();
        if let Some(cached) = self.tip_cache.borrow().as_ref()
            && cached.slot0.as_slice() == slot0
            && cached.slot1.as_slice() == slot1
            && cached.arena_len == arena_len
        {
            let cache = self.tip_cache.borrow();
            return Ok(Some(TipView {
                links: std::cell::Ref::map(cache, |cache| {
                    &cache.as_ref().expect("the cache holds").links
                }),
                arena,
            }));
        }
        let Some((links, _slot)) = self.committed_chain()? else {
            *self.tip_cache.borrow_mut() = None;
            return Ok(None);
        };
        let cache = TipCache {
            slot0: slot0.try_into().expect("the slot is SLOT_LEN bytes"),
            slot1: slot1.try_into().expect("the slot is SLOT_LEN bytes"),
            arena_len,
            links,
        };
        *self.tip_cache.borrow_mut() = Some(cache);
        let cache = self.tip_cache.borrow();
        Ok(Some(TipView {
            links: std::cell::Ref::map(cache, |cache| {
                &cache.as_ref().expect("the cache holds").links
            }),
            arena,
        }))
    }

    pub(crate) fn compact(&mut self) -> Result<usize, Error> {
        let started = std::time::Instant::now();
        let compacted_len = self.compact_inner()?;
        crate::stats::add_us(
            crate::stats::STORE_COMPACT,
            crate::stats::elapsed_us(started.elapsed()),
        );
        crate::stats::add_bytes(crate::stats::STORE_COMPACT, compacted_len as u64);
        crate::stats::bump(crate::stats::STORE_COMPACT);
        Ok(compacted_len)
    }

    /// Flatten the chain to one snapshot: the merged live set re-serializes
    /// into a single segment, the mapping takes exactly those bytes, and
    /// the active slot re-encodes against the new segment at the SAME
    /// generation (compaction is not a commit). The chain's cached view is
    /// dropped — the next access walks the flattened arena.
    fn compact_inner(&mut self) -> Result<usize, Error> {
        self.ensure_live()?;
        self.tip_cache.borrow_mut().take();
        self.last_delta.set(None);
        if self.generation == 0 || self.live.is_empty() {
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
        let built = segment::build(&survivors)?;
        let mut compacted = vec![0_u8; ARENA_OFF];
        compacted.extend_from_slice(&built.bytes);
        let slot_off = slot_offset(self.generation);
        let slot = Slot {
            generation: self.generation,
            seg_id: digest_id(&built.digest),
            seg_len: u64::try_from(built.bytes.len()).map_err(|_| Error::Overflow)?,
            seg_crc: built.crc,
        };
        let encoded = slot.encode();
        compacted[slot_off..slot_off + SLOT_LEN].copy_from_slice(&encoded);
        let reclaimed = self.arena.as_slice().len().saturating_sub(compacted.len());
        self.arena.replace(compacted)?;
        self.arena_rewritten.set(true);
        Ok(reclaimed)
    }

    pub(crate) fn collect(&mut self, keep: &BTreeSet<Key>) -> Result<usize, Error> {
        // Collection acts on committed generations; a staged-only store keeps
        // its staged set (filtered) and its (empty) arena.
        self.ensure_live()?;
        self.tip_cache.borrow_mut().take();
        self.last_delta.set(None);
        self.live.retain(|key, _| keep.contains(key));
        self.staged.retain(|key, _| keep.contains(key));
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
        arena[slot_off..slot_off + SLOT_LEN].copy_from_slice(&encoded);
        let reclaimed = before.saturating_sub(arena.len());
        self.arena.replace(arena)?;
        self.arena_rewritten.set(true);
        Ok(reclaimed)
    }

    /// The committed chain, newest link last (append order), with the slot
    /// that claimed it. The walk validates each segment's structure (header,
    /// footer, sorted in-bounds index — no payload bytes read) and the
    /// claimed tip's CRC32C — the slot's own claim over every byte it names.
    /// The highest-generation slot whose claim verifies wins; a slot that
    /// decodes but claims nothing verifying is the tear the rollback rule
    /// answers.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Torn`] when a slot decodes but no segment matches it.
    fn committed_chain(&self) -> Result<Option<(Vec<ChainLink>, Slot)>, Error> {
        let arena = self.arena.as_slice();
        // The structural walk, oldest → newest. A segment whose structure
        // fails ends the walk: the bytes past it were never the tip of a
        // claim that verifies (the appended-but-unflipped tail §2.2.1
        // treats as absent).
        let mut walked: Vec<ChainLink> = Vec::new();
        let mut off = ARENA_OFF;
        while off + size_of::<SegHeader>() <= arena.len() {
            let Ok(parsed) = segment::parse_structure(arena, off) else {
                break;
            };
            crate::stats::add_bytes(crate::stats::SEGMENT_PARSE, parsed.len as u64);
            crate::stats::bump(crate::stats::SEGMENT_PARSE);
            walked.push(ChainLink {
                offset: off,
                seg_len: parsed.len,
                index: parsed.index.to_vec(),
            });
            off = align_up(off + parsed.len, 16)?;
        }
        let mut best: Option<(usize, Slot)> = None;
        let mut decoded_any = false;
        for slot_off in [SLOT0_OFF, SLOT1_OFF] {
            let Some(raw) = arena.get(slot_off..slot_off + SLOT_LEN) else {
                continue;
            };
            let Ok(slot) = Slot::decode(raw, !self.verify) else {
                continue;
            };
            decoded_any = true;
            // The claim: a walked segment of the claimed length whose CRC32C
            // is the slot's — the claim covers every byte, so a rotted
            // segment never matches and the slot rolls back. The match
            // resolves to the NEWEST walked segment with those bytes (the
            // M1 newest-first fix): a concurrent writer whose snapshot
            // predates a predecessor's commit re-appends byte-identical
            // segments (the deterministic build re-serializes the same
            // records), and the first-match resolution truncated the chain
            // at the OLDER duplicate — every later commit went blind and
            // the lookups served stale records. A commit appends, so the
            // slot names the segment it just appended: the last match.
            let claimed = walked.iter().enumerate().rev().find(|(_, link)| {
                u64::try_from(link.seg_len).is_ok_and(|len| len == slot.seg_len)
                    && crc32c(&arena[link.offset..link.offset + link.seg_len]) == slot.seg_crc
            });
            let Some((position, _link)) = claimed else {
                continue;
            };
            match best {
                Some((_, prior)) if prior.generation >= slot.generation => {}
                _ => best = Some((position, slot)),
            }
        }
        let Some((position, slot)) = best else {
            if decoded_any && arena.len() > ARENA_OFF {
                return Err(Error::Torn);
            }
            return Ok(None);
        };
        let mut links = walked;
        links.truncate(position + 1);
        links.reverse();
        Ok(Some((links, slot)))
    }

    /// The end of the arena's structurally walkable prefix: the head plus
    /// every segment whose structure parses. Bytes past it are a torn tail
    /// (a crashed writer's partial append); a later append must not follow
    /// them, or its segment is unreachable through every walk.
    pub(crate) fn walkable_len(&self) -> usize {
        let arena = self.arena.as_slice();
        let mut off = ARENA_OFF;
        while off + size_of::<SegHeader>() <= arena.len() {
            let Ok(parsed) = segment::parse_structure(arena, off) else {
                break;
            };
            let Ok(next) = align_up(off + parsed.len, 16) else {
                break;
            };
            if next <= off {
                break;
            }
            off = next;
        }
        off.min(arena.len())
    }

    /// Drop a torn tail past the walkable prefix (a partial append from a
    /// crashed writer). Returns whether the arena was trimmed; the file
    /// store must then replace the backing file so the next append lands at
    /// the walkable end instead of after the torn bytes.
    ///
    /// # Errors
    ///
    /// Returns the backing's replace error.
    pub(crate) fn trim_torn_tail(&mut self) -> Result<bool, Error> {
        let end = self.walkable_len();
        if end >= self.arena.as_slice().len() {
            return Ok(false);
        }
        let prefix = self.arena.as_slice()[..end].to_vec();
        self.arena.replace(prefix)?;
        self.tip_cache.borrow_mut().take();
        self.last_delta.set(None);
        Ok(true)
    }

    /// Adopt a concurrent writer's appended tail (§2.2.1's re-read head, the
    /// watermark-bounded shape the file store drives): the file's head slots
    /// replace this engine's, the appended bytes join the arena, the chain
    /// rebuilds against the adopted claims, and the records the adopted
    /// links carry join `live` UNSTAGED — they are durable in the file
    /// already, so this engine's next delta must not re-serialize them.
    /// This engine's generation becomes the file's newest so the next slot
    /// flip lands on the right parity.
    ///
    /// # Errors
    ///
    /// Returns the walk's or the served records' integrity errors.
    pub(crate) fn adopt_appended(
        &mut self,
        slot0: &[u8; SLOT_LEN],
        slot1: &[u8; SLOT_LEN],
        tail: &[u8],
    ) -> Result<(), Error> {
        self.tip_cache.borrow_mut().take();
        {
            let arena = self.arena.as_mut_slice();
            arena[SLOT0_OFF..SLOT0_OFF + SLOT_LEN].copy_from_slice(slot0);
            arena[SLOT1_OFF..SLOT1_OFF + SLOT_LEN].copy_from_slice(slot1);
        }
        let old_len = self.arena.as_slice().len();
        self.arena.extend(tail)?;
        if let Some((links, slot)) = self.committed_chain()? {
            self.generation = slot.generation;
            for link in links.iter().filter(|link| link.offset >= old_len) {
                let segment_bytes = &self.arena.as_slice()[link.offset..link.offset + link.seg_len];
                for entry in &link.index {
                    let (tag, bytes) = segment::payload(segment_bytes, entry)?;
                    let key = Key::from_bytes(entry.key);
                    // The adopted tail is the file's committed newest (the
                    // M1 newest-first fix): it OVERWRITES this writer's
                    // stale live copy for a restated key — the old
                    // `or_insert` kept the stale value and the next merge
                    // or collection read it as the answer. The writer's own
                    // staged intent is the one exception: its delta lands
                    // after the adopted tail, so the staged value is the
                    // newest and stays.
                    if self.live_loaded && !self.staged.contains_key(&key) {
                        self.live.insert(key, (tag, bytes.to_vec()));
                    }
                }
            }
        }
        Ok(())
    }
}

/// The delta commit (§5 W43's residual fix) and the no-change guard, at
/// the engine's own surface.
#[cfg(test)]
mod delta_commit_tests {
    use super::Engine;
    use crate::format::{Key, Tag};

    #[test]
    fn a_delta_commit_appends_only_the_staged_records() {
        let mut engine = Engine::new(true);
        let mut keys = Vec::new();
        for index in 0..40_u8 {
            let bytes = vec![index; 2048];
            let key = Key::of(&bytes);
            engine
                .insert(key, Tag::Blob.pack(false), &bytes)
                .expect("the record inserts");
            keys.push(key);
        }
        engine.commit().expect("the base commits");
        let base_len = engine.arena.as_slice().len();

        let one = b"the one changed record".to_vec();
        engine
            .insert(Key::of(&one), Tag::Blob.pack(false), &one)
            .expect("the delta record stages");
        engine.commit().expect("the delta commits");
        let grew = engine.arena.as_slice().len() - base_len;
        assert!(
            grew < 1024,
            "the delta commit appended {grew} bytes — the staged record's \
             segment, not a whole live-set image"
        );
        // The chain serves the base records and the delta record alike.
        let (tag, served) = engine
            .get(&keys[7])
            .expect("the base record serves")
            .expect("the base record is present");
        assert_eq!(tag, Tag::Blob.pack(false));
        assert_eq!(served, vec![7_u8; 2048]);
        assert_eq!(
            engine
                .get(&Key::of(&one))
                .expect("the delta record serves")
                .expect("present"),
            (Tag::Blob.pack(false), one)
        );
    }

    /// The rewrite shape the certificate rides: a delta that re-states a
    /// key the base already carries must serve the DELTA's bytes — the
    /// chain lookup is newest-first, and the commit-time cache update
    /// keeps that order (the gc's keep-set expansion read the stale
    /// certificate exactly here).
    #[test]
    fn a_restated_key_serves_the_delta_copy() {
        let mut engine = Engine::new(true);
        let v1 = b"the certificate, first generation".to_vec();
        let key = Key::of(&v1);
        engine
            .insert(key, Tag::Blob.pack(false), &v1)
            .expect("the base record inserts");
        engine.commit().expect("the base commits");

        let v2 = b"the certificate, second generation, longer body".to_vec();
        engine
            .insert(key, Tag::Certificate.pack(false), &v2)
            .expect("the delta record stages");
        engine.commit().expect("the delta commits");

        let (tag, served) = engine
            .get(&key)
            .expect("the record serves")
            .expect("the record is present");
        assert_eq!(tag, Tag::Certificate.pack(false));
        assert_eq!(served, v2, "the newest copy wins the lookup");
    }

    /// W124: a reopened store answers from the chain without eagerly
    /// populating the live set; the unchanged-insert guard still sees the
    /// committed record and the collection materializes the set from the
    /// chain before it rewrites the survivors.
    #[test]
    fn a_reopened_store_stays_lazy_and_its_whole_set_paths_still_see_records() {
        use std::collections::BTreeSet;
        let mut engine = Engine::new(true);
        let mut keys = Vec::new();
        for index in 0..8_u8 {
            let bytes = vec![index; 512];
            let key = Key::of(&bytes);
            engine
                .insert(key, Tag::Blob.pack(false), &bytes)
                .expect("the record inserts");
            keys.push(key);
        }
        engine.commit().expect("the base commits");
        let generation = engine.generation;
        let arena = engine.into_arena();
        let mut reopened = Engine::from_bytes(arena, true).expect("the store reopens");
        assert!(
            reopened.live.is_empty(),
            "the reopen does not populate the live set eagerly"
        );
        for index in 0..8_u8 {
            let bytes = vec![index; 512];
            reopened
                .insert(keys[usize::from(index)], Tag::Blob.pack(false), &bytes)
                .expect("the unchanged record is accepted");
        }
        assert_eq!(
            reopened.commit().expect("the no-change commit answers"),
            generation,
            "the unchanged records stage nothing"
        );
        let mut keep = BTreeSet::new();
        keep.insert(keys[3]);
        let reclaimed = reopened.collect(&keep).expect("the collection runs");
        assert!(reclaimed > 0, "the collection reclaims the dropped records");
        let served = reopened
            .get(&keys[3])
            .expect("the survivor serves")
            .expect("the survivor is present");
        assert_eq!(served.1, vec![3_u8; 512]);
        assert!(
            reopened
                .get(&keys[0])
                .expect("the dropped key answers")
                .is_none()
        );
    }

    /// The M1 newest-first planted control, at the claim resolution: a
    /// concurrent writer whose snapshot predates a predecessor's commit
    /// re-appends a byte-identical segment (the deterministic build
    /// re-serializes the same records — the m5 selection flow's shape), so
    /// the chain carries a duplicate and the newest slot claims the LATER
    /// copy. The claim must resolve to the newest matching segment: the
    /// first-match resolution truncated the chain at the OLDER duplicate
    /// and every record committed between the original and the duplicate
    /// went blind — the lookups served stale records (serving absence or
    /// an older record when a newer exists is the violation). The record
    /// between the two copies must serve; the tear lever keeps its teeth
    /// because the CRC claim still verifies the claimed bytes.
    #[test]
    fn a_duplicate_segment_never_blinds_records_committed_after_the_original() {
        use crate::format::{SLOT_LEN, SLOT1_OFF, Slot};
        let mut engine = Engine::new(true);
        let first = b"the identity record".to_vec();
        let key_first = Key::of(&first);
        engine
            .insert(key_first, Tag::Blob.pack(false), &first)
            .expect("the first record inserts");
        engine.commit().expect("the first commit lands");
        let (first_off, first_len, first_crc, first_id) = {
            let arena = engine.arena.as_slice();
            let slot = Slot::decode(&arena[SLOT1_OFF..SLOT1_OFF + SLOT_LEN], false)
                .expect("the gen-1 slot decodes");
            (
                crate::format::ARENA_OFF,
                slot.seg_len,
                slot.seg_crc,
                slot.seg_id,
            )
        };
        let second = b"the selection record, committed between the copies".to_vec();
        let key_second = Key::of(&second);
        engine
            .insert(key_second, Tag::Selection.pack(false), &second)
            .expect("the second record inserts");
        engine.commit().expect("the second commit lands");

        // Plant the duplicate: the first segment's bytes append again and
        // gen 3's slot claims the LATER copy (a concurrent writer's
        // byte-identical re-commit that committed last; the two-slot flip
        // overwrites the gen-1 claim the same way).
        {
            let duplicate_len = first_len;
            let first_len = usize::try_from(first_len).expect("the segment length fits");
            let duplicate = engine.arena.as_slice()[first_off..first_off + first_len].to_vec();
            engine
                .arena
                .extend(&duplicate)
                .expect("the duplicate appends");
            let slot = Slot {
                generation: 3,
                seg_id: first_id,
                seg_len: duplicate_len,
                seg_crc: first_crc,
            };
            let encoded = slot.encode();
            let arena = engine.arena.as_mut_slice();
            arena[SLOT1_OFF..SLOT1_OFF + SLOT_LEN].copy_from_slice(&encoded);
        }
        let reopened = Engine::from_bytes(engine.arena.to_vec(), true).expect("the file reopens");
        assert_eq!(
            reopened.generation, 3,
            "the newest slot's generation is committed"
        );
        let (tag, served) = reopened
            .get(&key_second)
            .expect("the store probes")
            .expect("the record committed between the duplicate copies serves");
        assert_eq!(tag, Tag::Selection.pack(false));
        assert_eq!(
            served, second,
            "the newest-first lookup serves the record the duplicate's \
             first-match truncation blinded"
        );
        assert_eq!(
            reopened.len(),
            2,
            "the chain's distinct-key count carries both records (the \
             duplicate counts once), never the truncated prefix's count"
        );
    }

    #[test]
    fn a_no_change_commit_still_appends_nothing() {
        let mut engine = Engine::new(true);
        let bytes = b"the record".to_vec();
        let key = Key::of(&bytes);
        engine
            .insert(key, Tag::Blob.pack(false), &bytes)
            .expect("the record inserts");
        engine.commit().expect("the base commits");
        let generation = engine.generation;
        let len = engine.arena.as_slice().len();
        engine
            .insert(key, Tag::Blob.pack(false), &bytes)
            .expect("the re-stage answers");
        assert_eq!(
            engine.commit().expect("the no-change commit answers"),
            generation,
            "the generation does not move"
        );
        assert_eq!(
            engine.arena.as_slice().len(),
            len,
            "the arena does not grow"
        );
    }
}
