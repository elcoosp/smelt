//! Deterministic simulation oracle with the planted slot-CRC control.
//!
//! §3.7: "Every concurrent/durable component ... is a sans-IO core driven by a
//! deterministic simulator with fault injection ... Every invariant carries a
//! planted-bug control beside it: e.g., skipping the slot CRC must cause the
//! oracle to report `WRONG_BYTES` (validated: 0 violations honest / 91 caught
//! under the planted bug)."
//!
//! [`drive`] runs a schedule of inserts, commits, a torn active slot, and
//! reads against a [`MemoryStore`](crate::MemoryStore) and a reference model,
//! returning every invariant violation. With `verify = true` the store rejects
//! the torn slot and serves the last verified generation — zero violations.
//! With `verify = false` (the planted bug) the torn slot is accepted and the
//! store serves the unverified generation — [`Violation::WrongBytes`] and
//! [`Violation::ExtraKey`] are caught. [`planted_slot_crc`] is the control.

use std::collections::BTreeMap;

use crate::engine::Store;
use crate::format::{Key, Tag};
use crate::memory::MemoryStore;

/// One step of a simulation schedule.
#[derive(Debug, Clone)]
pub enum Op {
    /// Stage a record under `key`.
    Insert {
        /// Record key.
        key: Key,
        /// Packed tag.
        tag: u16,
        /// Payload bytes.
        bytes: Vec<u8>,
    },
    /// Flip a cumulative segment and advance the generation.
    Commit,
    /// Corrupt the active slot's CRC byte; the reference rolls back to the
    /// previous commit.
    TearActiveSlotCrc,
    /// Serve `key` and compare it against the reference model.
    Read {
        /// Record key to read.
        key: Key,
    },
}

/// An invariant the oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// The store served bytes that disagree with the reference for a key both
    /// hold.
    WrongBytes,
    /// The reference has the key committed but the store served nothing.
    MissingCommitted,
    /// The store served a key the reference does not have committed.
    ExtraKey,
    /// The store returned an error for a non-read operation.
    StoreError,
    /// A §2.5.4 publish skipped the sync-core membarrier while the kernel
    /// supports it: other cores' pipelines may hold stale instructions for
    /// the entry the release store just published. The image oracle flags
    /// the skipped step; a kernel-forced degradation is not a violation.
    SkippedSyncCore,
    /// A GOT entry no longer names its binding's current slot — a §2.5.5
    /// relayout relocated the function but skipped the re-publish its
    /// "updates its GOT entry, re-publishes" contract requires, so an
    /// acquire can serve a version nobody published.
    StaleBinding,
}

/// The oracle's findings.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Every violation, in schedule order.
    pub violations: Vec<Violation>,
}

/// Run `ops` against a fresh store built with `verify`, returning violations.
///
/// The reference model mirrors the store: inserts stage, commits fold staged
/// into the committed snapshot, and `Op::TearActiveSlotCrc` rolls the
/// reference back to the previous commit (the torn generation is no longer
/// verifiable). Each `Op::Read` compares the served bytes to the reference.
#[must_use]
pub fn drive(ops: &[Op], verify: bool) -> Report {
    let mut store = MemoryStore::with_verify(verify);
    let mut staged: BTreeMap<Key, (u16, Vec<u8>)> = BTreeMap::new();
    let mut commits: Vec<BTreeMap<Key, (u16, Vec<u8>)>> = Vec::new();
    let mut last_verified: Option<usize> = None;
    let mut violations = Vec::new();

    for op in ops {
        match op {
            Op::Insert { key, tag, bytes } => {
                if store.insert(*key, *tag, bytes).is_err() {
                    violations.push(Violation::StoreError);
                }
                staged.insert(*key, (*tag, bytes.clone()));
            }
            Op::Commit => {
                if store.commit().is_err() {
                    violations.push(Violation::StoreError);
                    continue;
                }
                commits.push(staged.clone());
                last_verified = Some(commits.len() - 1);
            }
            Op::TearActiveSlotCrc => {
                store.tear_active_slot_crc();
                last_verified = last_verified.and_then(|index| index.checked_sub(1));
            }
            Op::Read { key } => {
                let reference = last_verified
                    .and_then(|index| commits.get(index))
                    .and_then(|snapshot| snapshot.get(key));
                match (store.get(key), reference) {
                    (Ok(Some((_, served))), Some((_, want))) if served == *want => {}
                    (Ok(Some(_)), Some(_)) => violations.push(Violation::WrongBytes),
                    (Ok(Some(_)), None) => violations.push(Violation::ExtraKey),
                    (Ok(None) | Err(_), Some(_)) => violations.push(Violation::MissingCommitted),
                    (Ok(None), None) => {}
                    (Err(_), None) => violations.push(Violation::StoreError),
                }
            }
        }
    }

    Report { violations }
}

/// The slot-CRC fault schedule: commit a generation, overwrite one key and add
/// a second, commit again, then tear the active slot's CRC and read both keys.
#[must_use]
pub fn slot_crc_schedule() -> Vec<Op> {
    let k1 = Key::domain("smelt sim", &[b"k1"]);
    let k2 = Key::domain("smelt sim", &[b"k2"]);
    let tag = Tag::Metadata.pack(false);
    vec![
        Op::Insert {
            key: k1,
            tag,
            bytes: b"alpha".to_vec(),
        },
        Op::Commit,
        Op::Insert {
            key: k1,
            tag,
            bytes: b"alpha-v2".to_vec(),
        },
        Op::Insert {
            key: k2,
            tag,
            bytes: b"beta".to_vec(),
        },
        Op::Commit,
        Op::TearActiveSlotCrc,
        Op::Read { key: k1 },
        Op::Read { key: k2 },
    ]
}

/// The planted-bug control: the slot-CRC schedule with verification off. A
/// correct oracle catches at least one [`Violation::WrongBytes`].
#[must_use]
pub fn planted_slot_crc() -> Report {
    drive(&slot_crc_schedule(), false)
}
