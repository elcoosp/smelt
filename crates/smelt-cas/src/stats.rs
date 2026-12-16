//! The build-phase counters the INV-12 breakdown row reads (§5 W43).
//!
//! The warm-path question the plan now owns — "where does a warm cycle's
//! wall actually go when one unit rebuilt costs ~71% of the cold wall" —
//! needs the coordinator's phases measured as they happen: the store
//! edges (open, commit, flush, compaction, the flock waits §2.2.1
//! specifies), the content hashing the reuse gates and the ingest run,
//! and the scheduler's reuse decisions and metadata commits. Each edge
//! adds its elapsed microseconds and byte volume to a thread-local
//! accumulator; the coordinator snapshots it into the build report's
//! phase rows at the end of [`smelt_driver::run_build`].
//!
//! Thread-local, not global: cargo runs a target's tests concurrently in
//! one process, and two builds measured side by side must not merge
//! their walls. Every store edge a build touches runs on the calling
//! thread (the coordinator is synchronous; the workers are separate
//! processes whose own edges are outside this row by construction), so
//! the accumulator never crosses a thread boundary.
//!
//! The counters are pure observation: no build decision reads them, and
//! a disabled accumulation is the same build with the same bytes.

use std::cell::RefCell;

/// One phase's accumulated cost: wall microseconds, byte volume, and the
/// edge count that produced them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhaseRow {
    /// The phase's stable name (the INV-12 breakdown row's key).
    pub phase: &'static str,
    /// Cumulative microseconds the phase held.
    pub us: u64,
    /// Cumulative bytes the phase read, wrote, or hashed.
    pub bytes: u64,
    /// How many times the edge ran.
    pub count: u64,
}

/// The counter slots, in snapshot order. Each slot is one phase; `us`,
/// `bytes`, and `count` live in three consecutive cells.
const PHASES: &[&str] = &[
    "store_open",
    "store_commit",
    "store_compact",
    "store_flush",
    "store_persist",
    "store_tip_read",
    "store_flock_wait",
    "arena_extend",
    "arena_msync",
    "content_hash",
    "reuse_gate",
    "rlib_restore",
    "metadata_commit",
    "worker_spawn",
    "segment_build",
    "segment_parse",
    "ingot_link",
    "evidence_open",
];

/// The store's open edge (`fs::read` + parse, [`crate::filemap::FileStore::open`]).
pub const STORE_OPEN: usize = 0;
/// The engine's flip commit (the cumulative segment + slot write).
pub const STORE_COMMIT: usize = 1;
/// The watermark compaction the commit path runs.
pub const STORE_COMPACT: usize = 2;
/// The durable flush edge ([`crate::filemap::FileStore::flush`]).
pub const STORE_FLUSH: usize = 3;
/// The whole-file persist write (commit's and flush's `fs::write`).
pub const STORE_PERSIST: usize = 4;
/// The §2.2.1 head re-read (`committed_tip`, whole file).
pub const STORE_TIP_READ: usize = 5;
/// The exclusive `flock` hold's wait (`StoreLock::hold`).
pub const STORE_FLOCK_WAIT: usize = 6;
/// The mapped arena's append (`ftruncate` + remap + copy).
pub const ARENA_EXTEND: usize = 7;
/// The mapped arena's `msync(MS_SYNC)` flush.
pub const ARENA_MSYNC: usize = 8;
/// The BLAKE3 content hashing every key derives from ([`crate::format::Key::of`]).
pub const CONTENT_HASH: usize = 9;
/// The scheduler's reuse decisions (restore + read-list explain + vouch).
pub const REUSE_GATE: usize = 10;
/// The restore ladder's rungs (the CAS rlib re-materialized to the path).
pub const RLIB_RESTORE: usize = 11;
/// The mid-flight metadata commits (stability probe + container materialize).
pub const METADATA_COMMIT: usize = 12;
/// The worker process spawns (fork + exec + the driver's init).
pub const WORKER_SPAWN: usize = 13;
/// The segment builder's serialize+CRC pass over the live set.
pub const SEGMENT_BUILD: usize = 14;
/// The tip segment's verify parse (the structural pass `segment::parse_structure`
/// runs — once per commit/open with the cached tip, once per lookup
/// before it).
pub const SEGMENT_PARSE: usize = 15;

/// The covered unit's W16 image link + artifact export (§5 W46): the
/// `link_crate_ingots` edge the build path consumes and the binding-table
/// export the unit's record keeps.
pub const INGOT_LINK: usize = 16;

