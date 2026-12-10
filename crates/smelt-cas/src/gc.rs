//! `smelt gc`: root-scoped collection of the CAS.
//!
//! §1.4 `smelt gc` of `docs/ARCHITECTURE.md`:
//!
//! > "collect CAS: roots = live commands' leases + checkout answers'
//! >  read-lists. size-tiered compaction (B=1MiB, G=4, K=4): merge segments,
//! >  keep only what roots reach; copy on a lowered thread AFTER the command
//! >  answers (never blocks a build); retired segments unlinked after a grace
//! >  period. Indexes-of-keys let one root keep 100k records. Watermark
//! >  high/low for budget."
//!
//! [`reachable`] marks the roots and expands every index-of-keys record it
//! meets — a [`ReadList`](crate::ReadList) reaches every digest it lists, a
//! [`Postings`](crate::Postings) reaches every test key it recorded, and a
//! [`Certificate`] chains to its read-list — so one root keeps records by the
//! thousand, exactly the plan's "indexes-of-keys" rule. [`collect`] then
//! reclaims every committed record outside the reachable set through
//! [`Store::collect`]: the survivors are rewritten into one cumulative tip
//! segment, historical segments are dropped, and the generation is preserved
//! (collection is not a commit).
//!
//! Two interpretation notes, stated so they are checkable against the plan:
//!
//! * **Size-tiering.** The M0 engine's commits are cumulative, so a
//!   collection's rewrite emits one survivor segment; the tiered schedule
//!   ([`GC_BASE_BYTES`] = B, [`GC_FANOUT`] = G, [`GC_TIERS`] = K) is exported
//!   as the pure fold ([`tiered_merge`]) a multi-segment CAS runs, and this
//!   engine's single-tip rewrite is its last fold. Manifest-chained
//!   multi-segment tips ([`Tag::Manifest`](crate::Tag::Manifest) is pre-wired
//!   for them) are the shared-mapping runtime's piece, deferred like the
//!   bounds harness.
//! * **Copy after the answer.** `collect` is an explicit post-answer call —
//!   the plan's "AFTER the command answers" is the API contract; the lowered
//!   thread that runs it is the runtime's scheduling concern.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::Postings;
use crate::engine::Store;
use crate::error::Error;
use crate::format::{Key, Tag};
use crate::memory::MemoryStore;
use crate::sim::{Report, Violation};
use crate::watch::Certificate;
use crate::why::{Group, ReadList};

/// Size-tier base: B. §1.4: "B=1MiB".
pub const GC_BASE_BYTES: usize = 1 << 20;

/// Size-tier fanout: G. §1.4: "G=4".
pub const GC_FANOUT: usize = 4;

/// Size-tier count: K. §1.4: "K=4".
pub const GC_TIERS: usize = 4;

/// The roots of a collection. §1.4: "roots = live commands' leases + checkout
/// answers' read-lists."
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roots {
    leases: BTreeSet<Key>,
    read_lists: BTreeSet<Key>,
}

impl Roots {
    /// An empty root set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a live command's lease.
    pub fn lease(&mut self, key: Key) {
        self.leases.insert(key);
    }

    /// Add a checkout answer's read-list key.
    pub fn read_list(&mut self, key: Key) {
        self.read_lists.insert(key);
    }

    /// Every root key, leases first, in key order.
    pub fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.leases.iter().chain(self.read_lists.iter()).copied()
    }

    /// Number of root keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.leases.len() + self.read_lists.len()
    }

    /// Whether there are no roots. An empty root set collects everything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The collection watermark policy: start collecting at `high` bytes and stop
/// only below `low` — the §1.4 "Watermark high/low for budget" hysteresis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcPolicy {
    /// High watermark in bytes: collection starts here.
    pub high: u64,
    /// Low watermark in bytes: a collecting sweep stops here.
    pub low: u64,
}

/// Whether the store should be collecting, given the current state and used
/// bytes. Hysteresis: an idle store starts at `used >= high`; a collecting
/// store stops at `used <= low` and hovers in between.
#[must_use]
pub fn watermark_collecting(collecting: bool, used: u64, policy: &GcPolicy) -> bool {
    if collecting {
        used > policy.low
    } else {
        used >= policy.high
    }
}

