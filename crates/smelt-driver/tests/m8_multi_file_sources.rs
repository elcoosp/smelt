//! W35 acceptance (`docs/ARCHITECTURE.md` §5, Phase P8) — multi-file crate
//! sources + the per-manifest edition, quoted from the plan order:
//!
//! > "Deliverables: ingest each package's full src/ tree (and `[lib] path`
//! >  overrides) into the shared arena under canonical checkout-relative
//! >  names; the VFS serves `mod foo;` / `#[path]` / `include!` resolution
//! >  from the CAS; the unit's Source read-list covers every file; parse
//! >  `edition` from the manifest (2015/2018/2021/2024, default 2015 per
//! >  cargo) and fold it into the unit key and rustc argv.
//! >  Acceptance: a multi-file fixture workspace (mod tree + `#[path]` +
//! >  `include_str!`, mixed editions) builds through real workers; second
//! >  build no-op; editing ONE module rebuilds exactly its crate (INV-04);
//! >  cross-checkout byte identity holds (gate g2 shape); planted control:
//! >  dropping a module file from the read-list is detected as a
//! >  stale-output violation."
//!
//! The real seam is the one W06–W34 landed: `run_build` ingests by content,
//! real worker processes compile through the CAS-backed VFS
//! (`Config.file_loader`), and the generation record keeps the read-lists
//! `smelt why` diffs. The multi-file slice feeds that seam a whole source
//! tree per unit instead of one file — a module resolution (`mod foo;`,
//! `#[path]`, `include_str!`) the VFS cannot answer is a compile failure,
//! never a disk read — and folds the manifest's edition into the unit key
//! and the argv.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_cas::{FileStore, Key, ReadList, Store, Tag};
use smelt_driver::{
    BuildRequest, GenerationRecord, UnitRecord, generation_certificate, generation_certificate_key,
    run_build,
};

/// The fixture: four members, one of everything the order names.
/// `multi` carries the mod tree (`src/util.rs` with a nested
/// `src/util/inner.rs`), a `#[path]` module (`src/extra/aux.rs`), and an
/// `include_str!("data.txt")`; `plain` declares no edition and its source
/// uses `async` as an identifier — 2015-only syntax, so a build proves the
/// cargo default was applied; `consumer` declares edition 2018 and its
/// source uses a `crate::`-relative path — 2018-only syntax; `custom`
/// moves its lib root with `[lib] path = "lib/main.rs"`.
const ROOT_MANIFEST: &str = "\
[workspace]\nmembers = [\"multi\", \"plain\", \"consumer\", \"custom\"]\nresolver = \"2\"\n";

const MULTI_MANIFEST: &str = "\
[package]\nname = \"multi\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const MULTI_LIB: &str = "\
#[path = \"extra/aux.rs\"]
pub mod aux;

pub const DATA: &str = include_str!(\"data.txt\");

pub fn deepened() -> u32 {
    util::double(util::inner::THREE)
}

pub fn auxed() -> u32 {
    aux::AUX
}

pub fn data_bytes() -> usize {
    DATA.len()
}

pub mod util;
";

const MULTI_UTIL: &str = "\
pub mod inner;

pub fn double(value: u32) -> u32 {
    value * 2
}
";

const MULTI_INNER: &str = "pub const THREE: u32 = 3;\n";

const MULTI_AUX: &str = "pub const AUX: u32 = 7;\n";

const MULTI_DATA: &str = "smelt\n";

const PLAIN_MANIFEST: &str = "\
[package]\nname = \"plain\"\nversion = \"0.1.0\"\n";

// `async` is an identifier in edition 2015 and a reserved keyword from
// 2018 on: this file compiles only under the cargo default the slice pins.
const PLAIN_LIB: &str = "\
pub fn old_school() -> i32 {
    let async = 5;
    async
}
";

const CONSUMER_MANIFEST: &str = "\
[package]\nname = \"consumer\"\nversion = \"0.1.0\"\nedition = \"2018\"\n\n\
[dependencies]\nmulti = { path = \"../multi\" }\n";

