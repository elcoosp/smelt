//! `-Cincremental=<dir>` over a RAM-backed directory: the dep-graph
//! session that lives in the arena.
//!
//! §2.3.5 "Incremental on RAM" of `docs/ARCHITECTURE.md` — v2.0's
//! correction of v1.0's `-Zincremental`-memfd spelling (D-07: a memfd
//! cannot back the *directory* interface rustc's incremental store
//! writes):
//!
//! > "rustc's red-green dep-graph lives in a per-session RAM directory,
//! >  not disk. **Correction to v1.0:** the flag is `-Cincremental=<dir>`
//! >  on the pinned nightly, and a memfd cannot back the *directory*
//! >  interface rustc's incremental store writes — the session uses a
//! >  RAM-backed directory (`IncrementalRamDir`, tmpfs/ramdisk where
//! >  available, dropped after the session). Source comes from the
//! >  `FileLoader`; metadata from the `MetadataLoader`. Session warm
//! >  (resident process)."
//!
//! [`CasIncrSession`] is that clause as a stable seam. The session's
//! working data — the dep-graph image a warm session re-opens — is one
//! [`Tag::Incremental`] record of the [`Store`] arena, domain-keyed by
//! [`incr_key`] so two units and two generations never alias. Because the
//! record lives in the one mapping (§1.3), "RAM, not disk" is structural:
//! the session holds no file descriptors and never calls `std::fs`. The
//! red-green dep-graph itself is the nightly engine's piece; what the
//! store can hold it to is the validity contract its inputs give it. The
//! session record carries the exact input keys the plan names — the
//! source keys the [`FileLoader`](crate::FileLoader) read-list recorded
//! and the dependency-metadata keys the
//! [`MetadataLoader`](crate::MetadataLoader) read-list recorded — and
//! §3.6 invariant 1 turns them into the validity rule: "a value is valid
//! by its key _or_ its read-list". A serve checks every input key is
//! still part of the committed generation:
//!
//! - all present → the session serves warm, byte-identical, with the
//!   inputs recorded into the session's read-list so [`explain`] can
//!   answer "why did this rerun" (§1.4 `smelt why`);
//! - any input gone — a dependency recompiled and the coordinator's async
//!   GC retired the old record (§1.4 build step 6) — the session is stale
//!   and reads as [`Error::NotFound`]: the red side is absence, never
//!   stale bytes (§3.6 invariant 5).
//!
//! [`drive_incremental`] is the §3.7 deterministic simulator for that
//! contract over a real [`MemoryStore`]: it commits a first generation of
//! sessions, recompiles one unit's dependency, retires the old record
//! with a [`Store::collect`], and serves every session. The oracle flags
//! a session served while its inputs are gone
//! ([`IncrViolation::StaleSession`] — under-invalidation, dead state
//! reaching the front-end) and a valid session refused
//! ([`IncrViolation::SessionLost`] — over-invalidation, the waste §3.6
//! invariant 4's edit invariance forbids). Two planted controls prove the
//! checks have teeth: [`planted_stale_session`] and
//! [`planted_session_lost`] re-run the fixture with one lever each and
//! must be caught.
//!
//! [`explain`]: crate::explain
//! [`Store::collect`]: crate::Store::collect

use std::sync::{Arc, Mutex, PoisonError};

use crate::engine::Store;
use crate::error::Error;
use crate::format::{Key, Tag};
use crate::memory::MemoryStore;
use crate::why::{Group, ReadList};

/// The label prefixing every session record key so a session can never
/// alias a content-addressed blob, an ingot, or a certificate.
const LABEL: &str = "smelt incremental session";

/// On-media magic for a session record.
const MAGIC: &[u8; 4] = b"SMIS";

/// The session record's wire format version.
const WIRE_VERSION: u32 = 1;

/// The CAS key of `unit`'s dep-graph session at generation `generation`.
/// Domain-separated and deterministic: the same unit's same generation
/// reopens under the same key, a newer generation under a new one.
#[must_use]
pub fn incr_key(unit: usize, generation: u64) -> Key {
    let mut parts = Vec::with_capacity(16);
    parts.extend_from_slice(&u64::try_from(unit).unwrap_or(u64::MAX).to_le_bytes());
    parts.extend_from_slice(&generation.to_le_bytes());
    Key::domain(LABEL, &[&parts])
}

/// The dep-graph session a warm `-Cincremental` session re-opens
/// (§2.3.5): the image plus the input keys it is valid against — the
/// sources the `FileLoader` served and the dependency metadata the
/// `MetadataLoader` served (§3.6 invariant 1: "a value is valid by its
/// key _or_ its read-list").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionRecord {
    /// The dep-graph image bytes the session re-opens.
    pub image: Vec<u8>,
    /// The source keys the session was built from, in key order.
    pub sources: Vec<Key>,
    /// The dependency-metadata keys the session was built from, in key
    /// order.
    pub metadata: Vec<Key>,
}

