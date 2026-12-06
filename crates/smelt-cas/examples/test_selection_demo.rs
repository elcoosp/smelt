//! `smelt test` selection demo: record a suite's entered-code identities and
//! select the tests a change reaches.
//!
//! Mirrors §1.4 `smelt test` step 2 and the §4.2 M5 gate. Three tests record the
//! `CodeId`s of the code they entered; one code identity changes; the demo
//! prints the tests that must rerun — exactly those whose entered set intersects
//! the changed set, read from recorded code identities, never guessed.

use std::collections::BTreeMap;

use smelt_cas::{CodeId, Key, MemoryStore, Postings, Select, Store, Tag, select};

/// A behaviour identity for the demo, standing in for a piece of entered code.
fn code(label: &[u8]) -> CodeId {
    let raw = *blake3::hash(label).as_bytes();
    CodeId::from_bytes(raw)
}

/// A test key for the demo.
fn test_key(label: &[u8]) -> Key {
    Key::domain("smelt testsel demo", &[label])
}

fn store_postings(
    store: &mut MemoryStore,
    postings: &Postings,
) -> Result<Key, Box<dyn std::error::Error>> {
    let key = postings.key();
    store.insert(key, Tag::Postings.pack(false), &postings.encode())?;
    Ok(key)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut postings = Postings::new();
    // test_sort enters the compare and swap helpers; test_parse enters compare
    // and lex; test_emit enters lex and codegen.
    postings.record(test_key(b"test_sort"), &[code(b"compare"), code(b"swap")]);
    postings.record(test_key(b"test_parse"), &[code(b"compare"), code(b"lex")]);
    postings.record(test_key(b"test_emit"), &[code(b"lex"), code(b"codegen")]);

    let mut store = MemoryStore::new();
    let postings_key = store_postings(&mut store, &postings)?;
    store.commit()?;

    // `compare` changed → only tests that entered it must rerun.
    let changed = vec![code(b"compare")];
    let affected = store.select(&postings_key, &changed)?;
    let names: BTreeMap<Key, &str> = [
        (test_key(b"test_sort"), "test_sort"),
        (test_key(b"test_parse"), "test_parse"),
        (test_key(b"test_emit"), "test_emit"),
    ]
    .into_iter()
    .collect();
    println!("changed: compare");
    for key in &affected {
        println!("  rerun: {}", names.get(key).copied().unwrap_or("unknown"));
    }
    assert_eq!(
        affected.len(),
        2,
        "test_sort and test_parse entered compare"
    );

    // A code no test entered selects nothing.
    let none = select(&postings, &[code(b"unused")]);
    assert!(none.is_empty(), "a code no test entered selects nothing");
    println!("changed: unused -> no tests rerun");
    Ok(())
}
