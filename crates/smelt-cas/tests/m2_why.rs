//! M2 `smelt why` acceptance tests.
//!
//! These pin the plan's §1.4 `smelt why` spec, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! > "read the record's read-list + key; diff against the prior build's key
//! > group by group (source, deps, env, link, flags); print the group(s) that
//! > changed and the specific input digests. Answers 'why did this rerun' from
//! > recorded reads, never by guessing."
//!
//! and the M2 gate from §4.2: "`smelt why` explains every rerun."
//!
//! A read-list is a CAS record ([`Tag::ReadList`]) holding the input digests a
//! build read, partitioned into the five plan-named groups. [`explain`] diffs
//! two read-lists group by group and reports exactly which groups changed and
//! the specific digests added or removed. [`Why::explain`] fetches both
//! read-lists from a [`Store`] by key, so the answer comes from recorded reads,
//! never from guessing.

use smelt_cas::{Error, Group, GroupDiff, Key, MemoryStore, ReadList, Store, Tag, Why, explain};

/// A throwaway domain-separated digest standing in for a recorded input.
fn digest(label: &[u8]) -> Key {
    Key::domain("smelt why test", &[label])
}

#[test]
fn explain_reports_changed_groups_and_specific_digests() {
    // Plan: "diff against the prior build's key group by group (source, deps,
    // env, link, flags); print the group(s) that changed and the specific input
    // digests."
    let src_a = digest(b"src/a.rs");
    let src_b = digest(b"src/b.rs");
    let src_c = digest(b"src/c.rs");
    let dep_x = digest(b"dep/x");
    let env_debug = digest(b"RUSTC_WRAPPER=gdb");
    let env_profile = digest(b"CARGO_PROFILE=dev");
    let link_linux = digest(b"target=x86_64-linux");
    let flag_o0 = digest(b"-O0");

    let mut prior = ReadList::new();
    prior.push(Group::Source, src_a);
    prior.push(Group::Source, src_b);
    prior.push(Group::Deps, dep_x);
    prior.push(Group::Env, env_debug);
    prior.push(Group::Link, link_linux);
    prior.push(Group::Flags, flag_o0);

    // Current build: src_b is replaced by src_c (Source changes); an env var is
    // added (Env changes); deps, link, and flags are identical.
    let mut current = ReadList::new();
    current.push(Group::Source, src_a);
    current.push(Group::Source, src_c);
    current.push(Group::Deps, dep_x);
    current.push(Group::Env, env_debug);
    current.push(Group::Env, env_profile);
    current.push(Group::Link, link_linux);
    current.push(Group::Flags, flag_o0);

    let report = explain(&prior, &current);
    assert!(!report.is_clean(), "a rerun with changes must not be clean");
    assert_eq!(report.changed(), vec![Group::Source, Group::Env]);

    match report.group(Group::Source) {
        GroupDiff::Changed { added, removed } => {
            assert_eq!(added, &vec![src_c]);
            assert_eq!(removed, &vec![src_b]);
        }
        GroupDiff::Unchanged => panic!("Source must be Changed"),
    }
    match report.group(Group::Env) {
        GroupDiff::Changed { added, removed } => {
            assert_eq!(added, &vec![env_profile]);
            assert_eq!(removed, &Vec::<Key>::new());
        }
        GroupDiff::Unchanged => panic!("Env must be Changed"),
    }
    assert_eq!(report.group(Group::Deps), &GroupDiff::Unchanged);
    assert_eq!(report.group(Group::Link), &GroupDiff::Unchanged);
    assert_eq!(report.group(Group::Flags), &GroupDiff::Unchanged);
}

#[test]
fn a_clean_rerun_reports_no_changes() {
    let mut list = ReadList::new();
    list.push(Group::Source, digest(b"a"));
    list.push(Group::Deps, digest(b"d"));
    list.push(Group::Env, digest(b"e"));

    let report = explain(&list, &list);
    assert!(
        report.is_clean(),
        "identical read-lists must report no changes"
    );
    assert_eq!(report.changed(), Vec::<Group>::new());
}

#[test]
fn read_list_round_trips_through_the_store() {
    // Plan: "read the record's read-list + key" — a read-list is a CAS record
    // keyed by its own content.
    let mut store = MemoryStore::new();
    let mut list = ReadList::new();
    list.push(Group::Source, digest(b"src/a"));
    list.push(Group::Env, digest(b"ENV=1"));
    list.push(Group::Flags, digest(b"-Copt-level=0"));
    let key = list.key();
    store
        .insert(key, Tag::ReadList.pack(false), &list.encode())
        .unwrap();
    store.commit().unwrap();

    let fetched =
        ReadList::decode(&store.get(&key).unwrap().expect("read-list must reopen").1).unwrap();
    assert_eq!(fetched.group(Group::Source), list.group(Group::Source));
    assert_eq!(fetched.group(Group::Flags), list.group(Group::Flags));
    assert_eq!(fetched.key(), key, "the reopened key must be stable");

    // Why::explain fetches both read-lists from the store and diffs them.
    let report = store.explain(&key, &key).unwrap();
    assert!(report.is_clean());
}

#[test]
fn explain_reports_an_absent_read_list_as_not_found() {
    let mut store = MemoryStore::new();
    store.commit().unwrap();
    let bogus = Key::domain("smelt why test", &[b"missing"]);
    // Plan: "Answers 'why did this rerun' from recorded reads, never by
    // guessing." A missing read-list is reported, not guessed at.
    let err = store.explain(&bogus, &bogus).unwrap_err();
    assert_eq!(err, Error::NotFound);
}