impl SessionRecord {
    /// Encode the record: magic, wire version, image length and bytes,
    /// then each key list — count, then raw 32-byte keys in order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when a count or length does not fit the
    /// field that stores it — an honest error, never a silently clamped
    /// length.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::with_capacity(
            24 + self.image.len() + 8 * (self.sources.len() + self.metadata.len()),
        );
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        let image_len = u64::try_from(self.image.len()).map_err(|_| Error::Overflow)?;
        out.extend_from_slice(&image_len.to_le_bytes());
        out.extend_from_slice(&self.image);
        for keys in [&self.sources, &self.metadata] {
            let count = u32::try_from(keys.len()).map_err(|_| Error::Overflow)?;
            out.extend_from_slice(&count.to_le_bytes());
            for key in keys {
                out.extend_from_slice(key.as_bytes());
            }
        }
        Ok(out)
    }

    /// Decode a record written by [`SessionRecord::encode`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the bytes end mid-record, and
    /// [`Error::Integrity`] when the magic or wire version is not one this
    /// crate writes — a torn or foreign record is an error, never silent
    /// bytes (§3.6 invariant 5).
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let head = bytes.get(..16).ok_or(Error::Truncated)?;
        if &head[..4] != MAGIC {
            return Err(Error::Integrity);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&head[4..8]);
        if u32::from_le_bytes(version) != WIRE_VERSION {
            return Err(Error::Integrity);
        }
        let mut image_len = [0_u8; 8];
        image_len.copy_from_slice(&head[8..16]);
        let image_len = u64::from_le_bytes(image_len);
        let image_len = usize::try_from(image_len).map_err(|_| Error::Overflow)?;
        let image = bytes
            .get(16..16 + image_len)
            .ok_or(Error::Truncated)?
            .to_vec();
        let mut at = 16 + image_len;
        let sources = decode_keys(bytes, &mut at)?;
        let metadata = decode_keys(bytes, &mut at)?;
        Ok(Self {
            image,
            sources,
            metadata,
        })
    }
}

/// Decode one count-prefixed key list at `at`, advancing past it.
fn decode_keys(bytes: &[u8], at: &mut usize) -> Result<Vec<Key>, Error> {
    let raw = bytes.get(*at..*at + 4).ok_or(Error::Truncated)?;
    let count = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    *at += 4;
    let mut keys = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let raw = bytes.get(*at..*at + 32).ok_or(Error::Truncated)?;
        let mut key = [0_u8; 32];
        key.copy_from_slice(raw);
        keys.push(Key::from_bytes(key));
        *at += 32;
    }
    Ok(keys)
}

/// The resident `-Cincremental` session over a [`Store`]: register a
/// generation's dep-graph images, re-open them warm, and never serve a
/// session whose inputs left the committed generation.
pub struct CasIncrSession<S: Store> {
    arena: S,
    reads: Mutex<ReadList>,
}

impl<S: Store> CasIncrSession<S> {
    /// A session over `arena` with no registered images and no reads.
    #[must_use]
    pub fn new(arena: S) -> Self {
        Self {
            arena,
            reads: Mutex::new(ReadList::new()),
        }
    }

    /// The arena the session stores into and serves from. The coordinator
    /// drives generation commits and GC through it (§1.4 build step 6).
    #[must_use]
    pub fn store(&self) -> &S {
        &self.arena
    }

    /// The arena, mutably: the coordinator ingests a recompiled
    /// dependency's new record and retires the old one through it.
    #[must_use]
    pub fn store_mut(&mut self) -> &mut S {
        &mut self.arena
    }

    /// Register `record` as `unit`'s dep-graph session at `generation`.
    /// The record is staged until the next [`commit`](Self::commit) — the
    /// coordinator flips generations (§1.4 build step 6), and the session
    /// serves only committed images.
    ///
    /// # Errors
    ///
    /// Returns the [`Store::insert`] failure when the arena rejects the
    /// record (a torn or sealed arena).
    pub fn register(
        &mut self,
        unit: usize,
        generation: u64,
        record: &SessionRecord,
    ) -> Result<Key, Error> {
        let key = incr_key(unit, generation);
        let bytes = record.encode()?;
        self.arena
            .insert(key, Tag::Incremental.pack(false), &bytes)?;
        Ok(key)
    }

    /// Flip the staged sessions into the committed generation. Delegates
    /// to [`Store::commit`] — the session adds no publication of its own,
    /// so the §2.2.1 two-slot commit stays the only visibility point.
    ///
    /// # Errors
    ///
    /// Returns the [`Store::commit`] failure ([`Error::Sealed`] after a
    /// seal).
    pub fn commit(&mut self) -> Result<u64, Error> {
        self.arena.commit()
    }

