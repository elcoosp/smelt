//! `smelt test` selection: the behaviour identity and the code→tests reverse
//! index.
//!
//! §2.4.2 "MIR normalization & content-hashing" of `docs/ARCHITECTURE.md`:
//!
//! > "Behaviour identity (`CodeId`) (keys test selection): full type identity +
//! >  overflow bit + dispatch reach (calls, closures, drop glue, vtables, async
//! >  poll)."
//!
//! §1.4 `smelt test` step 2:
//!
//! > "TEST SELECTION: rerun only tests whose entered-code-identity set
//! >  intersects the changed set (blaze-style postings: code→tests reverse
//! >  index). Unchanged tests report stored verdicts (not re-run)."
//!
//! [`CodeId`] is the behaviour identity the test verdict is keyed under. It is
//! an opaque 32-byte identity here; deriving it from live MIR is the nightly
//! `rustc_middle` work of the codegen backend, the same way [`CompileId`] is the
//! compile identity that backend feeds. [`Postings`] is the code→tests reverse
//! index — a CAS record under [`Tag::Postings`](crate::Tag::Postings), keyed by
//! a domain-separated hash of its own encoding — and [`select`] returns the
//! tests whose entered set intersects a changed set: exactly the tests that must
//! rerun. [`Select::select`] fetches the postings from the CAS by key and
//! selects, so the answer is read from recorded code identities, never guessed.
//!
//! [`CompileId`]: crate::CompileId

use std::collections::{BTreeMap, BTreeSet};

use crate::engine::Store;
use crate::error::Error;
use crate::format::{Key, Tag};

/// The domain label prefixed to every postings key so its domain never aliases a
/// content-addressed blob, a read-list, or a certificate.
const POSTINGS_LABEL: &str = "smelt postings";

/// On-media magic for a postings record.
const MAGIC: &[u8; 4] = b"SMPT";

/// The behaviour identity: the bytes the test selection hashes a verdict under.
/// §2.4.2: "full type identity + overflow bit + dispatch reach (calls, closures,
/// drop glue, vtables, async poll)."
///
/// This is an opaque 32-byte identity here; deriving it from live MIR is the
/// nightly `rustc_middle` work of the codegen backend. The postings index
/// consumes it as a key, fully implementable and testable on stable Rust, the
/// same way [`CompileId`](crate::CompileId) ships the compile-identity keying
/// primitive before that backend exists.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CodeId([u8; 32]);

impl CodeId {
    /// Wrap 32 raw identity bytes.
    #[must_use]
    pub const fn from_bytes(raw: [u8; 32]) -> Self {
        Self(raw)
    }

    /// The raw identity bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Debug for CodeId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in &self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// The code→tests reverse index. §1.4 "blaze-style postings: code→tests reverse
/// index".
///
/// Each [`CodeId`] the test suite entered maps to the sorted set of test keys
/// that entered it. [`Postings::affected`] (and the free [`select`]) return the
/// tests whose entered set intersects a changed set — exactly the tests that
/// must rerun. The encoding is deterministic, so two builds that recorded the
/// same entered-code sets reopen under the same [`Postings::key`].
#[derive(Clone, Debug, Default)]
pub struct Postings {
    map: BTreeMap<CodeId, BTreeSet<Key>>,
}

impl Postings {
    /// An empty postings index with no recorded tests.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that `test` entered `entered` code identities. Duplicate
    /// (code, test) pairs are folded, so a repeated entry does not change the
    /// index.
    pub fn record(&mut self, test: Key, entered: &[CodeId]) {
        for code in entered {
            self.map.entry(*code).or_default().insert(test);
        }
    }

    /// The tests whose entered set intersects `changed`, in increasing key
    /// order. §1.4: "rerun only tests whose entered-code-identity set intersects
    /// the changed set."
    #[must_use]
    pub fn affected(&self, changed: &[CodeId]) -> Vec<Key> {
        let mut tests: BTreeSet<Key> = BTreeSet::new();
        for code in changed {
            if let Some(entered) = self.map.get(code) {
                tests.extend(entered);
            }
        }
        tests.into_iter().collect()
    }

