//! W37 acceptance (`docs/ARCHITECTURE.md` §5, Phase P8) — bin targets +
//! the `smelt build` plugin default, quoted from the plan order:
//!
//! > "W37 · Bin targets + `smelt build` plugin default · L · smelt +
//! >  smelt-driver: ingest/compile bin units through the stock path;
//! >  `smelt run` executes the real binary cold; decide and document
//! >  whether `smelt build` loads the plugin by default (build.rs:78
//! >  currently plugin: None — run/test/release do load it)."
//!
//! The maintainer's decision (recorded in `crates/smelt/src/build.rs`'s
//! module doc and the PR body): `smelt build` loads the plugin by default
//! when the dylib is locatable (the same locator `run`/`test` use), with
//! a `--no-plugin` escape and an honest, recorded stock fallback when it
//! is not locatable — never silent.
//!
//! The real seams this file exercises: the built `smelt` binary parses
//! argv and drives the real build lifecycle (`build`, `run`, `test`,
//! `--no-plugin`), the driver's real worker processes compile the bin
//! units through the stock path, and `smelt run` spawns the emitted
//! executable as a real child process — its stdout and exit status are
//! observed, not simulated. The dev-image body-GOT executor remains the
//! lib hot-patch path; bin hot-patch is a named boundary, not faked.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{FileStore, Graph, Key, Lockfile, Manifest, ReadList, Store, Tag, TargetKind};
use smelt_driver::{
    BuildRequest, GenerationRecord, UnitRecord, generation_certificate, generation_certificate_key,
    run_build,
};

/// The fixture: four members, one of everything the order names. `app`
/// carries the `src/main.rs` autobin next to its lib and depends on the
/// lib-only `corelib` (the lib dep + a real bin); `tooled` moves its bin
/// root with an explicit `[[bin]] path` override (a dashed target name —
/// the crate name normalizes); `binned` declares `[[bin]] name` without a
/// path, so the bin root is cargo's `src/bin/<name>.rs` default.
const ROOT_MANIFEST: &str = "\
[workspace]\nmembers = [\"corelib\", \"app\", \"tooled\", \"binned\"]\nresolver = \"2\"\n";

const CORELIB_MANIFEST: &str = "\
[package]\nname = \"corelib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const CORELIB_LIB: &str = "\
pub fn value() -> u32 {
    42
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_corelib_value_is_forty_two() {
        assert_eq!(crate::value(), 42);
    }

    #[test]
    fn the_corelib_value_is_positive() {
        assert!(crate::value() > 0);
    }
}
";

const APP_MANIFEST: &str = "\
[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[dependencies]\ncorelib = { path = \"../corelib\" }\n";

const APP_LIB: &str = "\
pub fn doubled() -> u32 {
    corelib::value() * 2
}
";

const APP_MAIN: &str = "\
fn main() {
    println!(\"app-bin ready: {}\", app::doubled());
    std::process::exit(7);
}
";

const TOOLED_MANIFEST: &str = "\
[package]\nname = \"tooled\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[[bin]]\nname = \"tooled-bin\"\npath = \"tool/main.rs\"\n";

const TOOLED_LIB: &str = "\
pub fn base() -> u32 {
    5
}
";

const TOOLED_MAIN: &str = "\
fn main() {
    println!(\"tooled-bin ready: {}\", tooled::base());
}
";

const BINNED_MANIFEST: &str = "\
[package]\nname = \"binned\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
[[bin]]\nname = \"helper\"\n";

const BINNED_LIB: &str = "\
pub fn tag() -> &'static str {
    \"binned\"
}
";