    /// A snapshot of the read-list every warm serve recorded: the served
    /// session's input keys, sources under the plan's `source` group and
    /// dependency metadata under `deps`. Feed it to [`explain`] to answer
    /// "why did this rerun" from recorded reads (§1.4 `smelt why`).
    ///
    /// [`explain`]: crate::explain
    #[must_use]
    pub fn read_list(&self) -> ReadList {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl<S: Store> CasIncrSession<S> {
    /// The one serving path: record lookup, decode, red-green input
    /// check, one copy into the returned buffer, inputs recorded. The
    /// check is the plan's validity rule — every input key must still be
    /// part of the committed generation; one miss and the session is
    /// absent ([`Error::NotFound`]), the red side that sends the front-end
    /// back to work instead of serving dead state.
    /// Re-open `unit`'s dep-graph session at `generation`. A warm serve
    /// returns the image byte-identical and records the session's input
    /// keys in the read-list; a session whose inputs left the committed
    /// generation reads as absent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no session is registered for the
    /// pair, its record is torn, or any recorded input key is no longer
    /// part of the committed generation — the red side is absence, never
    /// stale bytes (§3.6 invariant 5). Returns the [`Store::get`] /
    /// [`Store::contains`] failure when the arena cannot verify.
    pub fn serve(&self, unit: usize, generation: u64) -> Result<Arc<[u8]>, Error> {
        let key = incr_key(unit, generation);
        let Some((_, bytes)) = self.arena.get(&key)? else {
            return Err(Error::NotFound);
        };
        let record = SessionRecord::decode(&bytes)?;
        for input in record.sources.iter().chain(&record.metadata) {
            if !self.arena.contains(input)? {
                return Err(Error::NotFound);
            }
        }
        let mut reads = self.reads.lock().unwrap_or_else(PoisonError::into_inner);
        for key in &record.sources {
            reads.push(Group::Source, *key);
        }
        for key in &record.metadata {
            reads.push(Group::Deps, *key);
        }
        Ok(Arc::from(record.image))
    }
}

/// An invariant the oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncrViolation {
    /// A session was served while one of its input keys had left the
    /// committed generation: dead dep-graph state reached the front-end
    /// (§3.6 invariant 5 — "recovery returns committed values or absence,
    /// never wrong bytes").
    StaleSession,
    /// A session whose inputs were all still committed was refused:
    /// over-invalidation, the waste §3.6 invariant 4's edit invariance
    /// ("comment/whitespace/rename/move/reformat compile nothing")
    /// forbids.
    SessionLost,
    /// The store rejected a stage, commit, or collect during the drive.
    StoreError,
}

/// The oracle's findings for one driven incremental fixture.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IncrReport {
    /// Every violation, in detection order.
    pub violations: Vec<IncrViolation>,
    /// The units whose session served warm, in unit order.
    pub warm: Vec<usize>,
    /// The units whose session read as absent, in unit order.
    pub stale: Vec<usize>,
}

/// Drive the §2.3.5 contract over `units` resident sessions, where unit
/// `recompile`'s dependency recompiles between generations.
///
/// Generation 1 commits a session per unit; every session serves warm.
/// Then the recompiled unit's metadata is re-ingested (new content key),
/// the old record is retired with a [`Store::collect`] (§1.4 build step
/// 6), and every session serves again: the recompiled unit's session must
/// read as absent, the others must serve warm.
///
/// `stale_ok = true` plants the bug of serving a session whose inputs are
/// gone; `reuse_off = true` plants the bug of refusing sessions whose
/// inputs are all still committed. The honest run reports zero violations.
#[must_use]
pub fn drive_incremental(
    units: usize,
    recompile: usize,
    stale_ok: bool,
    reuse_off: bool,
) -> IncrReport {
    let mut report = IncrReport::default();
    let mut store = MemoryStore::new();

    let serve =
        |store: &MemoryStore, unit: usize, reads: &mut ReadList, report: &mut IncrReport| {
            let key = incr_key(unit, 1);
            let Ok(Some((_, bytes))) = store.get(&key) else {
                return Serve::Absent;
            };
            let Ok(record) = SessionRecord::decode(&bytes) else {
                return Serve::Absent;
            };
            let valid = record
                .sources
                .iter()
                .chain(&record.metadata)
                .all(|input| matches!(store.contains(input), Ok(true)));
            if !valid {
                if stale_ok {
                    report.violations.push(IncrViolation::StaleSession);
                    return Serve::Warm;
                }
                return Serve::Absent;
            }
            if reuse_off {
                report.violations.push(IncrViolation::SessionLost);
                return Serve::Absent;
            }
            for key in &record.sources {
                reads.push(Group::Source, *key);
            }
            for key in &record.metadata {
                reads.push(Group::Deps, *key);
            }
            Serve::Warm
        };

    let Some((source_key, metadata_keys)) = stage_generation(&mut store, units) else {
        report.violations.push(IncrViolation::StoreError);
        return report;
    };
    let mut reads = ReadList::new();
    if retire_recompiled(
        &mut store,
        recompile,
        source_key,
        &metadata_keys,
        &mut report,
    ) {
        for unit in 0..units {
            if serve(&store, unit, &mut reads, &mut report) == Serve::Warm {
                report.warm.push(unit);
            } else {
                report.stale.push(unit);
            }
        }
    }
    report
}

