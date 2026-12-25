//! Speculate-on-save: `smelt watch`'s sans-IO core (§1.4 steps 2a–3).
//!
//! §1.4 `smelt watch` of `docs/ARCHITECTURE.md`:
//!
//! > "2. loop on events:
//! >       on save of file F:
//! >         a. generation++ ; map F → crate C (cached path→crate table).
//! >         b. SPECULATE: re-outline + re-parse + re-typeck + MIR-lower the
//! >            edited item of C on an idle worker, OFF the command's path.
//! >         c. if a build/run command arrives, its front-end is already done.
//! >  3. debounce/cancel: a newer save cancels in-flight speculation (CAS txn
//! >     abort)."
//!
//! [`Watcher`](crate::Watcher) delivers the saves and bumps the generation
//! (§1.4 2a); this module owns the contract that decides what speculation
//! does with them. One speculative front-end runs per edited crate, four
//! virtual stages long — outline, parse, typeck, MIR-lower
//! ([`SPECULATE_STEPS`]). It runs off the command path: a build never waits
//! for it (§1.4 2b), and when it completes, its metadata record is published
//! to the CAS under a domain-separated [`speculation_key`] with
//! [`Tag::Metadata`]. A build that arrives after completion serves the record
//! warm (§1.4 2c); a build that arrives early computes its own front-end
//! instead of waiting. A newer save on the same crate cancels the in-flight
//! session — its output never stages, the CAS txn abort of §1.4 3 — and a
//! fresh session speculates the new edit.
//!
//! [`drive_speculate`] is the §3.7 deterministic simulator for that contract.
//! The oracle flags a build that served a session completed before the
//! crate's latest save ([`SpecViolation::StaleServe`]), a superseded session
//! that committed its output anyway ([`SpecViolation::CancelledVisible`] —
//! the abort that did not happen), a build that redid a front-end whose
//! speculation had already completed ([`SpecViolation::FrontendRedone`] — the
//! waste §1.4 2c exists to eliminate), a save the cached path→crate table
//! cannot map ([`SpecViolation::UnmappedSave`]), and store failures
//! ([`SpecViolation::StoreError`]).
//!
//! Two planted controls prove the checks have teeth: [`planted_stale_serve`]
//! re-runs the debounce fixture with the cancel lever off (a newer save does
//! not restart the session) and must be caught as `StaleServe` +
//! `CancelledVisible`; [`planted_rebuild`] re-runs the hand-off fixture with
//! the reuse lever off (the build ignores completed speculation) and must be
//! caught as `FrontendRedone`. The real re-parse/re-typeck/MIR-lower is the
//! nightly engine's wiring — the idle worker's plugin runs it; the scheduling
//! contract above is the seam this module owns.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use crate::engine::Store;
use crate::error::Error;
use crate::format::{Key, Tag};
use crate::ingest::Profile;
use crate::memory::MemoryStore;

/// Virtual stages one speculative front-end needs. §1.4 2b names four:
/// "re-outline + re-parse + re-typeck + MIR-lower".
pub const SPECULATE_STEPS: u32 = 4;

/// The label prefixing every speculation record key so it can never alias a
/// content-addressed blob, a read-list, or a certificate.
const SPECULATE_LABEL: &str = "smelt speculate metadata";

/// On-media magic for a speculation record.
const MAGIC: &[u8; 4] = b"SMSP";

/// The CAS key of crate `crate_id`'s speculated front-end at watcher
/// generation `generation`. Domain-separated and deterministic: the same edit
/// of the same crate reopens under the same key, a newer edit under a new one.
#[must_use]
pub fn speculation_key(crate_id: usize, generation: u64) -> Key {
    let mut parts = Vec::with_capacity(16);
    parts.extend_from_slice(&u64::try_from(crate_id).unwrap_or(u64::MAX).to_le_bytes());
    parts.extend_from_slice(&generation.to_le_bytes());
    Key::domain(SPECULATE_LABEL, &[&parts])
}

/// The bytes of a speculation record: magic, version, crate, generation. The
/// content distinguishes edits, so a stale session commits under a different
/// key than the fresh one.
fn speculation_bytes(crate_id: usize, generation: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 4 + 8 + 8);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&1_u32.to_le_bytes());
    out.extend_from_slice(&u64::try_from(crate_id).unwrap_or(u64::MAX).to_le_bytes());
    out.extend_from_slice(&generation.to_le_bytes());
    out
}

