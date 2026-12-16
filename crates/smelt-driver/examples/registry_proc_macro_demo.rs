//! A runnable demo of the W42 registry proc-macro host path (§5 Phase P9).
//!
//! The W42 plan order:
//!
//! > "**W42 · Registry proc-macro crates · L · smelt-driver:** registry-
//! >  sourced proc-macro crates build as host dylibs through the W34 path
//! >  and join the consumer's --extern. The named W37+ boundary.
//! >  Acceptance: a fixture closure with a registry proc-macro builds; edit
//! >  macro body ⇒ consumer rebuilds; the checkout-local key clause holds."
//!
//! Run:
//!
//! ```sh
//! cargo run -p smelt-driver --example registry_proc_macro_demo
//! ```
//!
//! The demo writes a fixture whose consumer member depends on a
//! REGISTRY-sourced proc-macro crate (`macro-one = "1.0"` — a version-only
//! request, no `path`), and a fixture `CARGO_HOME` carrying the extracted
//! cache tree the W36/W44 resolution walks (`registry/src/index.crates.io…/
//! macro-one-1.0.0/`), with the lock hand-written (the engine parses the
//! lock by content and never runs cargo; a crate that exists only in the
//! fixture cache has no index to resolve from). The first build compiles
//! the registry crate to a host proc-macro dylib through a real worker (the
//! W34 `--crate-type proc-macro` path — stock rustc), keys it by content +
//! the worker's recorded reads, and passes it to the consumer as `--extern`
//! — the consumer's source invokes the macro, so the expansion is a
//! compile-or-fail proof. The second build reuses the cached dylib without
//! re-compiling. Editing the macro body IN the cache tree re-compiles the
//! dylib and rebuilds the consumer. A final phase walks the §3.1
//! checkout-local clause with a manifest-reading registry macro:
//! byte-identical checkouts derive distinct expansion keys, the plain
//! macro's stays content-only.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_driver::{BuildRequest, run_build};

const ROOT_MANIFEST: &str = "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n";
const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
\n\
[dependencies]\n\
macro-one = \"1.0\"\n";
const APP_LIB: &str = "\
pub fn the_macro_value() -> u32 {\n\
    macro_one::value_of!()\n\
}\n";
const MACRO_MANIFEST: &str = "\
[package]\nname = \"macro-one\"\nversion = \"1.0.0\"\nedition = \"2018\"\n\
[lib]\nproc-macro = true\n\
[dependencies]\n";
const MACRO_LIB: &str = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    \"42u32\".parse().unwrap()\n\
}\n";
const LOCK: &str = "\
version = 4\n\
\n\
[[package]]\n\
name = \"app\"\n\
version = \"0.1.0\"\n\
dependencies = [\n\
 \"macro-one\",\n\
]\n\
\n\
[[package]]\n\
name = \"macro-one\"\n\
version = \"1.0.0\"\n\
source = \"registry+https://github.com/rust-lang/crates.io-index\"\n";

/// The fixture's three surfaces: the checkout (workspace root + the `app`
/// member + the hand-written lock) and the fixture `CARGO_HOME` carrying
/// the extracted registry tree. Returns `(checkout, cache_home)`.
fn write_fixture(dir: &Path, macro_lib: &str) -> (PathBuf, PathBuf) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let app = dir.join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("Cargo.toml"), APP_MANIFEST).unwrap();
    fs::write(app.join("src/lib.rs"), APP_LIB).unwrap();
    fs::write(dir.join("Cargo.lock"), LOCK).unwrap();
    let cache_home = dir.join("cargo-home");
    let tree = cache_home.join("registry/src/index.crates.io-1949cf8c6b5b557f/macro-one-1.0.0");
    fs::create_dir_all(tree.join("src")).unwrap();
    fs::write(tree.join("Cargo.toml"), MACRO_MANIFEST).unwrap();
    fs::write(tree.join("src/lib.rs"), macro_lib).unwrap();
    (dir.to_path_buf(), cache_home)
}

