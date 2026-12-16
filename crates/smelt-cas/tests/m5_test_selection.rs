//! M5 test selection acceptance tests.
//!
//! These pin the plan's §1.4 `smelt test` spec, §2.4.2 `CodeId`, and the §4.2
//! M5 gate, quoted verbatim from `docs/ARCHITECTURE.md`:
//!
//! > "TEST SELECTION: rerun only tests whose entered-code-identity set
//! >  intersects the changed set (blaze-style postings: code→tests reverse
//! >  index). Unchanged tests report stored verdicts (not re-run)." (§1.4 step 2)
//! > "Behaviour identity (`CodeId`) (keys test selection): full type identity +
//! >  overflow bit + dispatch reach (calls, closures, drop glue, vtables, async
//! >  poll)." (§2.4.2)
//! > "only affected tests rerun" (§4.2 M5 gate)
//!
//! A [`Postings`] is the code→tests reverse index: each test records the
//! [`CodeId`]s of the code it entered, and [`select`] returns the tests whose
//! entered set intersects the changed set — exactly the tests that must rerun.
//! [`Select::select`] fetches the postings from the CAS by key and selects, so
//! the answer is read from recorded code identities, never guessed.

use smelt_cas::{CodeId, Error, Key, MemoryStore, Postings, Select, Store, Tag, select};

/// A throwaway behaviour identity standing in for a piece of entered code.
fn code(seed: u8) -> CodeId {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    CodeId::from_bytes(raw)
}

/// A throwaway test key.
fn test_key(seed: u8) -> Key {
    Key::domain("smelt testsel test", &[&[seed]])
}

#[test]
fn only_tests_entering_a_changed_code_identity_rerun() {
    // Plan §4.2 M5 gate + §1.4 step 2: "rerun only tests whose entered-code-
    // identity set intersects the changed set".
    let mut postings = Postings::new();
    // test_a enters code 1 and 2; test_b enters code 2 and 3; test_c enters code 4.
    postings.record(test_key(b'a'), &[code(1), code(2)]);
    postings.record(test_key(b'b'), &[code(2), code(3)]);
    postings.record(test_key(b'c'), &[code(4)]);
    // code 2 changed → only tests entering code 2 rerun: a and b. The result is
    // sorted by key, so compare against the sorted expected set.
    let affected = select(&postings, &[code(2)]);
    let mut expected = vec![test_key(b'a'), test_key(b'b')];
    expected.sort();
    assert_eq!(affected, expected, "only tests entering code 2 must rerun");
}

#[test]
fn a_changed_code_no_test_entered_selects_nothing() {
    let mut postings = Postings::new();
    postings.record(test_key(b'a'), &[code(1)]);
    assert!(
        select(&postings, &[code(9)]).is_empty(),
        "a code identity no test entered selects nothing"
    );
}

#[test]
fn selection_deduplicates_tests_entering_many_changed_codes() {
    // test_a enters both code 1 and code 2; both change → a is selected once.
    let mut postings = Postings::new();
    postings.record(test_key(b'a'), &[code(1), code(2)]);
    postings.record(test_key(b'b'), &[code(3)]);
    let affected = select(&postings, &[code(1), code(2)]);
    assert_eq!(affected, vec![test_key(b'a')]);
}

#[test]
fn postings_round_trip_through_the_store() {
    // Plan §1.4 step 1: "compute behaviour identities (CodeId) of all tests from
    // the CAS." A postings record is a CAS record keyed by its own content.
    let mut store = MemoryStore::new();
    let mut postings = Postings::new();
    postings.record(test_key(b'a'), &[code(1)]);
    postings.record(test_key(b'b'), &[code(1), code(2)]);
    let key = postings.key();
    store
        .insert(key, Tag::Postings.pack(false), &postings.encode())
        .expect("postings must insert");
    store.commit().expect("commit must succeed");

    // Select::select fetches the postings from the store and selects. The result
    // is sorted by key, so compare against the sorted expected set.
    let affected = store.select(&key, &[code(1)]).expect("select must run");
    let mut expected = vec![test_key(b'a'), test_key(b'b')];
    expected.sort();
    assert_eq!(affected, expected);
}

#[test]
fn select_reports_absent_postings_as_not_found() {
    let mut store = MemoryStore::new();
    store.commit().expect("commit must succeed");
    let bogus = Key::domain("smelt testsel test", &[b"missing"]);
    // A missing postings record is reported, not guessed at.
    assert_eq!(
        store.select(&bogus, &[code(1)]).unwrap_err(),
        Error::NotFound
    );
}

#[test]
fn code_id_round_trips_through_its_bytes() {
    let id = code(7);
    assert_eq!(CodeId::from_bytes(*id.as_bytes()), id);
}
