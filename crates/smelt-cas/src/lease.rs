//! The §2.2.6 lease protocol: live commands' roots, scanned and reaped.
//!
//! §2.2.6 of `docs/ARCHITECTURE.md`:
//!
//! > "Each live command writes `run/leases/<pid>.lease` = `{ generation,
//! >  roots: [Key] }` (its answer's read-list) at answer time, removes it
//! >  at exit; a stale lease (pid dead, verified by `kill(pid,0)`) is
//! >  reapable. GC roots = union of live leases + checkout answers."
//!
//! This module is that protocol's decision core, sans-IO like the rest of
//! the crate's gc seam ([`crate::gc`]): a [`Lease`] encodes and decodes the
//! file's exact bytes, [`scan`] decides liveness through an injected
//! closure (the real edge passes `kill(pid, 0)`), and [`unify`] folds the
//! live leases' roots into the collection's [`Roots`]. A lease whose bytes
//! do not decode is *refused*, never guessed at — it protects nothing and
//! is reported, the honesty rule §3.6 invariant 1 fixes for every key.

use crate::format::Key;
use crate::gc::Roots;

/// The lease protocol's magic string, versioned like every other record
/// format in this crate (`"generation 1"`, `"smelt code 1"`).
const LEASE_MAGIC: &str = "smelt lease 1";

/// A live command's lease: the plan's `{ generation, roots: [Key] }` under
/// the writing process's pid (§2.2.6 — the file name carries the pid, the
/// body carries the answer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    /// The process the lease names; the file name is `<pid>.lease`.
    pub pid: u32,
    /// The generation the command answered.
    pub generation: u64,
    /// The root keys the command's answer reads through (its answer's
    /// read-list, §2.2.6).
    pub roots: Vec<Key>,
}

impl Lease {
    /// Encode the lease's file bytes: magic, generation, pid, root count,
    /// then the raw keys. Deterministic, so a lease round-trips exactly.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut wire = Vec::with_capacity(64 + self.roots.len() * 32);
        wire.extend_from_slice(LEASE_MAGIC.as_bytes());
        wire.extend_from_slice(&self.generation.to_le_bytes());
        wire.extend_from_slice(&self.pid.to_le_bytes());
        wire.extend_from_slice(
            &u32::try_from(self.roots.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        for key in &self.roots {
            wire.extend_from_slice(key.as_bytes());
        }
        wire
    }

    /// Decode a lease file's bytes for the pid its file name carries.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Integrity`](crate::Error::Integrity) when the magic,
    /// the framing, or the pid disagrees — a refused lease protects nothing.
    pub fn decode(pid: u32, bytes: &[u8]) -> Result<Self, crate::Error> {
        let magic = LEASE_MAGIC.as_bytes();
        let mut cursor = 0_usize;
        let read = |cursor: &mut usize, len: usize| -> Result<&[u8], crate::Error> {
            let slice = bytes
                .get(*cursor..*cursor + len)
                .ok_or(crate::Error::Integrity)?;
            *cursor += len;
            Ok(slice)
        };
        if read(&mut cursor, magic.len())? != magic {
            return Err(crate::Error::Integrity);
        }
        let generation = u64::from_le_bytes(
            read(&mut cursor, 8)?
                .try_into()
                .map_err(|_| crate::Error::Integrity)?,
        );
        let recorded = u32::from_le_bytes(
            read(&mut cursor, 4)?
                .try_into()
                .map_err(|_| crate::Error::Integrity)?,
        );
        if recorded != pid {
            return Err(crate::Error::Integrity);
        }
        let count = u32::from_le_bytes(
            read(&mut cursor, 4)?
                .try_into()
                .map_err(|_| crate::Error::Integrity)?,
        );
        let count = usize::try_from(count).map_err(|_| crate::Error::Integrity)?;
        let mut roots = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            let raw = read(&mut cursor, 32)?;
            roots.push(Key::from_bytes(
                raw.try_into().map_err(|_| crate::Error::Integrity)?,
            ));
        }
        Ok(Self {
            pid,
            generation,
            roots,
        })
    }
}

/// What one lease-directory scan decided. Every pid in the directory lands
/// in exactly one bucket: live leases protect, stale leases are reaped by
/// the caller, refused leases are reported and left alone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LeaseScan {
    /// Leases whose pid is alive: their roots join the collection's.
    pub live: Vec<Lease>,
    /// Pids whose lease is stale (the liveness probe said dead): the caller
    /// unlinks `<pid>.lease`.
    pub stale: Vec<u32>,
    /// Pids whose lease bytes refused to decode: reported, never guessed.
    pub refused: Vec<u32>,
}