/// One step of a speculation schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecOp {
    /// A save of file `file` (an index into the cached path→crate table the
    /// drive was given). §1.4 2a: "generation++ ; map F → crate C".
    Save {
        /// The saved file's index in the path→crate table.
        file: usize,
    },
    /// Advance the virtual clock `steps` stages, letting in-flight
    /// speculation progress (§1.4 2b: the idle worker's four stages).
    Settle {
        /// Virtual stages to advance.
        steps: u32,
    },
    /// A build/run command arrives (§1.4 2c).
    Build,
}

/// An invariant the oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecViolation {
    /// A build served a session completed before the crate's latest save:
    /// speculation of an older edit reached the front-end (§1.4 2a/3).
    StaleServe,
    /// A session superseded by a newer save committed its output anyway —
    /// the §1.4 3 "CAS txn abort" did not happen.
    CancelledVisible,
    /// A build redid a front-end whose speculation had already completed —
    /// the waste §1.4 2c ("its front-end is already done") exists to
    /// eliminate.
    FrontendRedone,
    /// A save named a file the cached path→crate table does not map (§1.4 2a).
    UnmappedSave,
    /// The store rejected a stage or commit during the drive.
    StoreError,
}

/// One speculative session the drive observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpecSession {
    /// The crate the session speculated.
    pub crate_id: usize,
    /// The watcher generation the save started it at.
    pub started_gen: u64,
    /// Whether it finished its [`SPECULATE_STEPS`] stages and published.
    pub completed: bool,
    /// Whether a newer save on the same crate left it running (the planted
    /// coordinator). An honestly cancelled session is absent from the report.
    pub superseded: bool,
}

/// The oracle's findings for one driven schedule.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpecReport {
    /// Every violation, in detection order.
    pub violations: Vec<SpecViolation>,
    /// Sessions that started and were never honestly cancelled, in start
    /// order (a cancelled session leaves only the [`Self::cancelled`] count).
    pub sessions: Vec<SpecSession>,
    /// Records the drive committed: `(key, packed tag)`, in commit order.
    pub published: Vec<(Key, u16)>,
    /// Builds that served a fresh completed speculation (§1.4 2c).
    pub warm_hits: usize,
    /// Front-ends a build computed itself — including redone ones.
    pub cold_frontends: usize,
    /// In-flight sessions a newer save cancelled (§1.4 3).
    pub cancelled: usize,
}

/// One speculative front-end: the idle worker's session for the edited item
/// of crate `crate_id`, started by the save at `started_gen`. Sessions leave
/// `active` exactly once — on completion (published) or honest cancellation
/// (abort) — so an entry here is always in flight.
struct Active {
    crate_id: usize,
    started_gen: u64,
    started_clock: u64,
    superseded: bool,
}

/// One crate's coalesced save: the newest save inside the debounce window,
/// waiting for the window to close before its speculation starts. A crate
/// holds at most one pending save — a newer save within the window replaces
/// it, so the older pending one is dropped and never queued twice.
struct Pending {
    generation: u64,
    deadline: u64,
}

/// The drive's state: the §1.4 contract applied to one schedule.
struct Drive {
    /// The cached path→crate table (§1.4 2a).
    table: BTreeMap<usize, usize>,
    /// The CAS the completed sessions publish into.
    store: MemoryStore,
    /// The oracle's findings.
    report: SpecReport,
    /// Every session that started and was never honestly cancelled, in
    /// start order.
    trace: Vec<SpecSession>,
    /// The in-flight sessions, keyed by crate: one idle worker per crate.
    active: BTreeMap<usize, Active>,
    /// Coalesced saves waiting out the debounce window, keyed by crate: one
    /// pending save per crate at most.
    pending: BTreeMap<usize, Pending>,
    /// The debounce window in virtual clock units; zero disables coalescing.
    debounce: u32,
    /// Each crate's latest edit generation.
    crate_gen: BTreeMap<usize, u64>,
    /// The watcher generation (§1.4 2a: one bump per save).
    generation: u64,
    /// The virtual clock, in speculation stages.
    clock: u64,
}