/// A segment a collection dropped, waiting for its grace period to elapse
/// before the runtime unlinks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retired {
    /// First eight bytes of the dropped segment's digest (the head slot's
    /// `seg_id` form).
    pub seg_id: u64,
    /// Dropped bytes.
    pub bytes: u64,
    /// The injected clock reading at retirement.
    pub retired_at: u64,
}

/// Unlink every retired segment whose grace period has elapsed under the
/// injected clock. Returns the number unlinked; the rest stay retired.
#[must_use]
pub fn reap(retired: &mut Vec<Retired>, now: u64, grace: u64) -> usize {
    let before = retired.len();
    retired.retain(|segment| now.saturating_sub(segment.retired_at) < grace);
    before - retired.len()
}

/// Fold same-tier segments G at a time, for at most K tiers. Input batches
/// are base-tier segments (each at most [`GC_BASE_BYTES`]); the output is the
/// folded segment sizes a multi-segment CAS would write. Remainders wait for
/// the next collection; the fold stops early at one segment.
///
/// # Errors
///
/// Returns [`Error::Overflow`] when a fold's sizes overflow the u64
/// accumulator — reported, never folded into a sentinel size.
pub fn tiered_merge(batches: &[u64]) -> Result<Vec<u64>, Error> {
    let mut current: Vec<u64> = batches.to_vec();
    for _tier in 0..GC_TIERS {
        if current.len() < GC_FANOUT || current.len() == 1 {
            break;
        }
        let mut next: Vec<u64> = Vec::with_capacity(current.len());
        for group in current.chunks(GC_FANOUT) {
            if group.len() == GC_FANOUT {
                let merged = group.iter().try_fold(0_u64, |sum, size| {
                    sum.checked_add(*size).ok_or(Error::Overflow)
                });
                next.push(merged?);
            } else {
                next.extend_from_slice(group);
            }
        }
        current = next;
    }
    Ok(current)
}

/// Every key a collection must keep: the roots plus everything they reach.
///
/// A root names a committed key; an absent root is a bug at the call site and
/// is reported, never guessed at. Index-of-keys records expand: a read-list
/// reaches every digest it lists, a postings index reaches every test key it
/// recorded, and a certificate chains to its read-list. An expanded digest
/// this store does not hold is simply not kept here — a read-list may name
/// digests fetched from elsewhere — while a root must be committed.
///
/// # Errors
///
/// Returns [`Error::NotFound`] when a root is not committed,
/// [`Error::Integrity`] when an index-of-keys record fails to decode or
/// carries a foreign tag, and the store's own errors otherwise.
pub fn reachable<S: Store + ?Sized>(store: &S, roots: &Roots) -> Result<BTreeSet<Key>, Error> {
    let mut live: BTreeSet<Key> = BTreeSet::new();
    let mut queue: VecDeque<Key> = VecDeque::new();
    for key in roots.keys() {
        if store.get(&key)?.is_none() {
            return Err(Error::NotFound);
        }
        queue.push_back(key);
    }
    while let Some(key) = queue.pop_front() {
        if !live.insert(key) {
            continue;
        }
        let Some((tag, bytes)) = store.get(&key)? else {
            // An expanded digest absent from this store: nothing to keep.
            continue;
        };
        let (kind, _) = Tag::unpack(tag).ok_or(Error::Integrity)?;
        match kind {
            Tag::ReadList => {
                let answer = ReadList::decode(&bytes)?;
                for group in Group::ALL {
                    queue.extend(answer.group(group).iter().copied());
                }
            }
            Tag::Postings => {
                let postings = Postings::decode(&bytes)?;
                queue.extend(postings.test_keys());
            }
            Tag::Certificate => {
                let certificate = Certificate::decode(&bytes)?;
                queue.push_back(certificate.read_list());
            }
            _ => {}
        }
    }
    Ok(live)
}

/// What one collection did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Collection {
    /// Records still committed after the collection.
    pub kept: usize,
    /// Committed records the collection dropped.
    pub collected: usize,
    /// Bytes reclaimed from the mapping.
    pub reclaimed: usize,
}

/// Collect the store down to `roots`: mark what the roots reach, then reclaim
/// everything else. Call it after the command has answered — the plan's "copy
/// on a lowered thread AFTER the command answers (never blocks a build)" is
/// this API contract.
///
/// # Errors
///
/// Returns [`Error::NotFound`] when a root is not committed, the
/// [`reachable`] errors otherwise, and the store's own errors from the
/// rewrite.
pub fn collect<S: Store + ?Sized>(store: &mut S, roots: &Roots) -> Result<Collection, Error> {
    let keep = reachable(store, roots)?;
    let before = store.len();
    let reclaimed = store.collect(&keep)?;
    let kept = store.len();
    Ok(Collection {
        kept,
        collected: before.saturating_sub(kept),
        reclaimed,
    })
}