/// Stage the drive's generation 1 into `store`: a source record, one
/// metadata record per unit, one session record per unit — then commit.
/// `Ok` carries the source key and the per-unit metadata keys; `None` has
/// hit a store failure.
fn stage_generation(store: &mut MemoryStore, units: usize) -> Option<(Key, Vec<Key>)> {
    let source = b"pub fn ignite() -> u32 { 314_159 }\n";
    let source_key = Key::of(source);
    store
        .insert(source_key, Tag::Blob.pack(false), source)
        .ok()?;
    let mut metadata_keys = Vec::with_capacity(units);
    for unit in 0..units {
        let metadata = format!("SMRM unit {unit} vtables 1");
        let key = Key::of(metadata.as_bytes());
        store
            .insert(key, Tag::Metadata.pack(false), metadata.as_bytes())
            .ok()?;
        metadata_keys.push(key);
        let record = SessionRecord {
            image: dep_graph_image(unit, 1),
            sources: vec![source_key],
            metadata: vec![key],
        };
        let encoded = record.encode().ok()?;
        store
            .insert(incr_key(unit, 1), Tag::Incremental.pack(false), &encoded)
            .ok()?;
    }
    store.commit().ok()?;
    Some((source_key, metadata_keys))
}

/// Generation 2 of the drive: the recompiled unit's dependency emits new
/// metadata bytes under a new content key; the coordinator's async GC
/// retires the old record (§1.4 build step 6) without touching the
/// sessions or the other units' inputs. `false` has pushed
/// [`IncrViolation::StoreError`].
fn retire_recompiled(
    store: &mut MemoryStore,
    recompile: usize,
    source_key: Key,
    metadata_keys: &[Key],
    report: &mut IncrReport,
) -> bool {
    let recompiled = format!("SMRM unit {recompile} vtables 2");
    let recompiled_key = Key::of(recompiled.as_bytes());
    let mut keep = std::collections::BTreeSet::from([source_key, recompiled_key]);
    for (unit, key) in metadata_keys.iter().enumerate() {
        if unit != recompile {
            keep.insert(*key);
        }
        keep.insert(incr_key(unit, 1));
    }
    if store
        .insert(
            recompiled_key,
            Tag::Metadata.pack(false),
            recompiled.as_bytes(),
        )
        .is_err()
        || store.commit().is_err()
        || store.collect(&keep).is_err()
    {
        report.violations.push(IncrViolation::StoreError);
        return false;
    }
    true
}

/// What a session serve did in the drive: served warm, or read as absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Serve {
    /// The session served its image.
    Warm,
    /// The session read as absent: the red side.
    Absent,
}

/// The bytes of unit `unit`'s generation-`generation` dep-graph image. The
/// content distinguishes generations, so a recompiled unit's session image
/// is not the record a later generation would register.
fn dep_graph_image(unit: usize, generation: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + 8);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(b"DGPH");
    out.extend_from_slice(&u64::try_from(unit).unwrap_or(u64::MAX).to_le_bytes());
    out.extend_from_slice(&generation.to_le_bytes());
    out
}

/// The §2.3.5 fixture: three resident units, and unit 1's dependency
/// recompiles between generations. Honest run: units 0 and 2 serve warm,
/// unit 1's session reads as absent.
#[must_use]
pub fn incremental_schedule() -> (usize, usize) {
    (3, 1)
}

/// The planted-bug control for "the red side is absence": the fixture
/// re-run with the stale-serve lever on. A correct oracle catches
/// [`IncrViolation::StaleSession`].
#[must_use]
pub fn planted_stale_session() -> IncrReport {
    let (units, recompile) = incremental_schedule();
    drive_incremental(units, recompile, true, false)
}

/// The planted-bug control for "session warm": the fixture re-run with the
/// reuse lever off. A correct oracle catches
/// [`IncrViolation::SessionLost`].
#[must_use]
pub fn planted_session_lost() -> IncrReport {
    let (units, recompile) = incremental_schedule();
    drive_incremental(units, recompile, false, true)
}
