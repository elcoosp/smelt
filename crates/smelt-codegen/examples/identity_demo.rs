//! W10b backend demo: the §2.4.2 compile-identity record seam, without
//! spawning rustc.
//!
//! The real derivation — rustc dlopens the plugin, `codegen_crate` walks
//! the live MIR, one compile key per body owner, the per-crate record
//! written before the §2.4.5 fallback aborts the session — runs in
//! `tests/m2_identity.rs` through real worker processes. This demo shows
//! the record seam itself: write, diff, and the honest absence an
//! unrecorded crate reads as. The `diff` is INV-04's gate in miniature:
//! an unchanged derivation diffs to nothing, a body edit names exactly
//! the changed keys.
//!
//! ```sh
//! cargo run -p smelt-codegen --example identity_demo
//! ```

// The load-bearing `extern crate` block (see `src/lib.rs`): this example
// binary links the plugin's rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_abi;
extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_target;

use smelt_cas::{FileStore, IdentityRecord, Key, crate_identity_key};
use smelt_codegen::handle::{identity_record_at, record_identity_at};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!(
        "smelt-codegen-identity-demo-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("fallbacks.cas");
    let mut store = FileStore::create(&path)?;

    // §2.4.2 (W10b): the per-crate record is the sorted per-item compile
    // key set — no item names, no item order (INV-04).
    let build_a = IdentityRecord::new(vec![
        Key::of(b"compile identity of item one"),
        Key::of(b"compile identity of item two"),
    ]);
    record_identity_at(&mut store, "liba", &build_a)?;
    println!("recorded `liba` under {}", crate_identity_key("liba"));

    // An unchanged derivation diffs to nothing in both directions — the
    // comment/whitespace/rename gate in miniature.
    let unchanged = IdentityRecord::new(build_a.keys().to_vec());
    let (added, removed) = build_a.diff(&unchanged);
    println!(
        "unchanged derivation: +{} keys, -{} keys (INV-04: an edit that compiles nothing)",
        added.len(),
        removed.len()
    );

    // A behaviour edit: exactly the edited item's key changes.
    let build_b = IdentityRecord::new(vec![
        Key::of(b"compile identity of item one"),
        Key::of(b"compile identity of item two, edited"),
    ]);
    let (added, removed) = build_a.diff(&build_b);
    println!(
        "behaviour edit: +{} keys, -{} keys — exactly the edited item's key",
        added.len(),
        removed.len()
    );

    // The driver's evidence read: the recorded crate reads back, an
    // unrecorded one reads as absent.
    let reopened = FileStore::open(&path)?;
    println!(
        "`liba` carries a record: {} ({} keys)",
        identity_record_at(&reopened, "liba")?.is_some(),
        build_a.keys().len()
    );
    println!(
        "`libb` carries a record: {} — an unrecorded crate reads as absent",
        identity_record_at(&reopened, "libb")?.is_some()
    );
    Ok(())
}