const BINNED_HELPER: &str = "\
fn main() {
    println!(\"helper-bin ready\");
}
";

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m8-bins-{name}-{}", std::process::id()));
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
    let corelib = pkg("corelib");
    fs::create_dir_all(corelib.join("src")).unwrap();
    fs::write(corelib.join("Cargo.toml"), CORELIB_MANIFEST).unwrap();
    fs::write(corelib.join("src/lib.rs"), CORELIB_LIB).unwrap();
    let app = pkg("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(app.join("Cargo.toml"), APP_MANIFEST).unwrap();
    fs::write(app.join("src/lib.rs"), APP_LIB).unwrap();
    fs::write(app.join("src/main.rs"), APP_MAIN).unwrap();
    let tooled = pkg("tooled");
    fs::create_dir_all(tooled.join("src")).unwrap();
    fs::create_dir_all(tooled.join("tool")).unwrap();
    fs::write(tooled.join("Cargo.toml"), TOOLED_MANIFEST).unwrap();
    fs::write(tooled.join("src/lib.rs"), TOOLED_LIB).unwrap();
    fs::write(tooled.join("tool/main.rs"), TOOLED_MAIN).unwrap();
    let binned = pkg("binned");
    fs::create_dir_all(binned.join("src/bin")).unwrap();
    fs::write(binned.join("Cargo.toml"), BINNED_MANIFEST).unwrap();
    fs::write(binned.join("src/lib.rs"), BINNED_LIB).unwrap();
    fs::write(binned.join("src/bin/helper.rs"), BINNED_HELPER).unwrap();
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
        // The W37 source-resolution rows pin the STOCK path deterministically:
        // the driver runs from a copy with no plugin dylib beside it, so the
        // auto-located `-Zcodegen-backend` attempt never gates this
        // acceptance on whether another test built `libsmelt_codegen.so`
        // first. The plugin default's own acceptance is the CLI rows below,
        // through the real binary's locator.
        driver: Some(stock_driver_copy(dir)),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

/// Copy the cargo-built driver binary beside `dir` (no plugin dylib
/// there) and return its path — the harness's deterministic driver. The
/// driver binary lives beside the `smelt` binary in the workspace target
/// dir (`cargo test --workspace` builds both).
fn stock_driver_copy(dir: &Path) -> PathBuf {
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_smelt"))
        .parent()
        .map(|dir| dir.join("smelt-driver"))
        .expect("the smelt binary names its target dir");
    assert!(
        exe.is_file(),
        "the smelt-driver binary is missing at {} — run the workspace's tests          (cargo test --workspace) so the driver binary is built",
        exe.display()
    );
    let copy = dir.parent().unwrap_or(dir).join(format!(
        "{}-bins-stock-{}",
        exe.file_name().expect("the binary names").to_string_lossy(),
        std::process::id()
    ));
    if !copy.is_file() {
        fs::copy(&exe, &copy).expect("the driver binary copies");
    }
    copy
}

/// Invoke the real `smelt` binary: argv, working directory, the honest
/// stdout/stderr/exit triple.
fn smelt_cli(dir: &Path, args: &[&str]) -> (String, String, std::process::ExitStatus) {
    let output = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("the smelt binary starts");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status,
    )
}

