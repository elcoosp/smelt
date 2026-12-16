//! W12 backend demo: the §2.4.4 ingot-record seam, without spawning
//! rustc.
//!
//! The real emit — rustc dlopens the plugin, `codegen_crate` lowers the
//! D-04 v1 subset of the live MIR into Forge SSA, the cas `-O0` pipeline
//! emits one compile-keyed ingot per forge-covered body, and the
//! evidence store carries the `Tag::Ingot` records plus the crate's
//! `Tag::IngotIndex` before the §2.4.5 fallback aborts the session — runs
//! in `tests/m2_forge_real.rs` through real worker processes, with the
//! interim encoder-level execution test linking the emitted ingots
//! through the cas image. This demo shows the record seam itself: write
//! a crate's ingot set, read the index back, and the honest absence a
//! fallen-back crate reads as (§2.4.5: no ingots vouch for stock bytes).
//!
//! ```sh
//! cargo run -p smelt-codegen --example forge_ingots_demo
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

use std::fmt::Write as _;

use smelt_cas::{FileStore, IngotBuilder, Key, crate_ingot_index_key};
use smelt_codegen::forge::CrateIngots;
use smelt_codegen::handle::{ingot_at, ingot_index_at, record_ingots_at};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-codegen-forge-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("fallbacks.cas");
    let mut store = FileStore::create(&path)?;

    // §2.4.4 (W12): one ingot per forge-covered body, keyed by the
    // §2.4.2 compile identity; the crate's index is the sorted key set —
    // no item names, no item order (INV-04's discipline).
    let mut builder = IngotBuilder::new(Key::from_bytes([7; 32]));
    builder.symbol(0x5E17);
    builder.code(&[0xB8, 0x11, 0x00, 0x00, 0x00, 0xC3]); // mov eax, 17; ret
    let anchor = builder.finish()?;
    let mut doubled_builder = IngotBuilder::new(Key::from_bytes([8; 32]));
    doubled_builder.symbol(0x5E18);
    doubled_builder.code(&[0xB8, 0x22, 0x00, 0x00, 0x00, 0xC3]);
    let doubled = doubled_builder.finish()?;
    let liba = CrateIngots::new(vec![
        (Key::from_bytes(anchor.header().key), anchor.clone()),
        (Key::from_bytes(doubled.header().key), doubled.clone()),
    ]);
    println!(
        "anchor emits {} code bytes; doubled {}",
        anchor.code().len(),
        doubled.code().len()
    );
    record_ingots_at(&mut store, "liba", &liba)?;
    println!("recorded `liba` under {}", crate_ingot_index_key("liba"));

    // The acceptance's read side: the index names the emitted set and
    // every indexed ingot decodes from the same store (INV-01: the key
    // vouches for its bytes).
    let reopened = FileStore::open(&path)?;
    let index = ingot_index_at(&reopened, "liba")?.expect("the index reads");
    println!("`liba` carries {} ingot record(s)", index.keys().len());
    for key in index.keys() {
        let ingot = ingot_at(&reopened, key)?.expect("the indexed ingot reads");
        let mut prefix = String::new();
        for byte in ingot.header().key.iter().take(8) {
            let _ = write!(prefix, "{byte:02x}");
        }
        println!(
            "  ingot {prefix}…: {} code bytes, {} reloc(s) (the §2.5.3 GOT-trampoline spans)",
            ingot.code().len(),
            ingot.relocs().len()
        );
    }

    // §2.4.5: a crate that fell back emits nothing — the honest absence.
    assert!(ingot_index_at(&reopened, "stub")?.is_none());
    println!("`stub` (the fallen-back crate) carries no ingot index");

    // §2.4.2/§2.4.3 (W13): the tier flag is in the compile key — the same
    // lowered body emits under different keys at the two tiers, so an
    // ingot from one tier is never served as another's.
    let mut tier_body = smelt_cas::Body::new(2);
    let left = tier_body.push(smelt_cas::Inst::const_(0, 3));
    let right = tier_body.push(smelt_cas::Inst::const_(0, 4));
    let sum = tier_body.push(smelt_cas::Inst::add(0, left, right));
    tier_body.push(smelt_cas::Inst::ret(0, sum));
    let compile_id = smelt_cas::CompileId::from_bytes([12; 32]);
    let key_prefix = |ingot: &smelt_cas::Ingot| {
        let mut prefix = String::new();
        for byte in ingot.header().key.iter().take(8) {
            let _ = write!(prefix, "{byte:02x}");
        }
        prefix
    };
    let dev = smelt_cas::emit(
        &tier_body,
        &compile_id,
        smelt_cas::Tier::Dev,
        0x5E17,
        smelt_cas::Target::LinuxX86_64,
        smelt_cas::Panic::Unwind,
        smelt_cas::Producer::new(1),
    )?;
    let release = smelt_cas::emit(
        &tier_body,
        &compile_id,
        smelt_cas::Tier::Release,
        0x5E17,
        smelt_cas::Target::LinuxX86_64,
        smelt_cas::Panic::Unwind,
        smelt_cas::Producer::new(1),
    )?;
    println!(
        "tier flag in the key (§2.4.2): dev {}… vs release {}… — distinct, same body",
        key_prefix(&dev),
        key_prefix(&release)
    );
    assert_ne!(dev.header().key, release.header().key);

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
