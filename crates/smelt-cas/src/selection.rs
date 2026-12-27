//! `selection`: the per-crate behaviour-selection record the codegen
//! backend derives from live MIR (§2.4.2, W26).
//!
//! §2.4.2 fixes the second identity:
//!
//! > "Behaviour identity (`CodeId`) (keys test selection): full type
//! >  identity + overflow bit + dispatch reach (calls, closures, drop
//! >  glue, vtables, async poll)."
//!
//! and §1.4 `smelt test` step 2 the consumer:
//!
//! > "TEST SELECTION: rerun only tests whose entered-code-identity set
//! >  intersects the changed set (blaze-style postings: code→tests
//! >  reverse index)."
//!
//! The backend's `rustc_middle` half of W26 produces, per body, the
//! compile key the identity record already carries plus the body's
//! `CodeId`; it discovers the crate's `#[test]` items and each test's
//! entered-code-identity set (the transitive call closure, cross-crate
//! callees included). This module is the frame that carries that
//! derivation into the CAS, on stable Rust, mirroring the §2.4.2
//! identity record's shape. The contracts:
//!
//! * the bindings are the **sorted, deduplicated compile-key → `CodeId`
//!   map** — no item names, no item order — so a rename or a reorder of
//!   items cannot look like a rebuild (INV-04), and a body edit shows as
//!   exactly the changed bindings ([`SelectionRecord::diff_bindings`]);
//! * the changed set ([`SelectionRecord::changed`]) binds the key diff to
//!   code identities: the code identities a rebuild invalidated, old and
//!   new — the input the postings intersection answers from (INV-02: a
//!   test whose entered set contains either side must rerun);
//! * the encoding is deterministic: magic, wire version, counts, then
//!   entries in increasing order (INV-03).

use std::collections::{BTreeMap, BTreeSet};

use crate::error::Error;
use crate::format::Key;
use crate::testsel::{CodeId, Postings};

/// The record's magic: `SMSR`, "smelt selection".
const MAGIC: &[u8; 4] = b"SMSR";

/// The wire version of the record frame.
const WIRE_VERSION: u32 = 1;

/// The domain label under which a crate's selection record lives
/// (§2.4.2/W26). The crate name discriminates: two crates never alias
/// their selection records.
pub const SELECTION_LABEL: &str = "smelt selection 1";

/// The domain label under which a test item's report key lives (§1.4
/// "code→tests reverse index"). The spelling is the *report's* identity —
/// which tests rerun — never the code identity's (INV-04 keeps names out
/// of compile keys and `CodeId`s, not out of the answers).
pub const TEST_LABEL: &str = "smelt test 1";

/// A crate's behaviour-selection record (§2.4.2, W26): the sorted
/// per-body compile-key → [`CodeId`] bindings the backend derived from
/// live MIR, the per-`#[test]` item's entered-code-identity set — the
/// code the test executes, itself and every callee the dispatch reaches,
/// cross-crate included — and the def-path → `CodeId` table a dependent
/// crate's session reads its callees' identities from (§1.4: the
/// identities are computed *from CAS*; a cross-crate call edge resolves
/// through the dependency's record, never by re-deriving a body the
/// session does not carry). The spellings are the *resolution* layer —
/// the identities themselves hash no names (INV-04).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectionRecord {
    bindings: BTreeMap<Key, CodeId>,
    entered: BTreeMap<Key, BTreeSet<CodeId>>,
    paths: BTreeMap<String, CodeId>,
}

impl SelectionRecord {
    /// A record over `bindings`, `entered`, and `paths`: sorted maps,
    /// duplicates folded (INV-03 — the encoding is deterministic, and a
    /// repeated entry is one entry).
    #[must_use]
    pub fn new(
        bindings: Vec<(Key, CodeId)>,
        entered: Vec<(Key, Vec<CodeId>)>,
        paths: Vec<(String, CodeId)>,
    ) -> Self {
        let bindings: BTreeMap<Key, CodeId> = bindings.into_iter().collect();
        let entered: BTreeMap<Key, BTreeSet<CodeId>> = entered
            .into_iter()
            .map(|(test, codes)| (test, codes.into_iter().collect()))
            .collect();
        let paths: BTreeMap<String, CodeId> = paths.into_iter().collect();
        Self {
            bindings,
            entered,
            paths,
        }
    }

    /// The per-body bindings, in compile-key order: the compile key a
    /// body's code was built under, bound to the `CodeId` that names its
    /// behaviour.
    #[must_use]
    pub fn bindings(&self) -> &BTreeMap<Key, CodeId> {
        &self.bindings
    }

