//! A runnable demo of the §3.3 `cc` native objects execution half (W33).
//!
//! §3.3 "C/C++ `cc`-crate dependencies" of `docs/ARCHITECTURE.md`:
//!
//! > "Native object compilations are content-addressed in the same CAS
//! >  (kache-style native cache). Objects link into ingots via the linker
//! >  stage; keyed by compiler + flags + source content. Cross-filesystem
//! >  restores copy (no hardlink) for mutable objects."
//!
//! Run:
//!
//! ```sh
//! cargo run -p smelt-driver --example native_demo
//! ```
//!
//! The demo drives `smelt_driver::native::run_shim` directly (the same
//! function the `cc-shim` subcommand runs): a real `cc` compile of a `.c`
//! into a CAS-keyed `.o` on the cold call, then a CAS restore on the warm
//! call (the real `cc` is not re-invoked). The §3.3 cache key covers the
//! compiler identity, the flag list in invocation order, and the source
//! content; an unchanged invocation reuses the cached object.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;

use smelt_driver::native::{ShimExec, run_shim};

const C_SOURCE: &str = "\
#include <stdint.h>\n\
int32_t native_value(void) {\n\
    return 17;\n\
}\n\
";

fn main() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-native-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("src.c"), C_SOURCE).unwrap();

    let arena_path = dir.join("arena.cas");
    let records_path = dir.join("records.cas");
    let object_path = dir.join("src.o");
    let args: Vec<String> = [
        "-c".to_owned(),
        "src.c".to_owned(),
        "-o".to_owned(),
        "src.o".to_owned(),
        "-O2".to_owned(),
        "-fPIC".to_owned(),
    ]
    .to_vec();

    let exec = ShimExec {
        arena_path: &arena_path,
        records_path: &records_path,
        compiler: "cc",
        root: &dir,
    };

    let first = run_shim(&args, &exec).expect("the cold compile succeeds");
    println!(
        "first call: ran={} hit={} (the real cc compiled src.c into a CAS-keyed .o)",
        first.ran, first.hit
    );
    println!("  native_key={} object={}", first.key, first.object);
    assert!(object_path.is_file(), "the object landed");

    // Remove the object so the warm call's restore is observed, not a stale
    // file. The shim restores the cached object from the CAS.
    fs::remove_file(&object_path).unwrap();
    let second = run_shim(&args, &exec).expect("the warm restore succeeds");
    println!(
        "second call: ran={} hit={} (the CAS restored the cached .o, cc was not re-invoked)",
        second.ran, second.hit
    );
    assert!(object_path.is_file(), "the restored object landed");
    assert!(!second.ran, "the warm call did not invoke cc");
    assert!(second.hit, "the warm call served the cached object");

    let _ = fs::remove_dir_all(&dir);
}
