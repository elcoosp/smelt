//! Incremental release export demo: `clonefile(prev)` + changed pages.
//!
//! Mirrors §2.5.6's incremental export: build two releases that share most
//! of their body, export the second from the first through the §2.2.4
//! ladder's zero-copy clone rung plus `pwrite` on the changed pages, and
//! show the report — the result is byte-identical to the cold image,
//! verified before it is served (§3.6 invariants 3 and 5). The §3.7 planted
//! control then skips a changed page and is caught as an integrity failure.

use std::fs;
use std::path::PathBuf;

use smelt_cas::{
    Ingot, IngotBuilder, Key, Release, incremental_export, planted_incremental_page_skip,
};

/// The scratch directory the demo exports into.
fn demo_dir() -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("smelt-cas-export-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).expect("demo dir must create");
    path
}

/// A fixture ingot whose bytes vary with `seed`.
fn ingot(seed: u8) -> (Key, Ingot) {
    let mut raw = [0_u8; 32];
    raw[0] = seed;
    let key = Key::domain("smelt release demo", &[&raw]);
    let mut builder = IngotBuilder::new(key);
    let code: Vec<u8> = (0..64).map(|b| seed.wrapping_add(b)).collect();
    builder.code(&code);
    builder.rodata(&raw);
    let built = builder.finish().expect("fixture must build");
    (key, built)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = demo_dir();
    let prev_path = dir.join("app.prev");
    let out_path = dir.join("app.next");

    // Two releases sharing ingots 1–7; the last ingot changes — a small
    // changed fraction, the near-duplicate shape the clone rung exists for.
    let prev = Release::build(&(1..8).map(ingot).collect::<Vec<_>>())?;
    let next = Release::build(&(1..7).map(ingot).chain([ingot(99)]).collect::<Vec<_>>())?;
    fs::write(&prev_path, prev.to_bytes())?;
    println!(
        "prev: {} B, uuid {}; next: {} B, uuid {}",
        prev.to_bytes().len(),
        prev.uuid(),
        next.to_bytes().len(),
        next.uuid()
    );

    let link = incremental_export(&prev_path, &next, &out_path)?;
    let served = fs::read(&out_path)?;
    println!(
        "incremental export: cloned {} B, pwrite'd {} changed pages ({} B), \
         rehashed {} code-signature pages (none on this format)",
        link.prev.metadata()?.len(),
        link.pages_patched,
        link.bytes_patched,
        link.signature_pages_rehashed
    );
    println!(
        "verified byte-identical to the cold image: {}",
        served == next.to_bytes()
    );

    let planted = planted_incremental_page_skip(&prev_path, &next, &dir.join("app.planted"));
    match planted {
        Err(err) => println!("planted page skip caught: {err}"),
        Ok(_) => println!("planted page skip NOT caught — this is a bug"),
    }
    fs::remove_dir_all(&dir).ok();
    Ok(())
}
