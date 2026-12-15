//! W44 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — registry
//! closure materialization, quoted from the plan order:
//!
//! > "W44 · Registry closure materialization · L · smelt-driver + xtask —
//! >  populate the closure's EXACT locked versions through the real fetch
//! >  edge (the rg ruling's aho-corasick 1.1.3-vs-1.1.5 refusal is the
//! >  evidence; never a neighbor guess). This unblocks CORPUS-RG (the G6
//! >  launch corpus)."
//!
//! The real seam: `xtask corpus rg` runs the fetch at command level —
//! `cargo fetch --locked` over the materialized corpus's own lockfile, so
//! cargo's own edge (the sparse index, the `.crate` downloads, the
//! extraction into `$CARGO_HOME/registry/src`) lands the lock's EXACT
//! pinned versions in the cache the driver resolves against
//! (`decide_registry_source`). This file never fetches (the §4.3
//! local-only posture: the fetch is command-level, never in `cargo
//! test`): when the cache lacks the pinned version the tests report the
//! honest not-run with the reason — they never fabricate a cache entry
//! and never serve a neighbor version.
//!
//! The fixture pins the very row the W39-era CORPUS-RG ruling refused:
//! `aho-corasick 1.1.3` (the cache then carried only the neighboring
//! 1.1.5). After the command-level fetch the exact row is present, and
//! the closure builds cold through real workers, no-ops warm, and the
//! planted control shows the teeth still bite: a lock pinning the
//! neighboring 1.1.999 refuses naming both versions.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_driver::build_script::registry_cache_sources;
use smelt_driver::{BuildRequest, run_build};

/// The exact rows the rg closure's fetch populates (ripgrep's own lock
/// pins these; the fixture pins them exactly so the offline resolution
/// cannot wander to a version the cache does not extract).
const PINNED: &[(&str, &str)] = &[("aho-corasick", "1.1.3"), ("memchr", "2.7.4")];

const ROOT_MANIFEST: &str = "\
[workspace]\nmembers = [\"reglib\"]\nresolver = \"2\"\n";

const REGLIB_MANIFEST: &str = "\
[package]\nname = \"reglib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\naho-corasick = \"=1.1.3\"\nmemchr = \"=2.7.4\"\n";

const REGLIB_LIB: &str = "\
pub fn needs_both(haystack: &str) -> bool {
    let matcher = aho_corasick::AhoCorasick::new([\"needle\"]).expect(\"the matcher builds\");
    matcher.is_match(haystack) && memchr::memchr(b'n', haystack.as_bytes()).is_some()
}
";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "smelt-m9-materialize-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The cache guard: the EXACT pinned trees the command-level fetch
/// populates. `None` means the cache does not carry the closure — the
/// caller reports the honest not-run (the fetch is command-level; this
/// file never reaches the network).
fn cache_lacks_pinned() -> Option<String> {
    for (name, version) in PINNED {
        let sources = registry_cache_sources(name).expect("the cache walk answers");
        if !sources.iter().any(|tree| tree.version == *version) {
            return Some(format!(
                "not-run: the local cargo registry cache carries no {name} {version} — \
                 the exact rows land at command level via `xtask corpus rg` (cargo \
                 fetch --locked over the materialized CORPUS-RG); this test never \
                 reaches the network"
            ));
        }
    }
    None
}

fn write_fixture(dir: &Path) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let pkg = dir.join("reglib");
    fs::create_dir_all(pkg.join("src")).unwrap();
    fs::write(pkg.join("Cargo.toml"), REGLIB_MANIFEST).unwrap();
    fs::write(pkg.join("src/lib.rs"), REGLIB_LIB).unwrap();
    let generated =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(dir)
            .status()
            .expect("cargo resolves the fixture lockfile");
    assert!(generated.success(), "the fixture lockfile resolves offline");
}

/// The lock row `name` pins, read back from the fixture's lockfile.
fn lock_pin(dir: &Path, name: &str) -> String {
    let lock = fs::read_to_string(dir.join("Cargo.lock")).unwrap();
    let mut row = false;
    for line in lock.lines() {
        if line == "[[package]]" {
            row = false;
        }
        if line.trim() == format!("name = \"{name}\"") {
            row = true;
        }
        if row && let Some(version) = line.trim().strip_prefix("version = \"") {
            return version.trim_end_matches('"').to_owned();
        }
    }
    panic!("the lock carries no {name} row");
}