    /// Number of code identities recorded.
    #[must_use]
    pub fn code_count(&self) -> usize {
        self.map.len()
    }

    /// Every test key recorded in the index, in code order. `smelt gc`'s
    /// reachability uses this to expand a postings root (§1.4: "Indexes-of-
    /// keys let one root keep 100k records").
    pub fn test_keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.map.values().flatten().copied()
    }

    /// Whether no code identity is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Deterministic encoding for CAS storage: magic, version, the entry count,
    /// then per code identity (in increasing order) the code, the test count,
    /// and the sorted test keys.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let total_keys: usize = self.map.values().map(BTreeSet::len).sum();
        let mut out = Vec::with_capacity(8 + 4 + self.map.len() * 36 + total_keys * 32);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(
            &u32::try_from(self.map.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        for (code, tests) in &self.map {
            out.extend_from_slice(code.as_bytes());
            out.extend_from_slice(&u32::try_from(tests.len()).unwrap_or(u32::MAX).to_le_bytes());
            for test in tests {
                out.extend_from_slice(test.as_bytes());
            }
        }
        out
    }

    /// Inverse of [`encode`](Self::encode).
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadMagic`] when the magic or version is wrong,
    /// [`Error::Truncated`] when the buffer ends mid-record, and
    /// [`Error::Integrity`] when a code identity's tests are not strictly
    /// increasing or the code identities are not strictly increasing (a postings
    /// index is a sorted map, never a bag).
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let magic = bytes.get(..4).ok_or(Error::Truncated)?;
        if magic != MAGIC {
            return Err(Error::BadMagic);
        }
        let mut at = 4;
        let mut version = [0_u8; 4];
        version.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
        if u32::from_le_bytes(version) != 1 {
            return Err(Error::BadMagic);
        }
        at += 4;
        let mut count_buf = [0_u8; 4];
        count_buf.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
        let entry_count =
            usize::try_from(u32::from_le_bytes(count_buf)).map_err(|_| Error::Overflow)?;
        at += 4;

        let mut map: BTreeMap<CodeId, BTreeSet<Key>> = BTreeMap::new();
        let mut last_code: Option<CodeId> = None;
        for _ in 0..entry_count {
            let code_bytes = bytes.get(at..at + 32).ok_or(Error::Truncated)?;
            at += 32;
            let mut raw = [0_u8; 32];
            raw.copy_from_slice(code_bytes);
            let code = CodeId::from_bytes(raw);
            if last_code.is_some_and(|prior| prior >= code) {
                return Err(Error::Integrity);
            }
            last_code = Some(code);
            let mut test_count_buf = [0_u8; 4];
            test_count_buf.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
            let test_count =
                usize::try_from(u32::from_le_bytes(test_count_buf)).map_err(|_| Error::Overflow)?;
            at += 4;
            let body = bytes
                .get(at..at + test_count * 32)
                .ok_or(Error::Truncated)?;
            at += test_count * 32;
            let bucket = map.entry(code).or_default();
            let mut last_key: Option<Key> = None;
            for i in 0..test_count {
                let mut key = [0_u8; 32];
                key.copy_from_slice(&body[i * 32..i * 32 + 32]);
                let test = Key::from_bytes(key);
                if last_key.is_some_and(|prior| prior >= test) {
                    return Err(Error::Integrity);
                }
                last_key = Some(test);
                bucket.insert(test);
            }
        }
        Ok(Self { map })
    }

    /// The CAS key for this postings index: a domain-separated hash of its
    /// encoding. Two builds that recorded the same entered-code sets reopen
    /// under the same key.
    #[must_use]
    pub fn key(&self) -> Key {
        Key::domain(POSTINGS_LABEL, &[&self.encode()])
    }
}

/// Select the tests that must rerun: those whose entered-code set intersects
/// `changed`. §1.4 step 2: "rerun only tests whose entered-code-identity set
/// intersects the changed set."
///
/// This is the sans-IO core of test selection — a union over the postings index,
/// with no guessing.
#[must_use]
pub fn select(postings: &Postings, changed: &[CodeId]) -> Vec<Key> {
    postings.affected(changed)
}

/// Explain which tests rerun from a committed postings record.
///
/// [`Select::select`] fetches the postings from the store by key and selects, so
/// the answer is read from recorded code identities, never guessed.
pub trait Select {
    /// Fetch the postings stored under `postings_key` and select the tests that
    /// intersect `changed`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the postings record is absent,
    /// [`Error::Integrity`] when a fetched record is not a postings index or its
    /// encoding is malformed, and the store's own errors otherwise.
    fn select(&self, postings_key: &Key, changed: &[CodeId]) -> Result<Vec<Key>, Error>;
}

impl<S: Store + ?Sized> Select for S {
    fn select(&self, postings_key: &Key, changed: &[CodeId]) -> Result<Vec<Key>, Error> {
        let postings = read_postings(self, postings_key)?;
        Ok(select(&postings, changed))
    }
}

/// Fetch and decode the postings index stored under `key`.
fn read_postings<S: Store + ?Sized>(store: &S, key: &Key) -> Result<Postings, Error> {
    let Some((tag, bytes)) = store.get(key)? else {
        return Err(Error::NotFound);
    };
    let (kind, _) = Tag::unpack(tag).ok_or(Error::Integrity)?;
    if kind != Tag::Postings {
        return Err(Error::Integrity);
    }
    Postings::decode(&bytes)
}

#[cfg(test)]
mod tests {
    use super::{CodeId, Postings, select};

    fn code(seed: u8) -> CodeId {
        let mut raw = [0_u8; 32];
        raw[0] = seed;
        CodeId::from_bytes(raw)
    }

    fn test_key(seed: u8) -> crate::format::Key {
        let mut raw = [0_u8; 32];
        raw[0] = seed;
        crate::format::Key::from_bytes(raw)
    }

    #[test]
    fn record_folds_duplicate_pairs() {
        let mut postings = Postings::new();
        postings.record(test_key(1), &[code(1), code(2)]);
        postings.record(test_key(1), &[code(1)]); // duplicate folded
        assert_eq!(postings.code_count(), 2);
        assert_eq!(
            select(&postings, &[code(1)]),
            vec![test_key(1)],
            "a test is selected once even if recorded twice"
        );
    }

    #[test]
    fn encode_round_trips() {
        let mut postings = Postings::new();
        postings.record(test_key(2), &[code(1)]);
        postings.record(test_key(1), &[code(1), code(2)]);
        let bytes = postings.encode();
        let reopened = Postings::decode(&bytes).expect("postings must reopen");
        assert_eq!(select(&reopened, &[code(1)]), select(&postings, &[code(1)]));
        assert_eq!(reopened.key(), postings.key());
    }

    #[test]
    fn decode_rejects_unsorted_test_keys() {
        // Forge a record whose single code identity's tests are out of order:
        // magic, version, entry_count=1, code, test_count=2, then a high key
        // before a low key. A postings index is a sorted map, never a bag.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"SMPT");
        bytes.extend_from_slice(&1_u32.to_le_bytes()); // version
        bytes.extend_from_slice(&1_u32.to_le_bytes()); // entry_count = 1
        bytes.extend_from_slice(code(1).as_bytes());
        bytes.extend_from_slice(&2_u32.to_le_bytes()); // two test keys
        let mut hi = [0_u8; 32];
        hi[0] = 9;
        let mut lo = [0_u8; 32];
        lo[0] = 1;
        // Insert out of order (hi before lo) — must be rejected.
        bytes.extend_from_slice(&hi);
        bytes.extend_from_slice(&lo);
        assert!(Postings::decode(&bytes).is_err());
    }
}