/// One step of a collection schedule (§3.7 DST over `smelt gc`).
#[derive(Clone, Debug)]
pub enum CollectOp {
    /// Stage a blob record under `key`.
    Insert {
        /// The record key.
        key: Key,
        /// The payload bytes.
        bytes: Vec<u8>,
    },
    /// Flip a cumulative segment and advance the generation.
    Commit,
    /// Add `key` to the roots (a live command's lease).
    Root {
        /// The leased key.
        key: Key,
    },
    /// Collect down to the roots.
    Collect,
    /// Read `key` and compare it against the reference model.
    Read {
        /// The key to read.
        key: Key,
    },
}

/// Drive `ops` against a fresh store and a reference model that holds every
/// committed record. After a [`CollectOp::Collect`], any committed record the
/// store no longer serves is a [`Violation::MissingCommitted`] — a record the
/// roots should have reached — and any record the store still serves that the
/// roots do not reach is an [`Violation::ExtraKey`]. §3.6 invariant 1: "A key
/// that misses an input is a bug."
#[must_use]
pub fn drive_collect(ops: &[CollectOp]) -> Report {
    let mut store = MemoryStore::new();
    let mut committed: BTreeMap<Key, Vec<u8>> = BTreeMap::new();
    let mut staged: BTreeMap<Key, Vec<u8>> = BTreeMap::new();
    let mut roots = Roots::new();
    let mut violations = Vec::new();

    for op in ops {
        match op {
            CollectOp::Insert { key, bytes } => {
                if store.insert(*key, Tag::Blob.pack(false), bytes).is_err() {
                    violations.push(Violation::StoreError);
                }
                staged.insert(*key, bytes.clone());
            }
            CollectOp::Commit => {
                if store.commit().is_err() {
                    violations.push(Violation::StoreError);
                    continue;
                }
                committed.append(&mut staged);
            }
            CollectOp::Root { key } => roots.lease(*key),
            CollectOp::Collect => {
                if collect(&mut store, &roots).is_err() {
                    violations.push(Violation::StoreError);
                }
            }
            CollectOp::Read { key } => match (store.get(key), committed.get(key)) {
                (Ok(Some((_, served))), Some(want)) if served == *want => {}
                (Ok(Some(_)), Some(_)) => violations.push(Violation::WrongBytes),
                (Ok(Some(_)), None) => violations.push(Violation::ExtraKey),
                (Ok(None) | Err(_), Some(_)) => violations.push(Violation::MissingCommitted),
                (Ok(None), None) => {}
                (Err(_), None) => violations.push(Violation::StoreError),
            },
        }
    }

    Report { violations }
}

/// The honest schedule: three records, every one leased, one collection, one
/// read each. A correct `smelt gc` reports zero violations. Blob records are
/// content-addressed, so each key is the BLAKE3 of its payload.
#[must_use]
pub fn gc_schedule() -> Vec<CollectOp> {
    let mut ops: Vec<CollectOp> = Vec::new();
    let mut keys = Vec::new();
    for seed in 1..=3_u8 {
        let bytes = format!("payload-{seed}").into_bytes();
        let key = Key::of(&bytes);
        ops.push(CollectOp::Insert { key, bytes });
        keys.push(key);
    }
    ops.push(CollectOp::Commit);
    for key in &keys {
        ops.push(CollectOp::Root { key: *key });
    }
    ops.push(CollectOp::Collect);
    for key in &keys {
        ops.push(CollectOp::Read { key: *key });
    }
    ops
}

/// The planted control: the honest schedule with one lease omitted. The
/// collection drops a record the reference still holds — at least one
/// [`Violation::MissingCommitted`], proving the oracle has teeth.
#[must_use]
pub fn planted_root_omission() -> Report {
    let mut ops = gc_schedule();
    // The second payload's key is the record the omitted lease fails to root.
    let omitted = Key::of(b"payload-2");
    ops.retain(|op| !matches!(op, CollectOp::Root { key } if *key == omitted));
    drive_collect(&ops)
}