    /// The entered-code-identity sets, in test-key order.
    #[must_use]
    pub fn entered(&self) -> &BTreeMap<Key, BTreeSet<CodeId>> {
        &self.entered
    }

    /// The def-path → `CodeId` table a dependent crate's session resolves
    /// its cross-crate callees through, in path order.
    #[must_use]
    pub fn paths(&self) -> &BTreeMap<String, CodeId> {
        &self.paths
    }

    /// One def path's `CodeId`, as this crate's session derived it.
    #[must_use]
    pub fn code_of_path(&self, path: &str) -> Option<CodeId> {
        self.paths.get(path).copied()
    }

    /// The binding diff between two derivations of a crate's selection:
    /// `added` are compile keys only the later derivation produced,
    /// `removed` only the earlier. INV-04's gate reads through this: a
    /// comment, whitespace, or rename edit yields an empty diff, and a
    /// behaviour edit changes exactly the edited bodies' bindings.
    #[must_use]
    pub fn diff_bindings(&self, later: &Self) -> (Vec<Key>, Vec<Key>) {
        let added = later
            .bindings
            .keys()
            .filter(|key| !self.bindings.contains_key(key))
            .copied()
            .collect();
        let removed = self
            .bindings
            .keys()
            .filter(|key| !later.bindings.contains_key(key))
            .copied()
            .collect();
        (added, removed)
    }

    /// The code identities this derivation invalidated against
    /// `previous`: the `CodeId`s of bodies whose compile key is new,
    /// removed, or rebound — old and new both, because a test recorded
    /// against either build's entered set must rerun (INV-02: the
    /// intersection is answered from recorded identities, never guessed).
    #[must_use]
    pub fn changed(&self, previous: &Self) -> Vec<CodeId> {
        let mut changed: BTreeSet<CodeId> = BTreeSet::new();
        for (key, code) in &self.bindings {
            match previous.bindings.get(key) {
                Some(prior) => {
                    if prior != code {
                        changed.insert(*code);
                        changed.insert(*prior);
                    }
                }
                None => {
                    changed.insert(*code);
                }
            }
        }
        for (key, code) in &previous.bindings {
            if !self.bindings.contains_key(key) {
                changed.insert(*code);
            }
        }
        changed.into_iter().collect()
    }

