//! W26 demo: the §2.4.2 behaviour-selection record seam, without
//! spawning rustc.
//!
//! The real derivation — rustc dlopens the plugin, `codegen_crate` walks
//! the live MIR, per-body compile-key→`CodeId` bindings plus the
//! `#[test]` items' entered sets, the per-crate record written before the
//! §2.4.5 fallback aborts the session — runs in `tests/m5_selection.rs`
//! through real worker processes and real harness sessions. This demo
//! shows the record seam itself: write, read, and the §1.4 selection
//! answer — the postings intersection a coordinator runs per `smelt
//! test`, answered from recorded identities, never guessed.
//!
//! ```sh
//! cargo run -p smelt-codegen --example selection_demo
//! ```

// The load-bearing `extern crate` block (see `src/lib.rs`): this example
// binary links the plugin's rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_abi;
extern crate rustc_attr_ir;
extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_hir;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_target;

use smelt_cas::{CodeId, FileStore, Key, Postings, SelectionRecord, selection_key};
use smelt_codegen::handle::{record_selection_at, selection_record_at};

fn code(seed: u8) -> CodeId {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    CodeId::from_bytes(raw)
}

fn key(seed: u8) -> Key {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    Key::from_bytes(raw)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!(
        "smelt-codegen-selection-demo-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("fallbacks.cas");
    let mut store = FileStore::create(&path)?;

    // §2.4.2 (W26): the per-crate record binds every body's compile key
    // to its behaviour identity, and every `#[test]` item to the code
    // identities it enters (§1.4 "the entered-code-identity set").
    let leaf = code(17);
    let record = SelectionRecord::new(
        vec![
            (key(1), code(10)),
            (key(2), leaf),
            (key(3), code(12)),
        ],
        vec![
            (
                smelt_cas::test_key("liba", "anchor_test"),
                vec![code(10), leaf],
            ),
            (
                smelt_cas::test_key("libb", "doubled_test"),
                vec![leaf, code(12)],
            ),
        ],
        vec![("liba::anchor".to_owned(), leaf)],
    );
    record_selection_at(&mut store, "liba", &record)?;
    println!("recorded `liba` under {}", selection_key("liba"));

    // A rebuild the leaf's body edited: the compile key diff binds the
    // invalidated code identities — old and new (INV-02: a test recorded
    // against either build's entered set must rerun).
    let previous = SelectionRecord::new(
        vec![(key(1), code(10)), (key(2), code(11)), (key(3), code(12))],
        Vec::new(),
        Vec::new(),
    );
    let changed = record.changed(&previous);
    println!(
        "the leaf edit changed {} code identities (old and new bound, INV-02)",
        changed.len()
    );

    // The §1.4 answer: the reverse index intersects the changed set and
    // names exactly the tests whose entered set reaches the edited code.
    let postings: &Postings = &record.postings();
    let selected = postings.affected(&changed);
    println!(
        "selected {} tests: the direct test and the dependent test rerun; \
         an isolated test would not",
        selected.len()
    );

    // The driver's evidence read: the recorded crate reads back, an
    // unrecorded one reads as absent.
    let reopened = FileStore::open(&path)?;
    let read_back = selection_record_at(&reopened, "liba")?.expect("the record reads back");
    assert_eq!(read_back, record, "the record round-trips");
    assert!(
        selection_record_at(&reopened, "never_recorded")?.is_none(),
        "an unrecorded crate reads as absent"
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