/// The acceptance, part (a) — the first failing test of the cycle, quoting
/// the plan line: bin units ingest and compile through the stock path, the
/// CLI emits real executables, and `smelt run` executes the real binary
/// cold — the child process's stdout and exit status are observed.
#[test]
fn a_workspace_with_a_lib_dep_and_real_bins_builds_through_real_workers_and_the_cli_runs_the_binary_cold()
 {
    let dir = scratch("cli-cold");
    write_fixture(&dir);

    // The real CLI: `smelt build` parses argv and drives the lifecycle.
    let (stdout, stderr, status) = smelt_cli(&dir, &["build"]);
    assert!(status.success(), "smelt build exits 0: {stderr}");
    assert!(
        stdout.contains("units:"),
        "the report names the unit slice: {stdout}"
    );
    // Every bin shape emits a real executable at its out-dir artifact
    // path: the autobin (`app`), the `[[bin]] path` override (the dashed
    // `tooled-bin` compiles as `tooled_bin`), and the
    // `src/bin/<name>.rs` default (`helper`).
    let out = dir.join("target/smelt/out");
    for (name, marker) in [
        ("app", "app-bin ready: 84"),
        ("tooled_bin", "tooled-bin ready: 5"),
        ("helper", "helper-bin ready"),
    ] {
        let exe = out.join(name);
        assert!(
            exe.is_file(),
            "the {name} executable landed at {}",
            exe.display()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&exe).unwrap().permissions().mode();
            assert!(
                mode & 0o111 != 0,
                "the {name} artifact is an executable, not a data file"
            );
        }
        let run = Command::new(&exe).output().expect("the artifact runs");
        assert!(
            String::from_utf8_lossy(&run.stdout).contains(marker),
            "the {name} artifact executes and prints its marker"
        );
    }

    // `smelt run` executes the real binary cold: a spawned child process,
    // its stdout and exit status observed and reported. `app` exits 7 —
    // the report carries the observed status, not a fabricated success.
    let (stdout, stderr, status) = smelt_cli(&dir, &["run"]);
    assert!(status.success(), "smelt run exits 0: {stderr}");
    assert!(
        stdout.contains("app-bin ready: 84"),
        "the child's stdout is observed: {stdout}"
    );
    assert!(
        stdout.contains("tooled-bin ready: 5"),
        "the path-override bin's stdout is observed: {stdout}"
    );
    assert!(
        stdout.contains("helper-bin ready"),
        "the src/bin bin's stdout is observed: {stdout}"
    );
    assert!(
        stdout.contains("exit status: 7"),
        "the child's exit status is observed: {stdout}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The acceptance, part (b) — the warm path and INV-04's unit
/// granularity: the second build is a no-op; editing the autobin's
/// `main.rs` rebuilds exactly the bin unit — its own lib is not in the
/// bin's read-list (the bin source is excluded from the lib's tree), and
/// the untouched siblings stay served from their records.
#[test]
fn the_second_build_noops_and_editing_main_rebuilds_exactly_the_bin_unit() {
    let dir = scratch("edit-main");
    write_fixture(&dir);

    let first = run_build(&request(&dir)).expect("the first build succeeds");
    assert!(first.units.iter().all(|unit| unit.rebuilt));
    let bins = |report: &smelt_driver::BuildReport| -> Vec<(String, bool)> {
        report
            .units
            .iter()
            .filter(|unit| unit.kind == TargetKind::Bin)
            .map(|unit| (unit.name.clone(), unit.rebuilt))
            .collect()
    };
    assert_eq!(bins(&first).len(), 3, "the three bin units scheduled");

    let second = run_build(&request(&dir)).expect("the second build succeeds");
    assert!(second.already_built, "the warm build is a no-op");
    assert!(
        second.units.iter().all(|unit| !unit.rebuilt),
        "nothing rebuilt on the warm path"
    );

    // Edit the autobin's main.rs — the bin's source, not the lib's.
    let main_source = dir.join("app/src/main.rs");
    let mut source = fs::read_to_string(&main_source).unwrap();
    source.push_str("// a main-only edit\n");
    fs::write(&main_source, source).unwrap();

    let third = run_build(&request(&dir)).expect("the rebuild after the main edit succeeds");
    assert!(
        third.units.iter().filter(|unit| unit.rebuilt).count() == 1,
        "exactly one unit rebuilt: {:?}",
        third
            .units
            .iter()
            .filter(|unit| unit.rebuilt)
            .collect::<Vec<_>>()
    );
    let app_bin = third
        .units
        .iter()
        .find(|unit| unit.kind == TargetKind::Bin && unit.package == "app")
        .expect("the app bin unit is scheduled");
    assert!(
        app_bin.rebuilt,
        "editing main.rs rebuilds exactly the bin unit (INV-04)"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The acceptance, part (b) — the bin unit key carries the target kind and
/// the edition: the same package's lib and bin units carry distinct keys
/// (the kind folds in), and moving the manifest's edition moves the bin
/// unit into a new generation (the key folds it) instead of serving the
/// old record.
#[test]
fn the_bin_unit_key_carries_edition_and_target_kind() {
    let dir = scratch("unit-key");
    write_fixture(&dir);

    // The graph model: the bin unit is kind Bin, its key differs from the
    // same package's lib unit, and the key folds the edition.
    let lock_bytes = fs::read(dir.join("Cargo.lock")).unwrap();
    let lock = Lockfile::parse(&lock_bytes).expect("the lock parses");
    // The member manifests only — the root manifest is the workspace
    // table, not a package (the graph ingests the members).
    let manifest_paths = [
        "corelib/Cargo.toml",
        "app/Cargo.toml",
        "tooled/Cargo.toml",
        "binned/Cargo.toml",
    ];
    let manifests: Vec<Manifest> = manifest_paths
        .iter()
        .map(|path| {
            Manifest::parse(&fs::read(dir.join(path)).unwrap()).expect("the manifest parses")
        })
        .collect();
    let manifests = with_discovered_targets(&dir, manifests);
    let graph = Graph::ingest(&lock, &manifests).expect("the graph ingests");
    let app_bin = graph
        .units()
        .iter()
        .find(|unit| unit.package == "app" && unit.kind == TargetKind::Bin)
        .expect("the graph carries the app bin unit");
    let app_lib = graph
        .units()
        .iter()
        .find(|unit| unit.package == "app" && unit.kind == TargetKind::Lib)
        .expect("the graph carries the app lib unit");
    assert_ne!(
        app_bin.key, app_lib.key,
        "the bin unit key carries the target kind: it never collides with the \
         lib unit's key"
    );
    assert_eq!(app_bin.edition, smelt_cas::Edition::E2021);
    // The edition folds: re-ingest with the manifest moved to 2018 and the
    // bin unit's key lands elsewhere.
    let moved = APP_MANIFEST.replace("edition = \"2021\"", "edition = \"2018\"");
    let moved_manifests: Vec<Manifest> = manifest_paths
        .iter()
        .map(|path| {
            let bytes = if *path == "app/Cargo.toml" {
                moved.clone().into_bytes()
            } else {
                fs::read(dir.join(path)).unwrap()
            };
            Manifest::parse(&bytes).expect("the moved manifest parses")
        })
        .collect();
    let moved_manifests = with_discovered_targets(&dir, moved_manifests);
    let moved_graph = Graph::ingest(&lock, &moved_manifests).expect("the moved graph ingests");
    let moved_bin = moved_graph
        .units()
        .iter()
        .find(|unit| unit.package == "app" && unit.kind == TargetKind::Bin)
        .expect("the moved graph carries the app bin unit");
    assert_ne!(
        moved_bin.key, app_bin.key,
        "the bin unit key folds the edition: a moved edition is a new unit"
    );

    // The build level: the edition move forces the bin unit's rebuild.
    let _ = run_build(&request(&dir)).expect("the first build succeeds");
    fs::write(dir.join("app/Cargo.toml"), moved).unwrap();
    let second = run_build(&request(&dir)).expect("the rebuild after the edition move succeeds");
    assert!(
        second
            .units
            .iter()
            .any(|unit| unit.kind == TargetKind::Bin && unit.package == "app" && unit.rebuilt),
        "the edition move rebuilds the bin unit: {:?}",
        second.units
    );
    assert!(
        !second.already_built,
        "a moved edition is a new generation, not a no-op"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// Gate g2's cross-checkout shape over the bin slice: two checkouts of the
/// same fixture (different absolute paths) compile byte-identical records
/// — the canonical source names are checkout-free, so the executables and
/// the metadata records do not move.
#[test]
fn cross_checkout_byte_identity_holds_for_the_bin_slice() {
    let alpha = scratch("identity-alpha");
    write_fixture(&alpha);
    let beta = scratch("identity-beta");
    copy_tree(&alpha, &beta);

    let _ = run_build(&request(&alpha)).expect("the alpha checkout builds");
    let _ = run_build(&request(&beta)).expect("the beta checkout builds");

    let bytes = |root: &Path, name: &str| {
        fs::read(root.join("target/smelt/out").join(name)).expect("the artifact reads")
    };
    // The executables: byte-identical across checkouts.
    for name in ["app", "tooled_bin", "helper"] {
        assert_eq!(
            bytes(&alpha, name),
            bytes(&beta, name),
            "{name}'s executable is byte-identical across checkouts"
        );
    }
    // The lib metadata records beside them (the g2 shape W35 pinned).
    for unit in ["app", "corelib"] {
        let rmeta = |root: &Path| {
            fs::read(
                root.join("target/smelt/out")
                    .join(format!("lib{unit}.rmeta")),
            )
            .expect("the metadata record reads")
        };
        assert_eq!(
            rmeta(&alpha),
            rmeta(&beta),
            "{unit}'s metadata record is byte-identical across checkouts"
        );
    }

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

/// The acceptance, part (c) — the plugin default's end-to-end: `smelt
/// build` (the default) loads the plugin when the dylib is locatable and
/// the plugin's sessions commit the identity/selection records into the
/// records store; `smelt test` immediately after serves its selection from
/// those records (the changed set's current side) and runs the suite
/// through the fork-server; the second test run serves the stored verdicts
/// warm; and the `--no-plugin` escape is honest in the report.
#[test]
fn the_plugin_default_commits_the_selection_records_and_test_serves_them_warm() {
    let dir = scratch("plugin-default");
    write_fixture(&dir);

    // `smelt build`, plugin default: the report records the plugin
    // honestly (attempted, with the dylib named) — never silent.
    let (stdout, stderr, status) = smelt_cli(&dir, &["build"]);
    assert!(status.success(), "smelt build exits 0: {stderr}");
    assert!(
        stdout.contains("plugin: attempted"),
        "the default reports the plugin attempt: {stdout}"
    );

    // The plugin's sessions committed the identity/selection records: the
    // lib crates' selection records live in the records store.
    // The plugin's sessions committed the identity records (W10b) and the
    // selection records (W26) for the lib crates it attempted: the records
    // store holds both per crate. (The build-time selection record carries
    // the compile-key bindings; the #[test] postings join at the harness
    // sessions' own plugin runs — the tests' MIR is cfg(test)-gated out of
    // the plain lib build.)
    let store_path = dir.join("target/smelt/fallbacks.cas");
    let store = FileStore::open(&store_path).expect("the records store opens");
    for crate_name in ["corelib", "app"] {
        store
            .get(&smelt_cas::selection_key(crate_name))
            .expect("the store reads")
            .unwrap_or_else(|| {
                panic!("the build's plugin session committed {crate_name}'s selection record")
            });
        store
            .get(&smelt_cas::crate_identity_key(crate_name))
            .expect("the store reads")
            .unwrap_or_else(|| {
                panic!("the build's plugin session committed {crate_name}'s identity record")
            });
    }

    // `smelt test` immediately after: the changed set's current side IS
    // those records; the suite runs through the fork-server.
    let (stdout, stderr, status) = smelt_cli(&dir, &["test"]);
    assert!(status.success(), "smelt test exits 0: {stderr}");
    assert!(
        stdout.contains("the_corelib_value_is_forty_two ran: pass"),
        "the first run executes the suite: {stdout}"
    );

    // The warm test run: nothing changed, every verdict serves from the
    // store — the selection is served from the records, warm.
    let (stdout, stderr, status) = smelt_cli(&dir, &["test"]);
    assert!(status.success(), "the warm smelt test exits 0: {stderr}");
    assert!(
        stdout.contains("selection: 0 of"),
        "nothing reruns on the warm path: {stdout}"
    );
    assert!(
        stdout.contains("the_corelib_value_is_forty_two stored: pass"),
        "the stored verdict serves: {stdout}"
    );

    // The escape: `--no-plugin` builds the same graph stock and the report
    // records it — never silent.
    let (stdout, stderr, status) = smelt_cli(&dir, &["build", "--no-plugin"]);
    assert!(
        status.success(),
        "smelt build --no-plugin exits 0: {stderr}"
    );
    assert!(
        stdout.contains("plugin: disabled (--no-plugin)"),
        "the escape is recorded: {stdout}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The planted control (§3.7), wrong crate-type: a `[[bin]]` whose source
/// cannot be a binary (it declares no `main`) is detected — the compile
/// refuses with rustc's own diagnostic, never an empty artifact.
#[test]
fn a_bin_source_that_cannot_be_a_binary_is_detected() {
    let dir = scratch("wrong-kind");
    write_fixture(&dir);
    // Plant: point the `tooled` bin at the package's lib root — a source
    // with no `main`. The unit's kind still says Bin; the source's shape
    // disagrees with its declared crate-type.
    fs::write(
        dir.join("tooled/Cargo.toml"),
        TOOLED_MANIFEST.replace("path = \"tool/main.rs\"", "path = \"src/lib.rs\""),
    )
    .unwrap();
    // The lock still resolves (the members' names did not move).
    assert!(resolve_lock(&dir).success(), "the planted lock resolves");

    let message = run_build(&request(&dir))
        .expect_err("the wrong-crate-type bin is detected, not compiled into silence")
        .to_string();
    assert!(
        message.contains("tooled_bin") || message.contains("tooled"),
        "the refusal names the unit: {message}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The planted control (§3.7), stale-output: a generation record whose bin
/// unit's read-list dropped the autobin's `main.rs` key is the stale-output
/// bug — the unit would answer warm while its main moved. The next build
/// detects it: the recorded reads no longer explain the current inputs, so
/// the bin rebuilds — the stale record is never served.
#[test]
fn a_record_missing_the_bin_main_read_is_detected_and_rebuilds() {
    let dir = scratch("planted-bin");
    write_fixture(&dir);
    let _ = run_build(&request(&dir)).expect("the first build succeeds");

    // Plant: rebuild the generation record without the autobin main's
    // source key, exactly the shape an ingest that forgot the bin's
    // primary source would produce, and re-point the certificate at it.
    let main_source = dir.join("app/src/main.rs");
    let dropped = Key::of(&fs::read(&main_source).unwrap());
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
    {
        let unit = record
            .units
            .iter_mut()
            .find(|unit| unit.name == "app" && is_bin_record(unit))
            .expect("the app bin record is in the generation");
        let current = unit.read_list.clone();
        let mut planted = ReadList::new();
        for group in smelt_cas::Group::ALL {
            for key in current.group(group) {
                if *key != dropped {
                    planted.push(group, *key);
                }
            }
        }
        unit.read_list = planted;
    }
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

    // The main moves; the build must detect the dropped read and rebuild
    // the bin — never serve the stale record's answer.
    let mut source = fs::read_to_string(&main_source).unwrap();
    source.push_str("// a post-plant edit\n");
    fs::write(&main_source, source).unwrap();

    let rebuilt =
        run_build(&request(&dir)).expect("the build after the planted read detects the change");
    let app_bin = rebuilt
        .units
        .iter()
        .find(|unit| unit.kind == TargetKind::Bin && unit.package == "app")
        .expect("the unit is scheduled");
    assert!(
        app_bin.rebuilt,
        "the record missing the bin main's read is detected and rebuilds — the \
         stale answer is never served"
    );
    fs::remove_dir_all(&dir).unwrap();
}

/// The test's mirror of the driver's implicit-target discovery (the
/// driver's ingest appends `autolib` + the `src/main.rs` autobin before
/// `Graph::ingest`) — the model row pins the graph the driver actually
/// builds.
fn with_discovered_targets(dir: &Path, mut manifests: Vec<Manifest>) -> Vec<Manifest> {
    for manifest in &mut manifests {
        let package_dir = dir.join(&manifest.package);
        if package_dir.join("src/lib.rs").is_file()
            && !manifest
                .targets
                .iter()
                .any(|spec| spec.kind == TargetKind::Lib)
        {
            manifest
                .targets
                .push(implicit_spec(TargetKind::Lib, &manifest.package, None));
        }
        if package_dir.join("src/main.rs").is_file()
            && !manifest
                .targets
                .iter()
                .any(|spec| spec.kind == TargetKind::Bin && spec.name == manifest.package)
        {
            manifest.targets.push(implicit_spec(
                TargetKind::Bin,
                &manifest.package,
                Some("src/main.rs".to_owned()),
            ));
        }
    }
    manifests
}

/// One implicit cargo target spec (the test's mirror of the driver's
/// discovery): `autolib`/autobin without a manifest byte naming it.
fn implicit_spec(kind: TargetKind, name: &str, path: Option<String>) -> smelt_cas::TargetSpec {
    smelt_cas::TargetSpec {
        kind,
        name: name.to_owned(),
        path,
        proc_macro: false,
        required_features: BTreeSet::new(),
    }
}

/// Whether a generation record's unit is the app bin (the bin units and
/// the lib unit share the package name; the record does not carry the
/// kind, so the output spelling disambiguates: the bin's artifact is the
/// extension-free executable, the lib's is `lib<name>.rlib`).
fn is_bin_record(unit: &UnitRecord) -> bool {
    unit.outputs
        .iter()
        .any(|(path, _)| path.extension().is_none())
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
