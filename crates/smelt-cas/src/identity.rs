//! `identity`: the per-crate compile-identity record the codegen backend
//! derives from live MIR (§2.4.2, W10b).
//!
//! The backend's normalized-MIR work (the `rustc_middle` half of W10b)
//! produces one compile key per body owner; this module is the frame that
//! carries the crate's key set into the CAS, on stable Rust, mirroring the
//! §2.4.5 fallback record's shape. §3.6 invariant 4 (edit invariance) and
//! invariant 3 (determinism) are the frame's contracts:
//!
//! * the record is the **sorted, deduplicated key set** — no item names,
//!   no item order — so a rename or a reorder of items cannot look like a
//!   rebuild, and a body edit shows as exactly the changed keys
//!   ([`IdentityRecord::diff`]);
//! * the encoding is deterministic: magic, wire version, count, then the
//!   keys in increasing order, so two derivations of the same identity
//!   encode byte-identically (INV-03).

use crate::error::Error;
use crate::format::Key;

/// The record's magic: `SMID`, "smelt identity".
const MAGIC: &[u8; 4] = b"SMID";

/// The wire version of the record frame.
const WIRE_VERSION: u32 = 1;

/// The domain label under which a crate's identity record lives
/// (§2.4.2/W10b). The crate name discriminates: two crates never alias
/// their identity records.
pub const IDENTITY_LABEL: &str = "smelt identity 1";

/// A crate's compile-identity record: the sorted, deduplicated set of
/// per-item compile keys the backend derived from live MIR (§2.4.2
/// "compile identity (keys code records + ICF)"), no item names and no
/// item order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IdentityRecord {
    keys: Vec<Key>,
}

impl IdentityRecord {
    /// A record over `keys`: sorted and deduplicated (INV-03 — the
    /// encoding is deterministic, and a repeated key is one read).
    #[must_use]
    pub fn new(mut keys: Vec<Key>) -> Self {
        keys.sort_unstable();
        keys.dedup();
        Self { keys }
    }

    /// The record's keys, in increasing order.
    ///
    /// # Panics
    ///
    /// Panics never: the slice borrow cannot fail.
    #[must_use]
    pub fn keys(&self) -> &[Key] {
        &self.keys
    }

    /// The edit diff between two derivations of a crate's identity:
    /// `added` are keys only the later derivation produced, `removed` only
    /// the earlier. INV-04's gate reads through this: a comment,
    /// whitespace, or rename edit yields an empty diff, and a behaviour
    /// edit changes exactly the edited items' keys.
    #[must_use]
    pub fn diff(&self, later: &Self) -> (Vec<Key>, Vec<Key>) {
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut at = 0_usize;
        for &key in &self.keys {
            // Advance through `later`'s sorted keys, collecting both
            // directions of the merge in one pass.
            while at < later.keys.len() && later.keys[at] < key {
                added.push(later.keys[at]);
                at += 1;
            }
            if at < later.keys.len() && later.keys[at] == key {
                at += 1;
            } else {
                removed.push(key);
            }
        }
        added.extend_from_slice(&later.keys[at..]);
        (added, removed)
    }

    /// Encode the record: magic, wire version, count, then the keys in
    /// increasing order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when the key count does not fit the
    /// field that stores it — an honest error, never a silently clamped
    /// count.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::with_capacity(12 + self.keys.len() * 32);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        let count = u32::try_from(self.keys.len()).map_err(|_| Error::Overflow)?;
        out.extend_from_slice(&count.to_le_bytes());
        for key in &self.keys {
            out.extend_from_slice(key.as_bytes());
        }
        Ok(out)
    }

    /// Decode a record written by [`IdentityRecord::encode`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the bytes end mid-record, and
    /// [`Error::Integrity`] when the magic or wire version is not one this
    /// crate writes — a torn or foreign record is an error, never silent
    /// bytes (§3.6 invariant 5).
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let head = bytes.get(..12).ok_or(Error::Truncated)?;
        if &head[..4] != MAGIC {
            return Err(Error::Integrity);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&head[4..8]);
        if u32::from_le_bytes(version) != WIRE_VERSION {
            return Err(Error::Integrity);
        }
        let mut count = [0_u8; 4];
        count.copy_from_slice(&head[8..12]);
        let count = u32::from_le_bytes(count) as usize;
        let mut keys = Vec::with_capacity(count.min(4096));
        let mut at = 12;
        for _ in 0..count {
            let raw = bytes.get(at..at + 32).ok_or(Error::Truncated)?;
            let key: [u8; 32] = raw.try_into().map_err(|_| Error::Truncated)?;
            keys.push(Key::from_bytes(key));
            at += 32;
        }
        Ok(Self::new(keys))
    }
}

