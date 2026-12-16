//! M1 proc-macro sandbox keying acceptance tests.
//!
//! These pin the plan's §3.1 "proc-macros" spec, quoted verbatim from
//! `docs/ARCHITECTURE.md`:
//!
//! > "Proc-macros run in a sandbox (Wasmtime for pure-Rust; hypervisor
//! >  micro-VM for those linking C). **Every read they perform is recorded
//! >  and becomes part of the result's key.** A crate that loads a
//! >  manifest-reading macro is keyed checkout-local (forge's
//! >  `loads_manifest_reader`).‌ A proc-macro the backend can't build falls
//! >  back to stock rustc."
//!
//! The first test pins the sentence the plan underlines as the contract —
//! the recorded reads fold into the result key — so an env read a macro
//! performed changes the key under which its expansion is stored, and two
//! expansions that read the same inputs reopen under one key (§3.6
//! invariant 1: "a key that misses an input is a bug"). The next tests pin
//! checkout-local keying for manifest-reading macros, the fallback clause,
//! and the §3.7 planted controls that prove the oracle has teeth. The
//! sandbox execution itself (Wasmtime, the micro-VM) is the driver's job;
//! this pins the keying and recording contract the sandbox owes the store.

use smelt_cas::{
    Error, FallbackRecord, Group, Key, MemoryStore, ReadList, SandboxOp, SandboxViolation, Store,
    Tag, Why, drive_sandbox, planted_cross_checkout, planted_missed_read,
    planted_unrecorded_fallback, sandbox_key, sandbox_schedule,
};

/// A digest standing in for a read's content: file bytes or an env value.
fn read(label: &[u8]) -> Key {
    Key::of(label)
}

/// The §3.1 fixture: one manifest-reading proc-macro (`config-ext`), its
/// input token stream, and the reads its sandbox records — one file (the
/// manifest it reads) and one env value it honours.
fn fixture() -> (SandboxOp, ReadList) {
    let (op, served) = sandbox_schedule();
    (op, served)
}

/// The fixture's ledger with the env read flipped to a different value: the
/// macro read a different config this run.
fn flipped_fixture() -> (SandboxOp, ReadList) {
    let (mut op, _served) = fixture();
    op.recorded = ReadList::new();
    op.recorded.push(Group::Source, read(b"Cargo.toml"));
    op.recorded
        .push(Group::Env, read(b"SMELT_EXT_CONFIG=/other.toml"));
    let served = op.recorded.clone();
    (op, served)
}

#[test]
fn every_recorded_read_becomes_part_of_the_result_key() {
    // §3.1: "Every read they perform is recorded and becomes part of the
    // result's key." The same macro over the same input with the same reads
    // must reopen under one key; flipping one served env read must move the
    // key — otherwise a store probe would serve the first expansion for the
    // second run's key (§3.6 invariant 1).
    let (op, served) = fixture();
    let honest = drive_sandbox(&op, &served, None);
    assert_eq!(honest.violations, Vec::new(), "honest run must be clean");
    assert!(
        honest.checkout_local,
        "the fixture macro loads a manifest reader (see sandbox_schedule)"
    );

    // Deterministic: the same reads, re-driven, land on the same key.
    let again = drive_sandbox(&op, &served, None);
    assert_eq!(again.key, honest.key);

    // One served env read changes value; the recorded ledger moves with it,
    // and the result key moves too.
    let (flipped, served_flipped) = flipped_fixture();
    let other = drive_sandbox(&flipped, &served_flipped, None);
    assert_eq!(other.violations, Vec::new());
    assert_ne!(other.key, honest.key, "a recorded read must reach the key");

    // The recorded ledger is a read-list record: same reads, same CAS key,
    // so `smelt why` can diff the two runs' ledgers group by group.
    assert_ne!(other.reads_key, honest.reads_key);
}

#[test]
fn a_manifest_reading_macro_is_keyed_checkout_local() {
    // §3.1: "A crate that loads a manifest-reading macro is keyed
    // checkout-local (forge's loads_manifest_reader)." Two checkouts hold
    // byte-identical macro, input, and reads; a manifest-reading macro must
    // still key differently in each, and an ordinary macro must not.
    let (mut op, served) = fixture();
    op.checkout = read(b"checkout/alice");
    let alice = drive_sandbox(&op, &served, None);
    op.checkout = read(b"checkout/bob");
    let bob = drive_sandbox(&op, &served, None);
    assert!(alice.checkout_local && bob.checkout_local);
    assert_ne!(
        alice.key, bob.key,
        "a manifest-reading macro never shares a key across checkouts"
    );

    // The same macro without a manifest reader keys by content only, so its
    // expansion is reusable across checkouts — the plan keys checkout-local
    // exactly when the macro reads the checkout.
    let (mut plain, served) = fixture();
    plain.loads_manifest_reader = false;
    plain.checkout = read(b"checkout/alice");
    let plain_alice = drive_sandbox(&plain, &served, None);
    plain.checkout = read(b"checkout/bob");
    let plain_bob = drive_sandbox(&plain, &served, None);
    assert!(!plain_alice.checkout_local);
    assert_eq!(plain_alice.key, plain_bob.key);

    // The keying rule is available standalone for callers that hold the
    // pieces and need the key without driving the oracle.
    assert_eq!(
        sandbox_key(&op.macro_dylib, &op.input, &op.recorded, Some(&op.checkout)),
        bob.key
    );
    assert_eq!(
        sandbox_key(&plain.macro_dylib, &plain.input, &plain.recorded, None),
        plain_alice.key
    );
}