/// The W46 covered gate's own evidence-store open edge: `covered_vouch` and
/// `harvest_covered_unit` open the plugin's evidence store fresh per probe
/// (the grown-file discipline — the pool's worker sessions commit to it
/// while the build runs), and the edge is accounted HERE, never as the
/// structural [`STORE_OPEN`] the resident-path regression detector guards
/// (the W45 detector's teeth stay on the arena/records re-open the plan
/// root-caused; the small evidence store's per-probe read is the gate's own
/// cost, visible and honest).
pub const EVIDENCE_OPEN: usize = 17;

const CELLS: usize = PHASES.len() * 3;

thread_local! {
    static CELLS_CACHE: RefCell<[u64; CELLS]> = const { RefCell::new([0_u64; CELLS]) };
}

fn slot(phase: usize, kind: usize) -> usize {
    phase * 3 + kind
}

/// The microseconds of an elapsed duration, saturating.
#[must_use]
pub fn elapsed_us(elapsed: std::time::Duration) -> u64 {
    u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
}

/// Add elapsed microseconds to a phase.
pub fn add_us(phase: usize, us: u64) {
    debug_assert!(phase < PHASES.len(), "the phase index is out of range");
    if phase >= PHASES.len() {
        return;
    }
    CELLS_CACHE.with(|cells| {
        let mut cache = cells.borrow_mut();
        let at = slot(phase, 0);
        cache[at] = cache[at].saturating_add(us);
    });
}

/// Add byte volume to a phase.
pub fn add_bytes(phase: usize, bytes: u64) {
    debug_assert!(phase < PHASES.len(), "the phase index is out of range");
    if phase >= PHASES.len() {
        return;
    }
    CELLS_CACHE.with(|cells| {
        let mut cache = cells.borrow_mut();
        let at = slot(phase, 1);
        cache[at] = cache[at].saturating_add(bytes);
    });
}

/// Count one edge of a phase.
pub fn bump(phase: usize) {
    debug_assert!(phase < PHASES.len(), "the phase index is out of range");
    if phase >= PHASES.len() {
        return;
    }
    CELLS_CACHE.with(|cells| cells.borrow_mut()[slot(phase, 2)] += 1);
}

/// The phase name for a [`PHASES`] index.
#[must_use]
pub fn phase_name(phase: usize) -> Option<&'static str> {
    PHASES.get(phase).copied()
}

/// The number of phases the counters track.
#[must_use]
pub fn phase_count() -> usize {
    PHASES.len()
}

/// Snapshot every phase row (with a nonzero count) and reset the
/// accumulators. The coordinator calls this once per build; the row
/// order is [`PHASES`]'s order.
#[must_use]
pub fn snapshot() -> Vec<PhaseRow> {
    CELLS_CACHE.with(|cells| {
        let mut cache = cells.borrow_mut();
        let mut rows = Vec::new();
        for (index, name) in PHASES.iter().enumerate() {
            let (us, bytes, count) = (
                cache[slot(index, 0)],
                cache[slot(index, 1)],
                cache[slot(index, 2)],
            );
            if count > 0 {
                rows.push(PhaseRow {
                    phase: name,
                    us,
                    bytes,
                    count,
                });
            }
            cache[slot(index, 0)] = 0;
            cache[slot(index, 1)] = 0;
            cache[slot(index, 2)] = 0;
        }
        rows
    })
}

#[cfg(test)]
mod tests {
    use super::{
        CONTENT_HASH, SEGMENT_PARSE, STORE_COMMIT, STORE_FLUSH, STORE_OPEN, add_bytes, add_us,
        bump, phase_count, snapshot,
    };

    #[test]
    fn snapshot_covers_the_phases_it_counted_and_resets() {
        bump(STORE_OPEN);
        add_us(STORE_OPEN, 42);
        add_bytes(STORE_OPEN, 7);
        bump(STORE_FLUSH);
        bump(STORE_FLUSH);
        add_us(STORE_FLUSH, 10);
        let rows = snapshot();
        assert_eq!(rows.len(), 2, "only the counted phases snapshot");
        assert_eq!(rows[0].phase, "store_open");
        assert_eq!((rows[0].us, rows[0].bytes, rows[0].count), (42, 7, 1));
        assert_eq!(rows[1].count, 2);
        let after = snapshot();
        assert!(after.is_empty(), "the snapshot resets the accumulators");
        // W46: the covered close's `ingot_link` phase row joined the count
        // (16 -> 17); W47's gate: the covered gate's per-probe evidence
        // store open joined it (17 -> 18, `EVIDENCE_OPEN`) — the count
        // assertion follows the live phase set.
        assert_eq!(phase_count(), 18);
        add_bytes(STORE_COMMIT, 1);
        add_us(STORE_COMMIT, 1);
        bump(CONTENT_HASH);
        bump(SEGMENT_PARSE);
        let _ = snapshot();
    }
}