/// Rewrite the `name` row of `dir`'s lockfile to pin `pinned` — a version
/// the local cache does not carry (the same repin shape
/// `m8_registry_closure.rs` plants).
fn repin(dir: &Path, name: &str, pinned: &str) {
    let lock_path = dir.join("Cargo.lock");
    let lock = fs::read_to_string(&lock_path).unwrap();
    let repinned_line = format!("version = \"{pinned}\"\n");
    let mut out = String::new();
    let mut in_row = false;
    let mut repinned = false;
    for line in lock.lines() {
        if line == "[[package]]" {
            in_row = false;
        }
        if line.trim() == format!("name = \"{name}\"") {
            in_row = true;
        }
        if in_row && line.trim_start().starts_with("version =") {
            out.push_str(&repinned_line);
            repinned = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    assert!(repinned, "the lock carries a {name} row to repin");
    fs::write(&lock_path, out).unwrap();
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        // The stock path: a driver copy with no plugin dylib beside it —
        // the closure builds through the stock sessions (the W36 slice's
        // shape; the auto-located plugin attempt is W37+ territory).
        driver: Some(stock_driver_copy(dir)),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// Copy the cargo-built driver binary beside `dir` (no plugin dylib
/// there) and return its path — the harness's stock-path driver.
fn stock_driver_copy(dir: &Path) -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-stock-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    if !copy.is_file() {
        fs::copy(&exe, &copy).expect("the driver binary copies");
    }
    copy
}

/// The W44 acceptance: the fetch edge's EXACT rows build cold and no-op
/// warm through the real driver — the closure the rg ruling refused when
/// the cache carried only the neighbor. The fetch itself is
/// command-level; a cache without the pinned rows reports not-run.
#[test]
fn the_fetched_exact_versions_build_cold_and_noop_warm() {
    if let Some(reason) = cache_lacks_pinned() {
        eprintln!("{reason}");
        return;
    }
    let dir = scratch("cold-warm");
    write_fixture(&dir);
    for (name, version) in PINNED {
        assert_eq!(
            lock_pin(&dir, name),
            *version,
            "the fixture lock pins {name} {version} exactly"
        );
    }

    let cold = run_build(&request(&dir)).expect("the cold closure build succeeds");
    assert!(!cold.already_built, "the cold build rebuilds");
    assert!(
        cold.units.iter().all(|unit| unit.rebuilt),
        "every unit builds cold: {:?}",
        cold.units
    );
    let names: Vec<&str> = cold.units.iter().map(|unit| unit.name.as_str()).collect();
    assert!(
        names.contains(&"aho_corasick"),
        "the external row compiles as its own unit: {names:?}"
    );
    assert!(names.contains(&"reglib"), "the member compiles: {names:?}");

    let warm = run_build(&request(&dir)).expect("the warm build answers");
    assert!(warm.already_built, "the warm build is a no-op");
    assert!(
        warm.units.iter().all(|unit| !unit.rebuilt),
        "the warm cycle rebuilds nothing"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// The planted control: a lock pinning the NEIGHBORING version is
/// refused, naming the pinned row and the cache's exact tree — the
/// never-guess rule the W36 machinery promises, pinned against the very
/// row the rg ruling refused.
#[test]
fn a_neighbor_version_refuses_naming_both() {
    if let Some(reason) = cache_lacks_pinned() {
        eprintln!("{reason}");
        return;
    }
    let dir = scratch("neighbor");
    write_fixture(&dir);
    repin(&dir, "aho-corasick", "1.1.999");
    let Err(error) = run_build(&request(&dir)) else {
        panic!("the neighbor pin must refuse")
    };
    let message = error.to_string();
    assert!(
        message.contains("1.1.999"),
        "the refusal names the pinned neighbor: {message}"
    );
    assert!(
        message.contains("1.1.3"),
        "the refusal names the cache's exact tree: {message}"
    );
    let _ = fs::remove_dir_all(&dir);
}