    /// Every test key this crate's record carries an entered set for, in
    /// increasing order (§1.4: the postings answer in test-key order).
    pub fn test_keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.entered.keys().copied()
    }

    /// One test's entered-code-identity set, in increasing order.
    #[must_use]
    pub fn entered_of(&self, test: &Key) -> Option<Vec<CodeId>> {
        self.entered
            .get(test)
            .map(|codes| codes.iter().copied().collect())
    }

    /// The code→tests reverse index this record feeds (§1.4): every
    /// entered `(code, test)` pair folded into a cas [`Postings`].
    #[must_use]
    pub fn postings(&self) -> Postings {
        let mut postings = Postings::new();
        for (test, codes) in &self.entered {
            postings.record(*test, &codes.iter().copied().collect::<Vec<_>>());
        }
        postings
    }

    /// Encode the record: magic, wire version, the binding count, the
    /// bindings (compile key, code id) in increasing key order, the
    /// entered-set count, then per test (in increasing key order) the
    /// test key, its code count, and its codes in increasing order, then
    /// the path-table count and per path (in increasing byte order) its
    /// length, bytes, and code id.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when a count does not fit the field
    /// that stores it — an honest error, never a silently clamped count.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let total_codes: usize = self.entered.values().map(BTreeSet::len).sum();
        let path_bytes: usize = self.paths.keys().map(String::len).sum();
        let mut out = Vec::with_capacity(
            16 + self.bindings.len() * 64
                + self.entered.len() * 36
                + total_codes * 32
                + self.paths.len() * 40
                + path_bytes,
        );
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        let binding_count = u32::try_from(self.bindings.len()).map_err(|_| Error::Overflow)?;
        out.extend_from_slice(&binding_count.to_le_bytes());
        for (key, code) in &self.bindings {
            out.extend_from_slice(key.as_bytes());
            out.extend_from_slice(code.as_bytes());
        }
        let entered_count = u32::try_from(self.entered.len()).map_err(|_| Error::Overflow)?;
        out.extend_from_slice(&entered_count.to_le_bytes());
        for (test, codes) in &self.entered {
            out.extend_from_slice(test.as_bytes());
            let code_count = u32::try_from(codes.len()).map_err(|_| Error::Overflow)?;
            out.extend_from_slice(&code_count.to_le_bytes());
            for code in codes {
                out.extend_from_slice(code.as_bytes());
            }
        }
        let path_count = u32::try_from(self.paths.len()).map_err(|_| Error::Overflow)?;
        out.extend_from_slice(&path_count.to_le_bytes());
        for (path, code) in &self.paths {
            let path_len = u32::try_from(path.len()).map_err(|_| Error::Overflow)?;
            out.extend_from_slice(&path_len.to_le_bytes());
            out.extend_from_slice(path.as_bytes());
            out.extend_from_slice(code.as_bytes());
        }
        Ok(out)
    }

    /// Decode a record written by [`SelectionRecord::encode`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the bytes end mid-record,
    /// [`Error::Integrity`] when the magic or wire version is not one
    /// this crate writes or an ordering contract is violated (a sorted
    /// map, never a bag), and [`Error::Overflow`] when a count is out of
    /// range — a torn or foreign record is an error, never silent bytes
    /// (§3.6 invariant 5).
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
        let binding_count =
            usize::try_from(u32::from_le_bytes(count)).map_err(|_| Error::Overflow)?;

        let mut at = 12;
        let mut bindings = BTreeMap::new();
        let mut last_key: Option<Key> = None;
        for _ in 0..binding_count {
            let raw = bytes.get(at..at + 64).ok_or(Error::Truncated)?;
            at += 64;
            let mut key_raw = [0_u8; 32];
            key_raw.copy_from_slice(&raw[..32]);
            let key = Key::from_bytes(key_raw);
            if last_key.is_some_and(|prior| prior >= key) {
                return Err(Error::Integrity);
            }
            last_key = Some(key);
            let mut code_raw = [0_u8; 32];
            code_raw.copy_from_slice(&raw[32..]);
            bindings.insert(key, CodeId::from_bytes(code_raw));
        }

        let mut count_buf = [0_u8; 4];
        count_buf.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
        at += 4;
        let entered_count =
            usize::try_from(u32::from_le_bytes(count_buf)).map_err(|_| Error::Overflow)?;
        let mut entered = BTreeMap::new();
        let mut last_test: Option<Key> = None;
        for _ in 0..entered_count {
            let mut test_raw = [0_u8; 32];
            test_raw.copy_from_slice(bytes.get(at..at + 32).ok_or(Error::Truncated)?);
            at += 32;
            let test = Key::from_bytes(test_raw);
            if last_test.is_some_and(|prior| prior >= test) {
                return Err(Error::Integrity);
            }
            last_test = Some(test);
            let mut count_buf = [0_u8; 4];
            count_buf.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
            at += 4;
            let code_count =
                usize::try_from(u32::from_le_bytes(count_buf)).map_err(|_| Error::Overflow)?;
            let codes_bytes = bytes
                .get(at..at + code_count * 32)
                .ok_or(Error::Truncated)?;
            at += code_count * 32;
            let mut codes = BTreeSet::new();
            let mut last_code: Option<CodeId> = None;
            for i in 0..code_count {
                let mut code_raw = [0_u8; 32];
                code_raw.copy_from_slice(&codes_bytes[i * 32..i * 32 + 32]);
                let code = CodeId::from_bytes(code_raw);
                if last_code.is_some_and(|prior| prior >= code) {
                    return Err(Error::Integrity);
                }
                last_code = Some(code);
                codes.insert(code);
            }
            entered.insert(test, codes);
        }

        let mut count_buf = [0_u8; 4];
        count_buf.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
        at += 4;
        let path_count =
            usize::try_from(u32::from_le_bytes(count_buf)).map_err(|_| Error::Overflow)?;
        let mut paths = BTreeMap::new();
        let mut last_path: Option<&str> = None;
        for _ in 0..path_count {
            let mut len_buf = [0_u8; 4];
            len_buf.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
            at += 4;
            let path_len =
                usize::try_from(u32::from_le_bytes(len_buf)).map_err(|_| Error::Overflow)?;
            let path_bytes = bytes.get(at..at + path_len).ok_or(Error::Truncated)?;
            at += path_len;
            let path = std::str::from_utf8(path_bytes).map_err(|_| Error::Integrity)?;
            if last_path.is_some_and(|prior| prior >= path) {
                return Err(Error::Integrity);
            }
            last_path = Some(path);
            let mut code_raw = [0_u8; 32];
            code_raw.copy_from_slice(bytes.get(at..at + 32).ok_or(Error::Truncated)?);
            at += 32;
            paths.insert(path.to_owned(), CodeId::from_bytes(code_raw));
        }
        Ok(Self {
            bindings,
            entered,
            paths,
        })
    }
}

