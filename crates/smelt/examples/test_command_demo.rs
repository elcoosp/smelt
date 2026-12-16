//! `smelt test` command demo: the §5 W27 selection and fork-server
//! execution over a real CORPUS-2 variant.
//!
//! The demo lays out the `two_crate` fixture with a test suite — liba tests
//! its leaf directly, libb tests it through the cross-crate call edge,
//! and one isolated test reaches nothing of the leaf — then drives the
//! real command edge (`smelt::test::run_at`) three times:
//!
//! 1. the first run: no stored verdicts, so every test executes through
//!    the fork-server (resident servers, one forked child per attempt)
//!    and its step-4 record stores;
//! 2. the leaf edit (17 → 42): exactly the two reaching tests rerun and
//!    the isolated test serves its stored verdict;
//! 3. no edit: nothing reruns — every verdict is the stored one.
//!
//! ```sh
//! cargo run -p smelt --example test_command_demo
//! ```

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this example
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt::test;

/// liba anchors one leaf and tests it directly.
const LIBA: &str = "pub fn anchor() -> i32 {\n    17\n}\n\n#[test]\nfn anchor_test() {\n    assert!(anchor() >= 17);\n}\n";
/// libb depends on the leaf through `doubled`, tests it through that call
/// edge, and carries one isolated test that reaches nothing of the leaf.
const LIBB: &str = "pub fn doubled() -> i32 {\n    liba::anchor() * 2\n}\n\n#[test]\nfn doubled_test() {\n    assert!(doubled() >= 34);\n}\n\n#[test]\nfn isolated_test() {\n    assert!(7 >= 7);\n}\n";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-test-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate");
    copy_tree(&fixture, &dir);
    fs::write(dir.join("liba/src/lib.rs"), LIBA)?;
    fs::write(dir.join("libb/src/lib.rs"), LIBB)?;

    println!("=== run 1: every test executes and stores its record ===");
    print!("{}", test::run_at(&dir)?);

    // The behaviour edit: 17 → 42 in liba's leaf body.
    let edited = LIBA.replace("    17\n", "    42\n");
    fs::write(dir.join("liba/src/lib.rs"), edited)?;

    println!("\n=== run 2: the leaf edit reruns exactly the reaching tests ===");
    print!("{}", test::run_at(&dir)?);

    println!("\n=== run 3: no edit — every verdict is the stored one ===");
    print!("{}", test::run_at(&dir)?);

    fs::remove_dir_all(&dir)?;
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the copy root creates");
    for entry in fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}