/// The in-process build request: the driver binary beside this example, two
/// workers, the stock path (`plugin: None` — the host dylib IS the stock
/// path, §3.1 by construction).
fn request_for(dir: &Path) -> BuildRequest {
    let driver = std::env::var("CARGO_BIN_EXE_smelt-driver").map_or_else(
        |_| {
            // `cargo run --example` does not set `CARGO_BIN_EXE_` (only
            // `cargo test` does), so locate the driver beside this process
            // — the example lands in `target/debug/examples/` while the
            // `smelt-driver` binary lands in `target/debug/`, one parent up.
            std::env::current_exe()
                .ok()
                .and_then(|exe| {
                    exe.parent()
                        .and_then(|examples| examples.parent().map(Path::to_path_buf))
                })
                .map(|parent| parent.join("smelt-driver"))
                .filter(|path| path.is_file())
                .unwrap_or_else(|| PathBuf::from("smelt-driver"))
        },
        PathBuf::from,
    );
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(driver),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// The registry resolution reads `CARGO_HOME` at build time; the demo pins
/// the fixture cache around each `run_build` and restores the previous
/// value. SAFETY: `CARGO_HOME` is process state this demo owns — the demo
/// builds run on this thread, and nothing else in the process reads the
/// variable between the set and the restore.
fn with_cache<F, T>(cache: &Path, body: F) -> T
where
    F: FnOnce() -> T,
{
    let previous = std::env::var_os("CARGO_HOME");
    // SAFETY: see the fn doc — the demo is single-threaded and restores the
    // previous value before returning.
    unsafe { std::env::set_var("CARGO_HOME", cache) };
    let value = body();
    // SAFETY: same ownership as above.
    unsafe {
        match previous {
            Some(home) => std::env::set_var("CARGO_HOME", home),
            None => std::env::remove_var("CARGO_HOME"),
        }
    }
    value
}

fn main() {
    let base = std::env::temp_dir().join(format!("smelt-registry-pm-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let (checkout, cache_home) = write_fixture(&base, MACRO_LIB);

    // The cold build: the registry macro resolves from the fixture cache,
    // compiles to a host dylib through a real worker, and the consumer
    // binds it — the macro expansion is a compile-or-fail proof.
    let cold = with_cache(&cache_home, || run_build(&request_for(&checkout)));
    let cold = cold.expect("the cold build succeeds");
    let macro_row = cold
        .proc_macros
        .first()
        .expect("the registry macro joined the host path");
    println!(
        "cold: package={} version={} ran={} checkout_local={}",
        macro_row.package, macro_row.version, macro_row.ran, macro_row.checkout_local
    );
    assert!(macro_row.ran, "the cold build compiles the registry dylib");
    let consumer = cold
        .units
        .iter()
        .find(|unit| unit.name == "app")
        .expect("the consumer is scheduled");
    assert!(consumer.rebuilt, "the consumer rebuilt against the dylib");

    // The warm build: the sandbox key holds, the dylib serves from the CAS.
    let warm = with_cache(&cache_home, || run_build(&request_for(&checkout)));
    let warm = warm.expect("the warm build succeeds");
    let macro_row = warm
        .proc_macros
        .first()
        .expect("the registry macro row persists");
    println!(
        "warm: ran={} (the cached dylib serves without a spawn)",
        macro_row.ran
    );
    assert!(!macro_row.ran, "the warm build reuses the dylib");
    assert!(
        warm.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilds on the no-op path"
    );

    // The edit half: the macro body moves IN the cache tree — the resolved
    // source content moves, the dylib re-compiles, the consumer rebuilds.
    let edited = MACRO_LIB.replace("\"42u32\"", "\"77u32\"");
    assert_ne!(edited, MACRO_LIB, "the edit moved the literal");
    fs::write(
        cache_home.join("registry/src/index.crates.io-1949cf8c6b5b557f/macro-one-1.0.0/src/lib.rs"),
        edited,
    )
    .unwrap();
    let after_edit = with_cache(&cache_home, || run_build(&request_for(&checkout)));
    let after_edit = after_edit.expect("the build after the edit succeeds");
    let macro_row = after_edit
        .proc_macros
        .first()
        .expect("the registry macro row persists");
    println!(
        "edit: ran={} (the macro body moved, the dylib re-compiled)",
        macro_row.ran
    );
    let consumer = after_edit
        .units
        .iter()
        .find(|unit| unit.name == "app")
        .expect("the consumer is scheduled");
    assert!(consumer.rebuilt, "the consumer rebuilds on the macro edit");

    // The §3.1 checkout-local clause with a manifest-reading registry macro:
    // byte-identical checkouts derive distinct expansion keys.
    let manifest_reading = "\
extern crate proc_macro;\n\
use proc_macro::TokenStream;\n\
\n\
const MANIFEST: &str = include_str!(\"../Cargo.toml\");\n\
\n\
#[proc_macro]\n\
pub fn value_of(_input: TokenStream) -> TokenStream {\n\
    let lines = MANIFEST.lines().count();\n\
    format!(\"{lines}u32\").parse().unwrap()\n\
}\n";
    let checkout_a = base.join("checkout-a");
    let checkout_b = base.join("checkout-b");
    let (checkout_a, cache_a) = write_fixture(&checkout_a, manifest_reading);
    let (checkout_b, cache_b) = write_fixture(&checkout_b, manifest_reading);
    let build_a = with_cache(&cache_a, || run_build(&request_for(&checkout_a)));
    let build_a = build_a.expect("checkout a builds");
    let build_b = with_cache(&cache_b, || run_build(&request_for(&checkout_b)));
    let build_b = build_b.expect("checkout b builds");
    let pm_a = &build_a.proc_macros[0];
    let pm_b = &build_b.proc_macros[0];
    println!(
        "manifest-reading registry macro: checkout_local={} (the recorded reads carry the manifest)",
        pm_a.checkout_local
    );
    println!("  checkout a key={}", pm_a.key);
    println!("  checkout b key={}", pm_b.key);
    assert!(
        pm_a.checkout_local,
        "a manifest-reading registry macro keys checkout-local (§3.1)"
    );
    assert_ne!(
        pm_a.key, pm_b.key,
        "byte-identical checkouts get distinct expansion keys (§3.1 checkout-local)"
    );

    let _ = fs::remove_dir_all(&base);
}