// `crate::`-relative paths resolve only from edition 2018 on.
const CONSUMER_LIB: &str = "\
pub fn call() -> u32 {
    crate::helper() + multi::deepened()
}

fn helper() -> u32 {
    1
}
";

const CUSTOM_MANIFEST: &str = "\
[package]\nname = \"custom\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[lib]\npath = \"lib/main.rs\"\n";

const CUSTOM_MAIN: &str = "\
pub mod side;

pub fn sided() -> u32 {
    side::SIDE
}
";

const CUSTOM_SIDE: &str = "pub const SIDE: u32 = 11;\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m8-multi-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the fixture into `dir` and resolve its lockfile offline (the
/// members are path-only; the lock never reaches the network).
fn write_fixture(dir: &Path) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let pkg = |name: &str| {
        let dir = dir.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    };
    let multi = pkg("multi");
    fs::create_dir_all(multi.join("src/util")).unwrap();
    fs::create_dir_all(multi.join("src/extra")).unwrap();
    fs::write(multi.join("Cargo.toml"), MULTI_MANIFEST).unwrap();
    fs::write(multi.join("src/lib.rs"), MULTI_LIB).unwrap();
    fs::write(multi.join("src/util.rs"), MULTI_UTIL).unwrap();
    fs::write(multi.join("src/util/inner.rs"), MULTI_INNER).unwrap();
    fs::write(multi.join("src/extra/aux.rs"), MULTI_AUX).unwrap();
    fs::write(multi.join("src/data.txt"), MULTI_DATA).unwrap();
    let plain = pkg("plain");
    fs::create_dir_all(plain.join("src")).unwrap();
    fs::write(plain.join("Cargo.toml"), PLAIN_MANIFEST).unwrap();
    fs::write(plain.join("src/lib.rs"), PLAIN_LIB).unwrap();
    let consumer = pkg("consumer");
    fs::create_dir_all(consumer.join("src")).unwrap();
    fs::write(consumer.join("Cargo.toml"), CONSUMER_MANIFEST).unwrap();
    fs::write(consumer.join("src/lib.rs"), CONSUMER_LIB).unwrap();
    let custom = pkg("custom");
    fs::create_dir_all(custom.join("lib")).unwrap();
    fs::write(custom.join("Cargo.toml"), CUSTOM_MANIFEST).unwrap();
    fs::write(custom.join("lib/main.rs"), CUSTOM_MAIN).unwrap();
    fs::write(custom.join("lib/side.rs"), CUSTOM_SIDE).unwrap();
    let generated = resolve_lock(dir);
    assert!(generated.success(), "the fixture lockfile resolves offline");
}

fn resolve_lock(dir: &Path) -> std::process::ExitStatus {
    std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(dir)
        .status()
        .expect("cargo resolves the fixture lockfile")
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        // The W35 slice pins the SOURCE-resolution behavior, deterministically:
        // the driver runs from a copy with no plugin dylib beside it, so the
        // auto-located `-Zcodegen-backend` attempt (whose real-world coverage
        // is W37+/D-04 growth) never gates this acceptance on whether another
        // test happened to build `libsmelt_codegen.so` first. The compile
        // sessions are the same real worker processes the §2.3.1 pool spawns.
        driver: Some(stock_driver_copy(dir)),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// Copy the cargo-built driver binary beside `dir` (no plugin dylib
/// there) and return its path — the harness's deterministic driver.
fn stock_driver_copy(dir: &Path) -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-multi-stock-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    if !copy.is_file() {
        fs::copy(&exe, &copy).expect("the driver binary copies");
    }
    copy
}