#[test]
fn a_read_served_but_not_recorded_is_caught() {
    // §3.7 planted-bug control over §3.6 invariant 1: "A key that misses an
    // input is a bug." The sandbox serves an env read and forgets to record
    // it; the oracle must report MissedRead, never serve the expansion.
    let planted = planted_missed_read();
    assert_eq!(
        planted.violations,
        vec![SandboxViolation::MissedRead],
        "the planted bug must be caught, not served"
    );

    // The honest fixture the plant was built from is clean.
    let (op, served) = fixture();
    let honest = drive_sandbox(&op, &served, None);
    assert_eq!(honest.violations, Vec::new());
}

#[test]
fn a_content_keyed_manifest_reader_is_caught() {
    // §3.1: a macro that loads a manifest reader is "keyed checkout-local".
    // The plant keys it content-only — the expansion of one checkout would
    // be served to another whose manifest differs. The oracle must report
    // CrossCheckout.
    let planted = planted_cross_checkout();
    assert_eq!(
        planted.violations,
        vec![SandboxViolation::CrossCheckout],
        "the planted bug must be caught, not served"
    );
}

#[test]
fn a_failing_proc_macro_falls_back_and_is_recorded() {
    // §3.1: "A proc-macro the backend can't build falls back to stock
    // rustc." The stock re-invocation is recorded by the §2.4.5 machinery —
    // the generation's fallback record must carry the proc-macro's unit, or
    // `smelt why` cannot explain the stock rerun (§2.4.5 "the plugin
    // records it").
    let (mut op, served) = fixture();
    op.backend_failed = true;
    let record = FallbackRecord {
        units: vec![op.unit],
    };
    let report = drive_sandbox(&op, &served, Some(&record));
    assert_eq!(report.violations, Vec::new(), "honest run must be clean");
    let recorded = report
        .fallback
        .as_ref()
        .expect("an honest run carries the stock re-invocation record");
    assert_eq!(recorded.units, vec![op.unit]);

    // The planted control drops the record entirely: caught.
    let planted = planted_unrecorded_fallback();
    assert_eq!(
        planted.violations,
        vec![SandboxViolation::UnrecordedFallback],
        "an unrecorded stock rerun is an unexplained rerun"
    );
}

#[test]
fn the_expansion_is_stored_under_its_result_key() {
    // The expansion bytes live in the CAS under the sandbox key
    // ([`Tag::Sandbox`]) with the recorded ledger beside it under its own
    // read-list key — both re-open byte-identically.
    let (op, served) = fixture();
    let report = drive_sandbox(&op, &served, None);
    let mut store = MemoryStore::new();
    store
        .insert(report.key, Tag::Sandbox.pack(false), b"expanded tokens")
        .unwrap();
    let ledger = report.reads_key;
    store
        .insert(ledger, Tag::ReadList.pack(false), &op.recorded.encode())
        .unwrap();
    store.commit().unwrap();

    let Some((tag, bytes)) = store.get(&report.key).unwrap() else {
        panic!("the expansion must be committed");
    };
    assert_eq!(Tag::unpack(tag).unwrap(), (Tag::Sandbox, false));
    assert_eq!(bytes, b"expanded tokens");
    let Some((tag, bytes)) = store.get(&ledger).unwrap() else {
        panic!("the recorded ledger must be committed");
    };
    assert_eq!(Tag::unpack(tag).unwrap(), (Tag::ReadList, false));
    assert_eq!(ReadList::decode(&bytes).unwrap().len(), op.recorded.len());
}

#[test]
fn the_recorded_ledger_explains_the_rerun() {
    // The ledger is a §1.4 read-list, so the why seam explains a rerun from
    // it: flipping the env read changes the Env group, nothing else.
    let (op, served) = fixture();
    let first = drive_sandbox(&op, &served, None);
    let (flipped, served_flipped) = flipped_fixture();
    let second = drive_sandbox(&flipped, &served_flipped, None);

    let mut store = MemoryStore::new();
    let first_key = first.reads_key;
    let second_key = second.reads_key;
    store
        .insert(first_key, Tag::ReadList.pack(false), &op.recorded.encode())
        .unwrap();
    store
        .insert(
            second_key,
            Tag::ReadList.pack(false),
            &flipped.recorded.encode(),
        )
        .unwrap();
    store.commit().unwrap();
    let why = store.explain(&first_key, &second_key).unwrap();
    assert_eq!(why.changed(), vec![Group::Env]);

    // A ledger that was never committed is absence, never a guess.
    let ghost = Key::of(b"never committed");
    assert_eq!(
        store.explain(&first_key, &ghost).unwrap_err(),
        Error::NotFound
    );
}
