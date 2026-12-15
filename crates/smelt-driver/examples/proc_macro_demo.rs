//! A runnable demo of the §3.1 proc-macro honest host path (W34).
//!
//! §3.1 "proc-macros" of `docs/ARCHITECTURE.md`:
//!
//! > "A proc-macro the backend can't build falls back to stock rustc.
//! >  Every read they perform is recorded and becomes part of the result's
//! >  key."
//!
//! Run:
//!
//! ```sh
//! cargo run -p smelt-driver --example proc_macro_demo
//! ```
//!
//! The demo writes a two-member fixture workspace — a `[lib] proc-macro =
//! true` crate exporting a `Greet` derive, and a consumer lib that derives
//! it — then drives `smelt_driver::run_build` twice. The first build
//! compiles the proc-macro crate to a host dylib through a real worker
//! (stock rustc), keys it by content + the worker's recorded reads via
//! `drive_sandbox`, stores the dylib in the CAS, and passes it to the
//! consumer as `--extern`; the second reuses the cached dylib without
//! re-compiling. A second phase walks the §3.1 checkout-local clause: a
//! manifest-reading macro (`include_str!("../Cargo.toml")` — its recorded
//! read-list carries the manifest) keys its expansion checkout-local, so
//! byte-identical checkouts get distinct keys while the plain macro's
//! expansion stays content-only reusable.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use smelt_driver::{BuildRequest, run_build};

const ROOT_MANIFEST: &str =
    "[workspace]\nmembers = [\"macrocrate\", \"consumer\"]\nresolver = \"2\"\n";
const MACRO_MANIFEST: &str = "\
[package]\nname = \"macrocrate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
[lib]\nname = \"macrocrate\"\nproc-macro = true\n\
[dependencies]\n";
const CONSUMER_MANIFEST: &str = "\
[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
[dependencies]\nmacrocrate = { path = \"../macrocrate\" }\n";
const MACRO_LIB: &str = "\
use proc_macro::TokenStream;\n\
\n\
#[proc_macro_derive(Greet)]\n\
pub fn greet_derive(_input: TokenStream) -> TokenStream {\n\
    \"impl Greet for () { fn greet(&self) -> &'static str { \\\"hi\\\" } }\"\n\
        .parse()\n\
        .unwrap()\n\
}\n";
const CONSUMER_LIB: &str = "\
pub trait Greet {\n\
    fn greet(&self) -> &'static str;\n\
}\n\
\n\
use macrocrate::Greet as GreetDerive;\n\
\n\
#[derive(GreetDerive)]\n\
pub struct Consumer;\n\
\n\
pub fn consumer_greeting() -> &'static str {\n\
    ().greet()\n\
}\n";

/// Write the two-member fixture workspace into `dir` and resolve its
/// lockfile offline.
fn write_workspace(dir: &std::path::Path, macro_lib: &str) {
    let macropkg = dir.join("macrocrate");
    let consumer = dir.join("consumer");
    fs::create_dir_all(macropkg.join("src")).unwrap();
    fs::create_dir_all(consumer.join("src")).unwrap();
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    fs::write(macropkg.join("Cargo.toml"), MACRO_MANIFEST).unwrap();
    fs::write(macropkg.join("src/lib.rs"), macro_lib).unwrap();
    fs::write(consumer.join("Cargo.toml"), CONSUMER_MANIFEST).unwrap();
    fs::write(consumer.join("src/lib.rs"), CONSUMER_LIB).unwrap();
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("cargo resolves the fixture lockfile");
    assert!(status.success(), "the fixture lockfile resolves offline");
}

/// The §3.1 checkout-local phase: a macro whose source reads its own
/// manifest (`include_str!("../Cargo.toml")`) records the manifest read,
/// and the driver's classification keys its expansion checkout-local. The
/// same fixture bytes in a second checkout derive a distinct key; the plain
/// macro keys content-only and shares one key across checkouts.
fn checkout_local_phase(request_for: impl Fn(PathBuf) -> BuildRequest) {
    let manifest_reading = "\
use proc_macro::TokenStream;\n\
\n\
const MANIFEST: &str = include_str!(\"../Cargo.toml\");\n\
\n\
#[proc_macro_derive(Greet)]\n\
pub fn greet_derive(_input: TokenStream) -> TokenStream {\n\
    let lines = MANIFEST.lines().count();\n\
    format!(\"impl Greet for () {{ fn greet(&self) -> &'static str {{ \\\"manifest has {lines} lines\\\" }} }}\")\n\
        .parse()\n\
        .unwrap()\n\
}\n";
    let mut checkout_a = std::env::temp_dir();
    checkout_a.push(format!(
        "smelt-proc-macro-demo-checkout-a-{}",
        std::process::id()
    ));
    let mut checkout_b = std::env::temp_dir();
    checkout_b.push(format!(
        "smelt-proc-macro-demo-checkout-b-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&checkout_a);
    let _ = fs::remove_dir_all(&checkout_b);
    for dir in [&checkout_a, &checkout_b] {
        write_workspace(dir, manifest_reading);
    }
    let build_a = run_build(&request_for(checkout_a.clone())).expect("checkout a builds");
    let build_b = run_build(&request_for(checkout_b.clone())).expect("checkout b builds");
    let pm_a = &build_a.proc_macros[0];
    let pm_b = &build_b.proc_macros[0];
    println!(
        "manifest-reading macro: checkout_local={} (the recorded reads carry the manifest)",
        pm_a.checkout_local
    );
    println!("  checkout a key={}", pm_a.key);
    println!("  checkout b key={}", pm_b.key);
    assert!(
        pm_a.checkout_local,
        "a manifest-reading macro keys checkout-local (§3.1)"
    );
    assert_ne!(
        pm_a.key, pm_b.key,
        "byte-identical checkouts get distinct expansion keys (§3.1 checkout-local)"
    );
    let _ = fs::remove_dir_all(&checkout_a);
    let _ = fs::remove_dir_all(&checkout_b);
}

fn main() {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-proc-macro-demo-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    write_workspace(&dir, MACRO_LIB);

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
                        .and_then(|dir| dir.parent().map(|p| p.join("smelt-driver")))
                })
                .filter(|path| path.is_file())
                .unwrap_or_else(|| PathBuf::from("smelt-driver"))
        },
        PathBuf::from,
    );
    let request_for = |root: PathBuf| BuildRequest {
        root,
        workers: 2,
        driver: Some(driver.clone()),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    };
    let request = request_for(dir.clone());

    let first = run_build(&request).expect("the first build succeeds");
    println!(
        "first build: {} units, {} proc-macros",
        first.units.len(),
        first.proc_macros.len()
    );
    for pm in &first.proc_macros {
        println!(
            "  proc-macro {}: ran={} hit={} (host dylib keyed by content + recorded reads)",
            pm.package, pm.ran, pm.hit
        );
    }

    let second = run_build(&request).expect("the second build succeeds");
    println!(
        "second build: already_built={} (the dylib did not re-compile: sandbox key holds)",
        second.already_built
    );
    for pm in &second.proc_macros {
        println!("  proc-macro {}: ran={}", pm.package, pm.ran);
    }

    checkout_local_phase(request_for);

    let _ = fs::remove_dir_all(&dir);
}
