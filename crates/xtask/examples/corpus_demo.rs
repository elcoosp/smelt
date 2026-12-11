//! §4.3 corpus demo: the W02 generator end to end — the layered DAG, the
//! byte-for-byte key, the disk edge, and the planted control.
//!
//! Mirrors §5 W02's acceptance ("`cargo run -p xtask -- corpus gen --crates
//! 50 --loc 10000 --fanin 3` twice ⇒ identical trees") over a demo-sized
//! spec, so the reproducibility gate is visible in one run:
//!
//! ```sh
//! cargo run -p xtask --example corpus_demo
//! ```

// The load-bearing `extern crate` block every target that links
// `smelt-driver` needs: the driver drives the pinned nightly's
// `rustc_private` libraries, and the linkage must reach every final
// binary the crate graph produces.
#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use xtask::corpus::{CorpusSpec, Package, generate, planted_nondeterminism, tree_key, write};

/// Every file under `dir`, keyed relative to `dir` — the tree as the
/// generator produced it.
fn walk(dir: &Path, root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, Box<dyn std::error::Error>> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(walk(&path, root)?);
        } else {
            files.insert(
                path.strip_prefix(root)?.to_path_buf(),
                std::fs::read(&path)?,
            );
        }
    }
    Ok(files)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let spec = CorpusSpec::new(6, 40, 2, 0x0053_4D45_4C54)?;

    // §4.3: "50 lib crates, layered DAG" — at demo size, the same shape.
    println!("layered DAG (fanin {}):", spec.fanin);
    for package in Package::dag(&spec) {
        println!(
            "  {} (layer {}): deps {:?}",
            package.name, package.layer, package.deps
        );
    }

    // Two generations, one spec, one tree key (INV-03).
    let files = generate(&spec);
    let key = tree_key(&files);
    println!(
        "tree key: {key} ({} files, twice-identical: {})",
        files.len(),
        tree_key(&generate(&spec)) == key
    );

    // The real disk edge: the tree lands and re-hashes to the same key.
    let dir = std::env::temp_dir().join(format!("xtask-corpus-demo-{}", std::process::id()));
    write(&files, &dir)?;
    let walked = walk(&dir, &dir)?;
    println!(
        "written under {} ({} files) — disk key match: {}",
        dir.display(),
        walked.len(),
        tree_key(&walked) == key
    );
    assert_eq!(tree_key(&walked), key, "the disk tree re-hashes to the key");

    // The planted control: HashMap-order assembly breaks the key.
    let planted = tree_key(&planted_nondeterminism(&spec));
    println!(
        "planted key: {planted} — mismatch caught: {}",
        planted != key
    );
    assert_ne!(planted, key, "the tree-hash mismatch test has teeth");
    Ok(())
}