/// The CAS key of a crate's identity record (§2.4.2/W10b). The crate name
/// discriminates; the record itself is domain-keyed, so it is not
/// content-addressed and a new derivation replaces the old one.
#[must_use]
pub fn crate_identity_key(crate_name: &str) -> Key {
    Key::domain(IDENTITY_LABEL, &[crate_name.as_bytes()])
}

#[cfg(test)]
mod tests {
    use super::{Error, IdentityRecord, crate_identity_key};

    #[test]
    fn the_record_sorts_dedups_and_round_trips() {
        let a = crate::Key::of(b"a");
        let b = crate::Key::of(b"b");
        let c = crate::Key::of(b"c");
        let record = IdentityRecord::new(vec![c, a, b, a]);
        // The order is the keys' byte order (not the insertion order's
        // labels): sorted, deduplicated (INV-03).
        assert_eq!(record, IdentityRecord::new(vec![a, b, c]));
        assert_eq!(record.keys().len(), 3, "the repeated key folds");
        assert!(
            record.keys().windows(2).all(|pair| pair[0] < pair[1]),
            "the keys are in increasing order"
        );

        let bytes = record.encode().expect("encodes");
        assert_eq!(
            IdentityRecord::decode(&bytes).expect("decodes"),
            record,
            "the frame round-trips"
        );
        // A truncated tail is an error, never silent bytes (INV-05).
        assert!(matches!(
            IdentityRecord::decode(&bytes[..bytes.len() - 1]),
            Err(Error::Truncated)
        ));
        // A foreign magic is an error.
        let mut foreign = bytes.clone();
        foreign[2] = b'X';
        assert!(
            matches!(IdentityRecord::decode(&foreign), Err(Error::Integrity)),
            "a foreign record is refused"
        );
    }

    #[test]
    fn the_diff_names_exactly_the_changed_keys() {
        let a = crate::Key::of(b"a");
        let b = crate::Key::of(b"b");
        let c = crate::Key::of(b"c");
        // INV-04: an unchanged derivation diffs to nothing in both
        // directions.
        let record = IdentityRecord::new(vec![a, b]);
        assert_eq!(record.diff(&record), (Vec::new(), Vec::new()));
        // One item edited: one key removed, one added.
        let edited = IdentityRecord::new(vec![a, c]);
        assert_eq!(record.diff(&edited), (vec![c], vec![b]));
        assert_eq!(edited.diff(&record), (vec![b], vec![c]));
        // An added item shows only as added.
        let grown = IdentityRecord::new(vec![a, b, c]);
        assert_eq!(record.diff(&grown), (vec![c], Vec::new()));
    }

    #[test]
    fn the_record_address_is_per_crate() {
        assert_ne!(
            crate_identity_key("liba"),
            crate_identity_key("libb"),
            "two crates never alias their identity records"
        );
        assert_eq!(
            crate_identity_key("liba"),
            crate_identity_key("liba"),
            "the same crate resolves the same address"
        );
        // The label is the §2.4.2 seam's own name; changing it would
        // orphan every record, so it is pinned here.
        assert_eq!(super::IDENTITY_LABEL, "smelt identity 1");
    }
}