impl Drive {
    /// §1.4 2a–b: bump the generation, map F → C through the cached table,
    /// cancel the crate's in-flight session (§1.4 3) and either start the
    /// fresh session or coalesce the save into the crate's pending window.
    fn save(&mut self, file: usize, cancel: bool) {
        self.generation = self.generation.saturating_add(1);
        let Some(&crate_id) = self.table.get(&file) else {
            self.report.violations.push(SpecViolation::UnmappedSave);
            return;
        };
        self.crate_gen.insert(crate_id, self.generation);
        if self.active.contains_key(&crate_id) {
            if cancel {
                // §1.4 3: the newer save cancels in-flight speculation (CAS
                // txn abort) — the session leaves no trace and nothing
                // stages. A fresh session then speculates the new edit.
                self.active.remove(&crate_id);
                self.report.cancelled += 1;
            } else {
                // The planted coordinator lets the stale session keep
                // running: one idle worker, no restart.
                if let Some(current) = self.active.get_mut(&crate_id) {
                    current.superseded = true;
                }
                return;
            }
        }
        if self.debounce == 0 {
            self.start(crate_id, self.generation, self.clock);
        } else {
            // Coalesce: a newer save inside the window replaces the pending
            // one (the newest save wins; the older pending one is dropped,
            // never queued twice). The window is trailing: each save restarts
            // it, so a burst of saves collapses into one speculation.
            self.pending.insert(
                crate_id,
                Pending {
                    generation: self.generation,
                    deadline: self.clock.saturating_add(u64::from(self.debounce)),
                },
            );
        }
    }

    /// Start crate `crate_id`'s speculative session at `started_clock` for
    /// the save at `started_gen`.
    fn start(&mut self, crate_id: usize, started_gen: u64, started_clock: u64) {
        self.active.insert(
            crate_id,
            Active {
                crate_id,
                started_gen,
                started_clock,
                superseded: false,
            },
        );
    }

    /// Close every pending window the clock has reached, starting one
    /// session per crate for the newest coalesced save. The session starts
    /// at its window's deadline, so time spent past the deadline counts
    /// toward its stages.
    fn flush_pending(&mut self) {
        let due: Vec<(usize, u64, u64)> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.deadline <= self.clock)
            .map(|(&crate_id, pending)| (crate_id, pending.generation, pending.deadline))
            .collect();
        for (crate_id, generation, deadline) in due {
            self.pending.remove(&crate_id);
            self.start(crate_id, generation, deadline);
        }
    }

    /// §1.4 2b: advance the idle workers `steps` stages; sessions that
    /// finish their [`SPECULATE_STEPS`] publish in one atomic CAS
    /// stage+commit (§2.3.2: partial work is never visible).
    fn settle(&mut self, steps: u32) {
        self.clock += u64::from(steps);
        self.flush_pending();
        // Sessions complete in crate order: the deterministic worker order.
        let ready: Vec<usize> = self
            .active
            .iter()
            .filter(|(_, session)| u64::from(SPECULATE_STEPS) <= self.clock - session.started_clock)
            .map(|(&crate_id, _)| crate_id)
            .collect();
        for crate_id in ready {
            let Some(session) = self.active.remove(&crate_id) else {
                continue;
            };
            let key = speculation_key(session.crate_id, session.started_gen);
            let tag = Tag::Metadata.pack(false);
            let bytes = speculation_bytes(session.crate_id, session.started_gen);
            if self.store.insert(key, tag, &bytes).is_err() {
                self.report.violations.push(SpecViolation::StoreError);
                continue;
            }
            if self.store.commit().is_err() {
                self.report.violations.push(SpecViolation::StoreError);
                continue;
            }
            self.report.published.push((key, tag));
            self.trace.push(SpecSession {
                crate_id: session.crate_id,
                started_gen: session.started_gen,
                completed: true,
                superseded: session.superseded,
            });
        }
    }

    /// §1.4 2c: a build arrives. It serves the freshest completed session of
    /// each edited crate whose generation matches the crate's latest save,
    /// computes its own front-end when none is finished, and — planted —
    /// redones front-ends that were already done.
    fn build(&mut self, reuse: bool) {
        // The build's edited set — the crates the schedule saved. An
        // unedited crate needs no front-end at all under content-addressed
        // incrementalism, so the §1.4 2c contract covers only the crates
        // speculation was started for.
        let crates: BTreeSet<usize> = self.crate_gen.keys().copied().collect();
        for crate_id in crates {
            let freshest = self
                .trace
                .iter()
                .filter(|session| session.crate_id == crate_id && session.completed)
                .max_by_key(|session| session.started_gen);
            match (reuse, freshest) {
                (true, Some(session)) => {
                    if session.started_gen == self.crate_gen.get(&crate_id).copied().unwrap_or(0) {
                        self.report.warm_hits += 1;
                    } else {
                        self.report.violations.push(SpecViolation::StaleServe);
                    }
                }
                (true | false, None) => {
                    self.report.cold_frontends += 1;
                }
                (false, Some(_)) => {
                    self.report.violations.push(SpecViolation::FrontendRedone);
                    self.report.cold_frontends += 1;
                }
            }
        }
    }

    /// Close the drive: report the sessions still in flight, then check the
    /// §1.4 3 abort against the CAS — a superseded session that completed
    /// must not have its record committed.
    fn finish(&mut self) {
        for session in self.active.values() {
            self.trace.push(SpecSession {
                crate_id: session.crate_id,
                started_gen: session.started_gen,
                completed: false,
                superseded: session.superseded,
            });
        }
        self.active.clear();
        for session in &self.trace {
            if session.superseded
                && self
                    .store
                    .contains(&speculation_key(session.crate_id, session.started_gen))
                    .unwrap_or(true)
            {
                self.report.violations.push(SpecViolation::CancelledVisible);
            }
        }
        let trace = std::mem::take(&mut self.trace);
        self.report.sessions = trace;
    }
}

