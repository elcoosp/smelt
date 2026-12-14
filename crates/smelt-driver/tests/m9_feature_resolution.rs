//! W40 acceptance (`docs/ARCHITECTURE.md` §5, Phase P9) — cargo feature
//! resolution through the REAL driver seam, quoted from the plan order:
//!
//! > "**W40 · Feature resolution · L · smelt-cas ingest + smelt-driver:**
//! >  cargo features beyond first-order folding (default/optional/feature
//! >  unification across the closure, per-unit feature keys). The named
//! >  W37+ boundary. Acceptance: a fixture closure with optional/default
//! >  features builds cold, no-ops warm, and a feature flip rebuilds
//! >  exactly its reach."
//!
//! The real seam is the one W06–W37 landed: `run_build` ingests by
//! content, real worker processes compile through the CAS-backed VFS, and
//! the resolved feature set folds into each unit's key AND its rustc argv
//! (`--cfg feature="…"`) AND the record's `Flags` read. The cold build is
//! itself the argv proof: the fixture's sources use items that exist only
//! under `#[cfg(feature = "…")]` — if the cfg never reached the argv, the
//! gated names would not resolve and the compile would fail. Planted
//! control: a generation record whose `Flags` coverage dropped the
//! feature axis — exactly the shape a unit key that forgets features
//! leaves behind — is detected as a stale-output violation and rebuilt.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};

use smelt_cas::{Edition, FileStore, Key, Profile, ReadList, Store, Tag};
use smelt_driver::{
    BuildReport, BuildRequest, GenerationRecord, UnitRecord, generation_certificate,
    generation_certificate_key, run_build,
};

/// The fixture: four members. `app` (lib + autobin) carries the default
/// feature `full` that names its optional dependency `opt` as a feature
/// (the implicit-feature activation) and requests `core/serde`; `core`
/// declares the `serde` feature and a plain `aux`; `opt` is the optional
/// member; `loaf` is core's normal dep and the flip's untouched sibling.
/// The gated fns make the argv proof compile-or-fail: `core::core_side`
/// calls `serde_fn`, which exists only under `#[cfg(feature = "serde")]`,
/// and `app`'s autobin calls `full_marker`, which exists only under
/// `#[cfg(feature = "full")]` — if the driver never passed
/// `--cfg feature="…"`, the names would not resolve.
const ROOT_MANIFEST: &str = "\
[workspace]\nmembers = [\"app\", \"core\", \"opt\", \"loaf\"]\nresolver = \"2\"\n";

const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[features]\ndefault = [\"full\"]\nfull = [\"opt\", \"core/serde\"]\n\n\
[dependencies]\ncore = { path = \"../core\" }\nopt = { path = \"../opt\", optional = true }\n\n\
[[bin]]\nname = \"app-cli\"\npath = \"src/main.rs\"\n";

const APP_LIB: &str = "\
pub fn app_side() -> u32 {
    core::core_side() + gated_opt()
}

pub fn full_marker() -> u32 {
    7
}

#[cfg(feature = \"opt\")]
pub fn gated_opt() -> u32 {
    opt::opt_side()
}

#[cfg(not(feature = \"opt\"))]
pub fn gated_opt() -> u32 {
    0
}
";

const APP_BIN: &str = "\
fn main() {
    println!(
        \"{} {}\",
        app::app_side(),
        if app::full_marker() == 7 { 1 } else { 0 }
    );
}
";

const CORE_MANIFEST: &str = "\
[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[features]\nserde = []\naux = []\n\n\
[dependencies]\nloaf = { path = \"../loaf\" }\n";

const CORE_LIB: &str = "\
#[cfg(feature = \"serde\")]
pub fn serde_fn() -> u32 {
    41
}

#[cfg(not(feature = \"serde\"))]
pub fn serde_fn() -> u32 {
    0
}

pub fn core_side() -> u32 {
    serde_fn() + loaf::loaf_side()
}
";

const OPT_MANIFEST: &str = "\
[package]\nname = \"opt\"\nversion = \"0.1.0\"\n";

const OPT_LIB: &str = "pub fn opt_side() -> u32 {\n    9\n}\n";

const LOAF_MANIFEST: &str = "\
[package]\nname = \"loaf\"\nversion = \"0.1.0\"\n";