/// The CAS key of a crate's selection record (§2.4.2/W26). The crate name
/// discriminates; the record itself is domain-keyed, so it is not
/// content-addressed and a new derivation replaces the old one.
#[must_use]
pub fn selection_key(crate_name: &str) -> Key {
    Key::domain(SELECTION_LABEL, &[crate_name.as_bytes()])
}

/// The domain label under which a crate's HARNESS selection record lives
/// (§2.4.2/W26, the M1 warm-verdict fix). A `--test` session's derivation
/// carries the `cfg(test)` items' bindings beside the lib bodies', so a
/// harness record riding the lib record's key made the next run's
/// changed-set read — the lib sessions' records are the current side —
/// diff the harness items as code that moved, and every warm run reran
/// the whole suite. The harness record keeps its own domain; the lib
/// record stays the changed set's stable current side.
pub const HARNESS_SELECTION_LABEL: &str = "smelt selection harness 1";

/// The CAS key of a crate's harness selection record (the `--test`
/// session's derivation, whose bindings fold the `cfg(test)` items). See
/// [`HARNESS_SELECTION_LABEL`].
#[must_use]
pub fn harness_selection_key(crate_name: &str) -> Key {
    Key::domain(HARNESS_SELECTION_LABEL, &[crate_name.as_bytes()])
}

/// The domain label one crate's `--test` session inputs fold under (W106):
/// the cached harness record and the harness binary ride this key, so an
/// unchanged crate serves both without a rustc session.
pub const HARNESS_SESSION_LABEL: &str = "smelt harness session 1";

/// The content key of one crate's harness session (W106): `inputs` is the
/// digest of the crate's source tree, its direct dependency rlibs and the
/// plugin dylib's identity. A stored harness record under this key is the
/// session's answer for exactly those bytes.
#[must_use]
pub fn harness_session_key(crate_name: &str, inputs: &Key) -> Key {
    Key::domain(
        HARNESS_SESSION_LABEL,
        &[crate_name.as_bytes(), inputs.as_bytes()],
    )
}

/// The report key of one test item (§1.4 "code→tests reverse index"): the
/// crate and the item's def-path spelling, domain-separated. The postings
/// answer with these keys; the code identities stay name-free (INV-04).
#[must_use]
pub fn test_key(crate_name: &str, item_path: &str) -> Key {
    Key::domain(TEST_LABEL, &[crate_name.as_bytes(), item_path.as_bytes()])
}

#[cfg(test)]
mod tests {
    use super::{Error, SelectionRecord, selection_key, test_key};
    use crate::Tag;
    use crate::testsel::CodeId;

    fn code(seed: u8) -> CodeId {
        let mut raw = [0_u8; 32];
        raw[0] = seed;
        CodeId::from_bytes(raw)
    }

    fn key(seed: u8) -> crate::format::Key {
        let mut raw = [0_u8; 32];
        raw[0] = seed;
        crate::format::Key::from_bytes(raw)
    }

    fn record() -> SelectionRecord {
        SelectionRecord::new(
            vec![(key(1), code(10)), (key(2), code(11))],
            vec![
                (
                    test_key("liba", "liba::anchor_test"),
                    vec![code(10), code(12)],
                ),
                (test_key("libb", "libb::doubled_test"), vec![code(10)]),
            ],
            vec![
                ("liba::anchor".to_owned(), code(10)),
                ("liba::anchor_test".to_owned(), code(12)),
            ],
        )
    }

    #[test]
    fn the_record_sorts_folds_and_round_trips() {
        let record = record();
        assert_eq!(record.bindings().len(), 2, "the bindings are two");
        assert_eq!(record.entered().len(), 2, "the entered sets are two");

        let bytes = record.encode().expect("encodes");
        let decoded = SelectionRecord::decode(&bytes).expect("decodes");
        assert_eq!(&decoded, &record, "the frame round-trips");
        assert_eq!(
            decoded.code_of_path("liba::anchor"),
            Some(code(10)),
            "the def-path table rides the frame"
        );
        assert_eq!(
            decoded.code_of_path("liba::absent"),
            None,
            "an unrecorded path reads as absent"
        );
        // A truncated tail is an error, never silent bytes (INV-05).
        assert!(matches!(
            SelectionRecord::decode(&bytes[..bytes.len() - 1]),
            Err(Error::Truncated)
        ));
        // A foreign magic is an error.
        let mut foreign = bytes.clone();
        foreign[2] = b'X';
        assert!(
            matches!(SelectionRecord::decode(&foreign), Err(Error::Integrity)),
            "a foreign record is refused"
        );
    }