/// Deterministically drive the §1.4 speculation contract.
///
/// `owners` is the cached path→crate table of §1.4 2a: `(file, crate)` pairs.
/// With `cancel = false` a newer save does not restart the crate's in-flight
/// session — the planted coordinator behind [`planted_stale_serve`]. With
/// `reuse = false` a build ignores completed speculation and redoes the
/// front-end — the planted coordinator behind [`planted_rebuild`].
/// `debounce` is the coalescing window in virtual clock units (the units
/// [`SpecOp::Settle`] advances): saves for the same crate inside the window
/// collapse into one speculation for the newest save, while a save after the
/// window starts its own. Zero disables coalescing (every save speculates
/// immediately, cancelling an in-flight session as before).
#[must_use]
pub fn drive_speculate(
    owners: &[(usize, usize)],
    ops: &[SpecOp],
    cancel: bool,
    reuse: bool,
    debounce: u32,
) -> SpecReport {
    let mut drive = Drive {
        table: owners.iter().copied().collect(),
        store: MemoryStore::new(),
        report: SpecReport::default(),
        trace: Vec::new(),
        active: BTreeMap::new(),
        pending: BTreeMap::new(),
        debounce,
        crate_gen: BTreeMap::new(),
        generation: 0,
        clock: 0,
    };
    for op in ops {
        match *op {
            SpecOp::Save { file } => drive.save(file, cancel),
            SpecOp::Settle { steps } => drive.settle(steps),
            SpecOp::Build => drive.build(reuse),
        }
    }
    drive.finish();
    drive.report
}