/// Deep-copy a fixture directory (files and subdirectories) — the
/// cross-checkout identity's second checkout.
fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// The unit record for `name` in the latest generation.
fn unit_record(root: &Path, name: &str) -> UnitRecord {
    let certificate = generation_certificate(root)
        .expect("the records store reads")
        .expect("a build committed its certificate");
    let records_path = root.join("target/smelt/records.cas");
    let records = FileStore::open(&records_path).expect("the records store opens");
    let (_, bytes) = records
        .get(&certificate.latest)
        .expect("the record store reads")
        .expect("the latest record is committed");
    let record = GenerationRecord::decode(&bytes).expect("the generation record decodes");
    record
        .units
        .into_iter()
        .find(|unit| unit.name == name)
        .expect("the unit is in the latest generation")
}

/// The acceptance: the mod tree, the `#[path]` module, and the
/// `include_str!` all resolve through the CAS VFS — a green build through
/// real workers is the proof, because rustc's module resolution reads the
/// boxed `FileLoader` and nothing else. The mixed editions compile in one
/// workspace: `plain` (no edition → 2015) uses 2015-only syntax,
/// `consumer` (2018) uses `crate::`-relative paths.
#[test]
fn a_multi_file_workspace_with_mod_tree_path_and_include_builds_through_real_workers() {
    let dir = scratch("build");
    write_fixture(&dir);

    let report = run_build(&request(&dir)).expect("the multi-file workspace builds");
    assert_eq!(report.units.len(), 4, "every member's lib unit scheduled");
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "a fresh build rebuilds every unit"
    );
    for name in ["multi", "plain", "consumer", "custom"] {
        let unit = report
            .units
            .iter()
            .find(|unit| unit.name == name)
            .unwrap_or_else(|| panic!("{name} is scheduled"));
        assert!(unit.rlib.is_file(), "{name}'s rlib landed");
    }

    fs::remove_dir_all(&dir).unwrap();
}