/// Scan the lease directory's entries — one `(pid, bytes)` pair per file —
/// against the injected liveness probe (`kill(pid, 0)` at the real edge).
/// The plan's stale rule is the decision: dead pid ⇒ reapable.
pub fn scan<'a>(
    entries: impl IntoIterator<Item = (u32, &'a [u8])>,
    alive: &dyn Fn(u32) -> bool,
) -> LeaseScan {
    let mut decided = LeaseScan::default();
    for (pid, bytes) in entries {
        if !alive(pid) {
            decided.stale.push(pid);
            continue;
        }
        match Lease::decode(pid, bytes) {
            Ok(lease) => decided.live.push(lease),
            Err(_) => decided.refused.push(pid),
        }
    }
    decided
}

/// Fold the scan's live leases into the collection's root set: the plan's
/// "GC roots = union of live leases + checkout answers" — the checkout
/// answers' half is the caller's (the certificate chain), this is the
/// leases' half.
#[must_use]
pub fn unify(decided: &LeaseScan) -> Roots {
    let mut roots = Roots::new();
    for lease in &decided.live {
        for key in &lease.roots {
            roots.lease(*key);
        }
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::{Lease, LeaseScan, scan, unify};

    fn lease(pid: u32, generation: u64, roots: &[&[u8]]) -> Lease {
        Lease {
            pid,
            generation,
            roots: roots.iter().map(|seed| crate::Key::of(seed)).collect(),
        }
    }

    #[test]
    fn a_lease_round_trips_through_its_file_bytes() {
        let written = lease(4193, 12, &[b"root one", b"root two"]);
        let bytes = written.encode();
        let read = Lease::decode(4193, &bytes).expect("the lease decodes");
        assert_eq!(written, read, "the round trip is exact");
    }

    #[test]
    fn a_lease_refuses_wrong_magic_pid_or_framing() {
        let bytes = lease(7, 1, &[b"root"]).encode();
        assert!(
            Lease::decode(8, &bytes).is_err(),
            "a pid disagreement refuses the lease"
        );
        let mut torn = bytes.clone();
        torn[0] = b'X';
        assert!(Lease::decode(7, &torn).is_err(), "wrong magic refuses");
        assert!(
            Lease::decode(7, &bytes[..bytes.len() - 1]).is_err(),
            "a truncated key refuses"
        );
        assert!(Lease::decode(7, b"not a lease").is_err(), "garbage refuses");
    }

    #[test]
    fn the_scan_buckets_live_stale_and_refused() {
        let live = lease(101, 1, &[b"kept"]);
        let stale = lease(102, 1, &[b"gone"]);
        let refused_pid = 103_u32;
        // Only 102 is dead: a stale file is reapable whatever its bytes
        // say (§2.2.6), so the refused bucket needs a live writer.
        let alive = |pid: u32| pid != 102;
        let decided = scan(
            [
                (101, live.encode().as_slice()),
                (102, stale.encode().as_slice()),
                (refused_pid, b"garbage".as_slice()),
            ],
            &alive,
        );
        assert_eq!(decided.live, vec![live], "the live lease protects");
        assert_eq!(decided.stale, vec![102], "the dead pid is reaped");
        assert_eq!(
            decided.refused,
            vec![103],
            "garbage is refused, never guessed"
        );
    }

    #[test]
    fn the_planted_control_a_stale_lease_must_not_protect() {
        // §3.7: the check needs teeth. The honest scan drops the stale
        // lease's roots; the planted scan (liveness always true) honors it
        // — and the root sets differ by exactly the stale lease's keys,
        // which is the mutation the collection would otherwise miss.
        let stale = lease(999, 1, &[b"guarded"]);
        let alive_honest = |_pid: u32| false;
        let alive_planted = |_pid: u32| true;
        let honest = unify(&scan([(999, stale.encode().as_slice())], &alive_honest));
        let planted = unify(&scan([(999, stale.encode().as_slice())], &alive_planted));
        assert_eq!(honest.len(), 0, "the honest scan protects nothing");
        assert_eq!(planted.len(), 1, "the planted scan honors the stale lease");
    }

    #[test]
    fn unify_folds_every_live_lease_into_the_roots() {
        let first = lease(1, 1, &[b"first root"]);
        let second = lease(2, 2, &[b"second root", b"first root"]);
        let decided = LeaseScan {
            live: vec![first, second],
            stale: Vec::new(),
            refused: Vec::new(),
        };
        let roots = unify(&decided);
        assert_eq!(roots.len(), 2, "the union dedups shared roots");
    }
}