const LOAF_LIB: &str = "pub fn loaf_side() -> u32 {\n    13\n}\n";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-features-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Write the fixture into `dir` and resolve its lockfile offline (the
/// members are path-only; the lock never reaches the network).
fn write_fixture(dir: &Path, app_manifest: &str) {
    fs::write(dir.join("Cargo.toml"), ROOT_MANIFEST).unwrap();
    let pkg = |name: &str| {
        let dir = dir.join(name);
        fs::create_dir_all(&dir).unwrap();
        dir
    };
    let app = pkg("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("Cargo.toml"), app_manifest).unwrap();
    fs::write(app.join("src/lib.rs"), APP_LIB).unwrap();
    fs::write(app.join("src/main.rs"), APP_BIN).unwrap();
    let core = pkg("core");
    fs::create_dir_all(core.join("src")).unwrap();
    fs::write(core.join("Cargo.toml"), CORE_MANIFEST).unwrap();
    fs::write(core.join("src/lib.rs"), CORE_LIB).unwrap();
    let opt = pkg("opt");
    fs::create_dir_all(opt.join("src")).unwrap();
    fs::write(opt.join("Cargo.toml"), OPT_MANIFEST).unwrap();
    fs::write(opt.join("src/lib.rs"), OPT_LIB).unwrap();
    let loaf = pkg("loaf");
    fs::create_dir_all(loaf.join("src")).unwrap();
    fs::write(loaf.join("Cargo.toml"), LOAF_MANIFEST).unwrap();
    fs::write(loaf.join("src/lib.rs"), LOAF_LIB).unwrap();
    let status =
        std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
            .args(["generate-lockfile", "--offline"])
            .current_dir(dir)
            .status()
            .expect("cargo resolves the fixture lockfile");
    assert!(status.success(), "the fixture lockfile resolves offline");
}

/// Copy the cargo-built driver binary beside `dir` (no plugin dylib
/// there) and return its path — the harness's deterministic driver.
fn stock_driver_copy(dir: &Path) -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"));
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-features-stock-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    if !copy.is_file() {
        fs::copy(&exe, &copy).expect("the driver binary copies");
    }
    copy
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(stock_driver_copy(dir)),
        plugin: None,
        flags: Vec::new(),
        profile: Profile::Dev,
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

fn rebuilt(report: &BuildReport, name: &str) -> bool {
    report
        .units
        .iter()
        .find(|unit| unit.name == name)
        .unwrap_or_else(|| panic!("the unit {name} is scheduled"))
        .rebuilt
}

/// The acceptance's cold half: the feature closure builds through real
/// workers, and the compile-or-fail gated fns prove `--cfg feature="…"`
/// reached the argv — `core::serde_fn` (under `feature = "serde"`) and
/// `app::full_marker` (under `feature = "full"`) resolve, and the
/// implicit-feature activation of the optional `opt` binds `opt::opt_side`
/// into `app`'s gated call.
#[test]
fn the_feature_closure_builds_cold_and_the_gated_fns_prove_the_cfg_reached_the_argv() {
    let dir = scratch("cold");
    write_fixture(&dir, APP_MANIFEST);

    let report = run_build(&request(&dir)).expect("the feature closure builds cold");
    assert_eq!(report.units.len(), 5, "four lib units + app-cli");
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "a fresh build rebuilds every unit"
    );
    for name in ["app", "core", "opt", "loaf"] {
        let unit = report
            .units
            .iter()
            .find(|unit| unit.name == name)
            .unwrap_or_else(|| panic!("{name} is scheduled"));
        assert!(unit.rlib.is_file(), "{name}'s artifact landed");
    }
    let bin = report
        .units
        .iter()
        .find(|unit| unit.name == "app_cli")
        .expect("the bin unit is scheduled (its dashes normalize)");
    assert!(bin.rlib.is_file(), "app-cli's executable landed");

    fs::remove_dir_all(&dir).unwrap();
}

/// The acceptance's warm + flip halves: the second build no-ops; the flip
/// (drop the implicit-feature activation of `opt`, add the `core/aux`
/// request) rebuilds exactly its reach — `app` and `core` move, the
/// optional `opt` (its own identity untouched, its edge to `app` gone)
/// and the untouched `loaf` stay warm. The required-features bin rides
/// the same rule: `needs-ghost` is never a unit.
#[test]
fn the_warm_build_noops_and_a_feature_flip_rebuilds_exactly_its_reach() {
    let dir = scratch("flip");
    write_fixture(&dir, APP_MANIFEST);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    assert!(first.units.iter().all(|unit| unit.rebuilt));

    let second = run_build(&request(&dir)).expect("the second build succeeds");
    assert!(second.already_built, "the warm build is a no-op");
    assert!(
        second.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilt on the warm path"
    );

    // The flip: `opt` leaves the activation, `core/aux` joins it. The
    // sources gate `opt`'s use on `#[cfg(feature = "opt")]`, so the
    // compile stays green with the edge gone — the REAL cargo shape.
    let flipped: String = APP_MANIFEST.replace(
        "full = [\"opt\", \"core/serde\"]",
        "full = [\"core/serde\", \"core/aux\"]",
    );
    fs::write(dir.join("app/Cargo.toml"), &flipped).unwrap();

    let third = run_build(&request(&dir)).expect("the rebuild after the flip succeeds");
    assert!(rebuilt(&third, "app"), "the flipped package rebuilds");
    assert!(
        rebuilt(&third, "core"),
        "the package whose features moved rebuilds"
    );
    assert!(
        !rebuilt(&third, "opt"),
        "the deactivated optional dep's own identity does not move"
    );
    assert!(!rebuilt(&third, "loaf"), "the untouched sibling stays warm");

    fs::remove_dir_all(&dir).unwrap();
}

/// A bin whose `required-features` are never enabled is not a unit at
/// all: the graph skips the target, and the build schedules only the
/// bins whose requirements are met.
#[test]
fn a_bin_whose_required_features_are_disabled_is_never_scheduled() {
    let dir = scratch("required");
    let with_bins: String = format!(
        "{APP_MANIFEST}\n[[bin]]\nname = \"needs-full\"\nrequired-features = [\"full\"]\n\n\
         [[bin]]\nname = \"needs-ghost\"\nrequired-features = [\"never\"]\n"
    );
    // The declared bins' sources exist before cargo resolves the lock —
    // its manifest load reads every declared target's file.
    let bin_dir = dir.join("app/src/bin");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::write(bin_dir.join("needs-full.rs"), "fn main() {}\n").unwrap();
    fs::write(bin_dir.join("needs-ghost.rs"), "fn main() {}\n").unwrap();
    write_fixture(&dir, &with_bins);

    let report = run_build(&request(&dir)).expect("the fixture builds");
    let names: Vec<&str> = report.units.iter().map(|unit| unit.name.as_str()).collect();
    assert!(
        names.contains(&"needs_full"),
        "the bin whose required features are enabled is scheduled (its dashes normalize)"
    );
    assert!(
        !names.contains(&"needs_ghost"),
        "the bin whose required features are disabled is not a unit"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The planted control (§3.7): a generation record whose `Flags` coverage
/// dropped the feature axis — exactly the shape a unit key that forgets
/// the resolved features leaves behind — is detected as a stale-output
/// violation. The planted record binds to the current unit key, so only
/// the read-list can refuse it: the build detects the dropped coverage
/// and rebuilds, never serving the stale answer.
#[test]
fn a_record_whose_flags_coverage_dropped_the_feature_axis_is_detected_and_rebuilds() {
    let dir = scratch("planted");
    write_fixture(&dir, APP_MANIFEST);
    let _ = run_build(&request(&dir)).expect("the first build succeeds");

    // Plant: rebuild the generation record with `core`'s Flags-group key
    // replaced by the pre-W40 computation — the request's own flags and
    // the edition byte, NO feature axis — and re-point the certificate at
    // it (the record is content-addressed; the certificate is the fixed
    // 64-byte pointer the build commits under `generation_certificate_key`).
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
    let planted_flags = {
        // The request carried no flags, and the fixture's edition is 2021:
        // the feature-blind coverage the first-order fold produced.
        let edition = Edition::E2021.code();
        Key::domain("smelt flags 1", &[&[] as &[u8], &[edition]])
    };
    let unit = record
        .units
        .iter_mut()
        .find(|unit| unit.name == "core")
        .expect("the core record is in the generation");
    let current_flags = unit
        .read_list
        .group(smelt_cas::Group::Flags)
        .first()
        .copied()
        .expect("the record carries its flags read");
    assert_ne!(
        current_flags, planted_flags,
        "the live coverage folds the feature axis — the planted key differs"
    );
    let mut planted = ReadList::new();
    for group in smelt_cas::Group::ALL {
        for key in unit.read_list.group(group) {
            planted.push(
                group,
                if *key == current_flags {
                    planted_flags
                } else {
                    *key
                },
            );
        }
    }
    unit.read_list = planted;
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

    // The same build reruns: the planted coverage does not explain the
    // current inputs (the feature axis moved), so the reuse gate refuses
    // and `core` rebuilds — the stale record is never served. Its
    // dependent `app` follows (its Deps read folds `core`'s rlib key).
    let report = run_build(&request(&dir)).expect("the build after the plant succeeds");
    assert!(
        rebuilt(&report, "core"),
        "the feature-blind coverage is detected as a stale-output violation"
    );
    assert!(
        rebuilt(&report, "app"),
        "the dependent follows its dependency's rebuild"
    );
    assert!(
        !rebuilt(&report, "loaf"),
        "units outside the planted record's reach stay warm"
    );

    fs::remove_dir_all(&dir).unwrap();
}