/// The warm path and INV-04's unit granularity: the second build is a
/// no-op, editing ONE module of `multi` rebuilds exactly its crate and
/// its dependent (`consumer`), and leaves the untouched siblings
/// (`plain`, `custom`) served from their records.
#[test]
fn the_second_build_noops_and_editing_one_module_rebuilds_exactly_its_reach() {
    let dir = scratch("edit");
    write_fixture(&dir);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    assert!(first.units.iter().all(|unit| unit.rebuilt));

    let second = run_build(&request(&dir)).expect("the second build succeeds");
    assert!(second.already_built, "the warm build is a no-op");
    assert!(
        second.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilt on the warm path"
    );

    // Edit ONE module file deep in the tree.
    let module = dir.join("multi/src/util/inner.rs");
    let mut source = fs::read_to_string(&module).unwrap();
    source.push_str("pub const FOUR: u32 = 4;\n");
    fs::write(&module, source).unwrap();

    let third = run_build(&request(&dir)).expect("the rebuild after the module edit succeeds");
    let rebuilt = |name: &str| {
        third
            .units
            .iter()
            .find(|unit| unit.name == name)
            .expect("the unit is scheduled")
            .rebuilt
    };
    assert!(rebuilt("multi"), "the edited crate rebuilds");
    assert!(
        rebuilt("consumer"),
        "the dependent rebuilds (its Deps group folds the dependency's rlib key)"
    );
    assert!(!rebuilt("plain"), "the untouched sibling is served warm");
    assert!(
        !rebuilt("custom"),
        "the other untouched sibling is served warm"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// Gate g2's cross-checkout shape over the multi-file slice: two checkouts
/// of the same fixture (different absolute paths) compile byte-identical
/// records — the canonical names (`multi/src/util/inner.rs`, …) are
/// checkout-free, so the VFS surface and the records do not move.
#[test]
fn cross_checkout_byte_identity_holds_for_multi_file_crates() {
    let alpha = scratch("identity-alpha");
    write_fixture(&alpha);
    let beta = scratch("identity-beta");
    copy_tree(&alpha, &beta);

    let _ = run_build(&request(&alpha)).expect("the alpha checkout builds");
    let _ = run_build(&request(&beta)).expect("the beta checkout builds");

    let rmeta = |root: &Path, unit: &str| {
        fs::read(
            root.join("target/smelt/out")
                .join(format!("lib{unit}.rmeta")),
        )
        .expect("the record's metadata reads")
    };
    for unit in ["multi", "custom", "plain", "consumer"] {
        assert_eq!(
            rmeta(&alpha, unit),
            rmeta(&beta, unit),
            "{unit}'s metadata record is byte-identical across checkouts"
        );
    }

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

/// The planted control (§3.7): a record whose read-list dropped a module
/// file's key is the stale-output bug — the unit would answer warm while
/// its module moved. The next build detects it: the recorded reads no
/// longer explain the current inputs, so the reuse gate refuses and the
/// unit rebuilds — the stale record is never served.
#[test]
fn a_record_missing_a_module_read_is_detected_and_rebuilds() {
    let dir = scratch("planted");
    write_fixture(&dir);
    let _ = run_build(&request(&dir)).expect("the first build succeeds");

    // Plant: rebuild the generation record without the nested module's
    // source key, exactly the shape an ingest that forgot the tree would
    // produce, and re-point the certificate at it (the record is
    // content-addressed; the certificate is the fixed 64-byte pointer the
    // build commits under `generation_certificate_key`).
    let module = dir.join("multi/src/util/inner.rs");
    let dropped = Key::of(&fs::read(&module).unwrap());
    let certificate = generation_certificate(&dir)
        .expect("the records store reads")
        .expect("a build committed its certificate");
    let records_path = dir.join("target/smelt/records.cas");
    let mut records = FileStore::open(&records_path).expect("the records store opens");
    let (_, bytes) = records
        .get(&certificate.latest)
        .expect("the record store reads")
        .expect("the latest record is committed");
    let mut record = GenerationRecord::decode(&bytes).expect("the record decodes");
    let prior_reads: Vec<u8> = {
        let unit = record
            .units
            .iter_mut()
            .find(|unit| unit.name == "multi")
            .expect("the multi record is in the generation");
        let current = unit.read_list.clone();
        let mut planted = ReadList::new();
        for group in smelt_cas::Group::ALL {
            for key in current.group(group) {
                if *key != dropped {
                    planted.push(group, *key);
                }
            }
        }
        let encoded = planted.encode();
        unit.read_list = planted;
        encoded
    };
    assert!(
        !prior_reads.is_empty(),
        "the planted record still carries every other read"
    );
    let planted_bytes = record.encode();
    let planted_key = Key::of(&planted_bytes);
    records
        .insert(planted_key, Tag::Manifest.pack(false), &planted_bytes)
        .expect("the planted record stores");
    let planted_certificate: Vec<u8> = planted_key
        .as_bytes()
        .iter()
        .copied()
        .chain(
            certificate
                .prior
                .unwrap_or(Key::from_bytes([0_u8; 32]))
                .as_bytes()
                .iter()
                .copied(),
        )
        .collect();
    records
        .insert(
            generation_certificate_key(&dir),
            Tag::Certificate.pack(false),
            &planted_certificate,
        )
        .expect("the certificate pointer stores");
    records.commit().expect("the planted generation commits");

    // The module moves; the build must detect the dropped read and
    // rebuild — never serve the stale record's answer.
    let mut source = fs::read_to_string(&module).unwrap();
    source.push_str("pub const FIVE: u32 = 5;\n");
    fs::write(&module, source).unwrap();

    let rebuilt =
        run_build(&request(&dir)).expect("the build after the planted read detects the change");
    let multi = rebuilt
        .units
        .iter()
        .find(|unit| unit.name == "multi")
        .expect("the unit is scheduled");
    assert!(
        multi.rebuilt,
        "the record missing the module's read is detected and rebuilds — the stale \
         answer is never served"
    );
    let healed = unit_record(&dir, "multi");
    assert!(
        healed
            .read_list
            .group(smelt_cas::Group::Source)
            .contains(&Key::of(&fs::read(&module).unwrap())),
        "the rebuilt record covers the module again"
    );

    fs::remove_dir_all(&dir).unwrap();
}