/// The §1.4 2c hand-off fixture: two crates, each saved, settled to
/// completion, and built. Honest run: every build serves the completed
/// speculation warm (crate 7 at both builds, crate 9 at the second), zero
/// violations, one metadata record per crate.
#[must_use]
pub fn speculate_schedule() -> SpecReport {
    const OWNERS: &[(usize, usize)] = &[(0, 7), (1, 9)];
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
        SpecOp::Save { file: 1 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    drive_speculate(OWNERS, &ops, true, true, 0)
}

/// The §1.4 3 debounce fixture: two saves of the same file before any settle.
/// Honest run: the gen-1 session is cancelled, the gen-2 session completes
/// and is served warm — zero violations.
#[must_use]
pub fn speculate_debounce_schedule() -> SpecReport {
    const OWNERS: &[(usize, usize)] = &[(0, 7), (1, 9)];
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    drive_speculate(OWNERS, &ops, true, true, 0)
}

/// The planted-bug control for the §1.4 3 debounce: the debounce fixture with
/// the cancel lever off. The gen-1 session is not cancelled, completes after
/// the gen-2 save, commits its stale record, and the build serves it — a
/// correct oracle catches [`SpecViolation::StaleServe`] and
/// [`SpecViolation::CancelledVisible`].
#[must_use]
pub fn planted_stale_serve() -> SpecReport {
    const OWNERS: &[(usize, usize)] = &[(0, 7), (1, 9)];
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    drive_speculate(OWNERS, &ops, false, true, 0)
}

/// The planted-bug control for the §1.4 2c hand-off: the hand-off fixture
/// with the reuse lever off. Both builds redo front-ends whose speculation
/// had already completed — a correct oracle catches
/// [`SpecViolation::FrontendRedone`].
#[must_use]
pub fn planted_rebuild() -> SpecReport {
    const OWNERS: &[(usize, usize)] = &[(0, 7), (1, 9)];
    let ops = [
        SpecOp::Save { file: 0 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
        SpecOp::Save { file: 1 },
        SpecOp::Settle {
            steps: SPECULATE_STEPS,
        },
        SpecOp::Build,
    ];
    drive_speculate(OWNERS, &ops, true, false, 0)
}

/// The label prefixing the speculation head keys so a head can never alias
/// a record, a read-list, or a certificate.
const HEAD_LABEL: &str = "smelt speculate head";

/// On-media magic for a speculation head pointer.
const HEAD_MAGIC: &[u8; 4] = b"SMHD";

/// The CAS key of a package's freshest speculation record pointer. The
/// watch session rewrites it atomically with every record commit, so an
/// arriving build's reuse gate probes one key per edited crate instead of
/// guessing generations it never saw (§1.4 2c).
#[must_use]
pub fn speculation_head_key(package: &str) -> Key {
    Key::domain(HEAD_LABEL, &[package.as_bytes()])
}

/// Encode a head pointer: magic, version, the record's CAS key.
#[must_use]
pub fn speculation_head_encode(record_key: &Key) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 4 + 32);
    out.extend_from_slice(HEAD_MAGIC);
    out.extend_from_slice(&1_u32.to_le_bytes());
    out.extend_from_slice(record_key.as_bytes());
    out
}

/// Decode a head pointer's bytes into the record key it names.
///
/// # Errors
///
/// Returns [`Error::Truncated`] for a short buffer and [`Error::BadMagic`]
/// for a wrong magic or an unknown version — the store's record-decode
/// convention.
pub fn speculation_head_decode(bytes: &[u8]) -> Result<Key, Error> {
    let magic = bytes.first_chunk::<4>().ok_or(Error::Truncated)?;
    if magic != HEAD_MAGIC {
        return Err(Error::BadMagic);
    }
    let version = bytes
        .get(4..8)
        .and_then(|raw| <[u8; 4]>::try_from(raw).ok())
        .map(u32::from_le_bytes)
        .ok_or(Error::Truncated)?;
    if version != 1 {
        return Err(Error::BadMagic);
    }
    bytes
        .get(8..40)
        .and_then(|raw| <[u8; 32]>::try_from(raw).ok())
        .map(Key::from_bytes)
        .ok_or(Error::Truncated)
}

/// The real speculation record the `smelt watch` session publishes and the
/// arriving build's reuse gate consumes (§1.4 2b–2c, W30): the FE session's
/// identity, its emitted outputs with the content keys that vouch the bytes
/// (INV-01: a value is valid by its key), the source reads its VFS
/// recorded, and the dependency metadata keys it compiled against — the
/// evidence the gate's freshness vouch reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeculationRecord {
    /// The package the record speculates.
    pub package: String,
    /// The watcher generation the starting save ran at (§1.4 2a).
    pub generation: u64,
    /// The profile the FE session compiled under.
    pub profile: Profile,
    /// The extra rustc flags the FE attempt ran with — the same list a
    /// build's request carries, so the gate vouches the session shape
    /// (§2.1: features fold into unit identity).
    pub flags: Vec<String>,
    /// The paths the FE session emitted, each with the content key of the
    /// bytes on disk when the record committed.
    pub outputs: Vec<(PathBuf, Key)>,
    /// The source reads the session's VFS recorded (§2.3.3: every served
    /// read lands under the `source` group).
    pub source_reads: Vec<Key>,
    /// Each dependency's committed metadata key at session time, by crate
    /// name — what the session's front-end consumed through its loaders.
    pub dep_metadata: Vec<(String, Key)>,
}

