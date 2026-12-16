//! W11 backend demo: the §2.4.5 fallback record edge and the §2.3.4 bridge
//! surface, without spawning rustc.
//!
//! The plugin's real loop — rustc dlopens the dylib, `codegen_crate`
//! records the per-crate reason, the driver re-invokes stock LLVM — runs
//! in `tests/m2_plugin_load.rs` through real worker processes. This demo
//! shows the record seam itself: write, verify, and the honest absence an
//! unrecorded crate reads as (INV-01: an unrecorded fallback is never
//! served).
//!
//! ```sh
//! cargo run -p smelt-codegen --example plugin_demo
//! ```

// The load-bearing `extern crate` block (see `src/lib.rs`): this example
// binary links the plugin's rustc sysroot dylibs through the crate.
#![feature(rustc_private)]

extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_target;

use std::path::PathBuf;

use smelt_cas::{FileStore, plugin_fallback_key};
use smelt_codegen::handle::{fallback_recorded_at, record_fallback_at};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join(format!("smelt-codegen-demo-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("fallbacks.cas");
    let mut store = FileStore::create(&path)?;

    // §2.4.5: "the plugin records the reason" — one per-crate record under
    // its domain key.
    record_fallback_at(&mut store, "liba")?;
    println!("recorded `liba` under {}", plugin_fallback_key("liba"));

    // The driver consults the same key before honoring a re-invocation.
    println!(
        "`liba` recorded: {} — the re-invocation is explained",
        fallback_recorded_at(&store, "liba")
    );
    println!(
        "`libb` recorded: {} — an unrecorded fallback is refused (INV-01)",
        fallback_recorded_at(&store, "libb")
    );

    // A reopen sees the committed record: the reason survives the session.
    let reopened = FileStore::open(&path)?;
    println!(
        "after reopen: `liba` still recorded: {} ({} bytes store)",
        fallback_recorded_at(&reopened, "liba"),
        std::fs::metadata(PathBuf::from(&path))?.len()
    );
    Ok(())
}