    #[test]
    fn decode_rejects_unsorted_maps() {
        // Forge a record whose bindings are out of order: magic, version,
        // binding_count=2, then a high key before a low key. A selection
        // record is a sorted map, never a bag.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"SMSR");
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&2_u32.to_le_bytes());
        bytes.extend_from_slice(key(9).as_bytes());
        bytes.extend_from_slice(code(1).as_bytes());
        bytes.extend_from_slice(key(1).as_bytes());
        bytes.extend_from_slice(code(2).as_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes()); // entered_count = 0
        assert!(
            matches!(SelectionRecord::decode(&bytes), Err(Error::Integrity)),
            "an unsorted bindings map is refused"
        );
    }

    #[test]
    fn the_binding_diff_names_exactly_the_changed_keys() {
        // INV-04: an unchanged derivation diffs to nothing in both
        // directions — a rebinding of the same compile key is not a key
        // diff (that is `changed`'s answer, below).
        let record = record();
        assert_eq!(record.diff_bindings(&record), (Vec::new(), Vec::new()));
        // One body edited away and one added: one key removed, one added.
        let edited = SelectionRecord::new(
            vec![(key(1), code(10)), (key(3), code(13))],
            record
                .test_keys()
                .map(|test| {
                    let codes = record.entered_of(&test).unwrap_or_default();
                    (test, codes)
                })
                .collect(),
            Vec::new(),
        );
        let (added, removed) = record.diff_bindings(&edited);
        assert_eq!(added, vec![key(3)], "the new key is added");
        assert_eq!(removed, vec![key(2)], "the old binding's key is removed");
    }

    #[test]
    fn changed_names_old_and_new_code_identities() {
        // INV-02: a body edit invalidates both sides — the code identity
        // the previous build recorded and the one this build derived.
        let previous = SelectionRecord::new(
            vec![(key(1), code(10)), (key(2), code(11))],
            Vec::new(),
            Vec::new(),
        );
        let current = SelectionRecord::new(
            vec![(key(1), code(10)), (key(2), code(14))],
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(
            current.changed(&current),
            Vec::new(),
            "a self-diff names nothing"
        );
        let mut changed = current.changed(&previous);
        changed.sort();
        assert_eq!(
            changed,
            vec![code(11), code(14)],
            "the old and the new code identity are both named"
        );
        // A removed body contributes its old identity; a new one its new.
        let grown = SelectionRecord::new(
            vec![(key(1), code(10)), (key(3), code(15))],
            Vec::new(),
            Vec::new(),
        );
        let mut changed = grown.changed(&previous);
        changed.sort();
        assert_eq!(changed, vec![code(11), code(15)]);
    }

    #[test]
    fn the_postings_answer_the_intersection() {
        // §1.4 step 2: the record feeds the reverse index, and the index
        // answers exactly the tests whose entered set intersects the
        // changed set.
        let record = record();
        let postings = record.postings();
        let mut selected = crate::testsel::select(&postings, &[code(10)]);
        selected.sort_unstable();
        let mut expected = vec![
            test_key("liba", "liba::anchor_test"),
            test_key("libb", "libb::doubled_test"),
        ];
        expected.sort_unstable();
        assert_eq!(
            selected, expected,
            "both tests that entered the changed code rerun"
        );
        assert!(
            crate::testsel::select(&postings, &[code(12)]).len() == 1,
            "only the test that entered the isolated code reruns"
        );
    }

    #[test]
    fn the_record_addresses_are_per_crate_and_per_item() {
        assert_ne!(
            selection_key("liba"),
            selection_key("libb"),
            "two crates never alias their selection records"
        );
        assert_eq!(
            selection_key("liba"),
            selection_key("liba"),
            "the same crate resolves the same address"
        );
        assert_ne!(
            test_key("liba", "liba::anchor_test"),
            test_key("liba", "liba::other_test"),
            "two items never alias one report key"
        );
        // The labels are the seam's own names; changing them would orphan
        // every record, so they are pinned here.
        assert_eq!(super::SELECTION_LABEL, "smelt selection 1");
        assert_eq!(super::TEST_LABEL, "smelt test 1");
    }

    #[test]
    fn the_selection_tag_is_the_format_reserves_it() {
        // The tag the record packs is the one the format reserves for the
        // W26 selection records — it unpacks, and it is not
        // content-addressed (a new derivation replaces the old one).
        let packed = Tag::Selection.pack(false);
        assert_eq!(Tag::unpack(packed), Some((Tag::Selection, false)));
        assert!(!Tag::Selection.content_addressed());
    }
}