impl SpeculationRecord {
    /// The record's own key: the domain-separated hash of its encoding,
    /// the address the head pointer names.
    #[must_use]
    pub fn key(&self) -> Key {
        Key::domain(SPECULATE_LABEL, &[&self.encode()])
    }

    /// Encode the record for the store.
    ///
    /// # Panics
    ///
    /// Panics when a field's length exceeds `u32::MAX` — a record field
    /// that large is not a record this module writes, and silently
    /// truncating the length would corrupt the encoding.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&2_u32.to_le_bytes());
        write_string(&mut out, &self.package);
        out.extend_from_slice(&self.generation.to_le_bytes());
        out.extend_from_slice(&self.profile.code().to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(self.flags.len())
                .expect("the flags field overflows a record")
                .to_le_bytes(),
        );
        for flag in &self.flags {
            write_string(&mut out, flag);
        }
        out.extend_from_slice(
            &u32::try_from(self.outputs.len())
                .expect("the outputs field overflows a record")
                .to_le_bytes(),
        );
        for (path, key) in &self.outputs {
            write_string(&mut out, &path.to_string_lossy());
            out.extend_from_slice(key.as_bytes());
        }
        out.extend_from_slice(
            &u32::try_from(self.source_reads.len())
                .expect("the source reads field overflows a record")
                .to_le_bytes(),
        );
        for read in &self.source_reads {
            out.extend_from_slice(read.as_bytes());
        }
        out.extend_from_slice(
            &u32::try_from(self.dep_metadata.len())
                .expect("the dep metadata field overflows a record")
                .to_le_bytes(),
        );
        for (name, key) in &self.dep_metadata {
            write_string(&mut out, name);
            out.extend_from_slice(key.as_bytes());
        }
        out
    }

    /// Decode a record's bytes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] for a short buffer and [`Error::BadMagic`]
    /// for a wrong magic, an unknown version, or an unknown profile — the
    /// store's record-decode convention.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut at = 0_usize;
        let take = |at: &mut usize, len: usize| -> Result<&[u8], Error> {
            let slice = bytes.get(*at..*at + len).ok_or(Error::Truncated)?;
            *at += len;
            Ok(slice)
        };
        if take(&mut at, 4)? != MAGIC {
            return Err(Error::BadMagic);
        }
        let version =
            u32::from_le_bytes(take(&mut at, 4)?.try_into().map_err(|_| Error::Truncated)?);
        if version != 2 {
            return Err(Error::BadMagic);
        }
        let package = Self::read_string(&mut at, bytes)?;
        let generation =
            u64::from_le_bytes(take(&mut at, 8)?.try_into().map_err(|_| Error::Truncated)?);
        let profile = match take(&mut at, 1)?[0] {
            0 => Profile::Dev,
            1 => Profile::Release,
            _ => return Err(Error::BadMagic),
        };
        let flag_count =
            u32::from_le_bytes(take(&mut at, 4)?.try_into().map_err(|_| Error::Truncated)?)
                as usize;
        let mut flags = Vec::with_capacity(flag_count);
        for _ in 0..flag_count {
            flags.push(Self::read_string(&mut at, bytes)?);
        }
        let output_count =
            u32::from_le_bytes(take(&mut at, 4)?.try_into().map_err(|_| Error::Truncated)?)
                as usize;
        let mut outputs = Vec::with_capacity(output_count);
        for _ in 0..output_count {
            let path = PathBuf::from(Self::read_string(&mut at, bytes)?);
            let key = Key::from_bytes(
                take(&mut at, 32)?
                    .try_into()
                    .map_err(|_| Error::Truncated)?,
            );
            outputs.push((path, key));
        }
        let read_count =
            u32::from_le_bytes(take(&mut at, 4)?.try_into().map_err(|_| Error::Truncated)?)
                as usize;
        let mut source_reads = Vec::with_capacity(read_count);
        for _ in 0..read_count {
            let raw = take(&mut at, 32)?
                .try_into()
                .map_err(|_| Error::Truncated)?;
            source_reads.push(Key::from_bytes(raw));
        }
        let dep_count =
            u32::from_le_bytes(take(&mut at, 4)?.try_into().map_err(|_| Error::Truncated)?)
                as usize;
        let mut dep_metadata = Vec::with_capacity(dep_count);
        for _ in 0..dep_count {
            let name = Self::read_string(&mut at, bytes)?;
            let key = Key::from_bytes(
                take(&mut at, 32)?
                    .try_into()
                    .map_err(|_| Error::Truncated)?,
            );
            dep_metadata.push((name, key));
        }
        Ok(Self {
            package,
            generation,
            profile,
            flags,
            outputs,
            source_reads,
            dep_metadata,
        })
    }

    /// Read one length-prefixed UTF-8 field at `at` within `bytes`.
    fn read_string(at: &mut usize, bytes: &[u8]) -> Result<String, Error> {
        let end = *at + 4;
        let len = u32::from_le_bytes(
            bytes
                .get(*at..end)
                .ok_or(Error::Truncated)?
                .try_into()
                .expect("4 bytes"),
        ) as usize;
        *at = end;
        let end = *at + len;
        let raw = bytes.get(*at..end).ok_or(Error::Truncated)?;
        *at = end;
        String::from_utf8(raw.to_vec()).map_err(|_| Error::BadMagic)
    }
}

/// Write one length-prefixed UTF-8 field.
fn write_string(out: &mut Vec<u8>, value: &str) {
    let len = u32::try_from(value.len()).expect("a record string overflows a u32 length");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::{
        SPECULATE_STEPS, SpecOp, SpecViolation, drive_speculate, planted_rebuild,
        planted_stale_serve, speculate_debounce_schedule, speculate_schedule, speculation_key,
    };

    const OWNERS: &[(usize, usize)] = &[(0, 7), (1, 9)];

    #[test]
    fn speculation_key_is_stable_and_distinct() {
        assert_eq!(speculation_key(7, 1), speculation_key(7, 1));
        assert_ne!(speculation_key(7, 1), speculation_key(7, 2));
        assert_ne!(speculation_key(7, 1), speculation_key(9, 1));
    }

    #[test]
    fn honest_fixtures_are_clean() {
        let handoff = speculate_schedule();
        assert!(handoff.violations.is_empty(), "{:?}", handoff.violations);
        assert_eq!(handoff.warm_hits, 3);
        let debounce = speculate_debounce_schedule();
        assert!(debounce.violations.is_empty(), "{:?}", debounce.violations);
        assert_eq!(debounce.cancelled, 1);
    }

    #[test]
    fn planted_controls_are_caught() {
        let stale = planted_stale_serve();
        assert!(stale.violations.contains(&SpecViolation::StaleServe));
        assert!(stale.violations.contains(&SpecViolation::CancelledVisible));
        let rebuild = planted_rebuild();
        assert!(rebuild.violations.contains(&SpecViolation::FrontendRedone));
    }

    #[test]
    fn a_session_needs_exactly_the_four_stages() {
        let ops = [
            SpecOp::Save { file: 0 },
            SpecOp::Settle {
                steps: SPECULATE_STEPS - 1,
            },
        ];
        let report = drive_speculate(OWNERS, &ops, true, true, 0);
        assert!(!report.sessions[0].completed);
        let ops = [
            SpecOp::Save { file: 0 },
            SpecOp::Settle {
                steps: SPECULATE_STEPS,
            },
        ];
        let report = drive_speculate(OWNERS, &ops, true, true, 0);
        assert!(report.sessions[0].completed);
        assert_eq!(report.published.len(), 1);
    }

    #[test]
    fn cancellation_counts_are_exact() {
        // Three saves in a row: two cancellations, one survivor.
        let ops = [
            SpecOp::Save { file: 0 },
            SpecOp::Save { file: 0 },
            SpecOp::Save { file: 0 },
            SpecOp::Settle {
                steps: SPECULATE_STEPS,
            },
        ];
        let report = drive_speculate(OWNERS, &ops, true, true, 0);
        assert_eq!(report.cancelled, 2);
        assert_eq!(report.sessions.len(), 1);
        assert_eq!(report.sessions[0].started_gen, 3);
    }
}
