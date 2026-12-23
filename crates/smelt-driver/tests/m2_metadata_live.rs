//! W08 acceptance (`docs/ARCHITECTURE.md` §5, Phase P2) — the metadata
//! bridge goes live:
//!
//! > "Deliverables: the §2.3.4 bridge returned from `smelt-codegen`'s
//! >  `metadata_loader()`; `get_rlib_metadata` serves CAS bytes in a real
//! >  session; `deps` read-list group populated.
//! >  Acceptance: `cargo test -p smelt-driver --test m2_metadata_live` —
//! >  a two-crate build with the plugin loaded serves liba's `.rmeta`
//! >  from CAS (zero disk reads asserted by instrumentation), and
//! >  `smelt why libb` shows the `deps` group."
//!
//! The zero-disk-read instrumentation is the bridge's serve journal: only
//! the loaded plugin's bridge writes a serve record, and only when the
//! bytes came out of the shared CAS arena probe — a stock-delegated lookup
//! (the sysroot supply) journals nothing. One serve record for liba's
//! `.rlib` path, carrying the served bytes' content key, is therefore the
//! cross-process proof that the plugin session read liba's metadata from
//! the mapping and never from disk.
//!
//! The `deps` half is the read-list: the coordinator folds the dependency
//! metadata content keys into the unit's `Deps` group, so `smelt why libb`
//! diffs it group by group — an edited liba surfaces as exactly the
//! `deps` group changing, with the old and new metadata keys named. With
//! `workers: 2` the §2.3.6 edge rule overlaps liba's CG re-invocation
//! (the W50 settle) with libb's FE attempt, so the serve reads the
//! mid-flight attempt generation: the journal carries the serve-time
//! evidence, while the record's `deps` group names the SETTLED key — the
//! W43-correctness stable side, pinned by the warm no-op cycle below
//! (INV-04: a mid-flight key in the record would re-explain libb red on
//! every warm cycle).

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{FileStore, Group, Store, Tag, plugin_fallback_key};

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The plugin dylib this workspace built: `crate-type = ["lib", "dylib"]`
/// produces `libsmelt_codegen.so` beside the other targets.
fn plugin_dylib() -> PathBuf {
    let target = target_dir();
    let plugin = target.join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    // Always (re)build: cargo is a no-op when fresh, and a stale dylib
    // would handshake its seams against an older protocol.
    let root = target.parent().expect("target has a parent");
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-codegen"])
        .current_dir(root)
        .status()
        .expect("the plugin builds");
    assert!(built.success(), "the plugin dylib builds");
    plugin
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-driver-w08-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    // A child process resolves its cwd physically (macOS's /var →
    // /private/var), so probe the same spelling it commits under.
    fs::canonicalize(&dir).expect("the scratch dir resolves")
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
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

fn request(dir: &Path, plugin: &Path) -> smelt_driver::BuildRequest {
    smelt_driver::BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"))),
        plugin: Some(plugin.to_path_buf()),
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

fn rlib(dir: &Path, crate_name: &str) -> PathBuf {
    dir.join("target/smelt/out")
        .join(format!("lib{crate_name}.rlib"))
}

fn rmeta(dir: &Path, crate_name: &str) -> PathBuf {
    dir.join("target/smelt/out")
        .join(format!("lib{crate_name}.rmeta"))
}

/// The arena record the coordinator commits for a dependency's metadata:
/// the bridge probes this exact key (the §2.3.4 mapping edge).
fn arena_bytes(dir: &Path, crate_name: &str) -> Vec<u8> {
    let arena = smelt_cas::MappedStore::open(&dir.join("target/smelt/arena.cas"))
        .expect("the shared arena opens");
    let path = rlib(dir, crate_name);
    arena
        .get(&smelt_cas::metadata_key(&path))
        .expect("the arena probes")
        .map(|(_, bytes)| bytes)
        .expect("the metadata record is committed")
}

/// The serve journal's entry for one dependency path: the key the bridge
/// served, or `None` when that path was never served from the arena. The
/// journal record is the 32 served-key bytes the plugin's bridge wrote
/// under `metadata_serve_key` (the same frame `handle::record_metadata_serve`
/// inserts).
fn served_key(dir: &Path, path: &Path) -> Option<smelt_cas::Key> {
    let fallbacks = FileStore::open(&dir.join("target/smelt/fallbacks.cas"))
        .expect("the plugin evidence store opens");
    let (_, bytes) = fallbacks
        .get(&smelt_cas::metadata_serve_key(path))
        .expect("the journal probes")?;
    let raw: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .expect("a journal entry is a 32-byte key");
    Some(smelt_cas::Key::from_bytes(raw))
}

/// The §5 W08 acceptance, verbatim: with the plugin loaded, liba's
/// `.rmeta` is served from the CAS arena inside the real plugin session
/// (the serve journal is the zero-disk-read instrumentation), and
/// `smelt why libb` shows the `deps` group.
#[test]
fn the_plugin_session_serves_libas_rmeta_from_the_arena_and_why_shows_deps() {
    let plugin = plugin_dylib();
    let dir = scratch("acceptance");
    copy_fixture_into(&dir);

    let report = smelt_driver::run_build(&request(&dir, &plugin)).expect("the build succeeds");
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "both units rebuild through the fallback path: {:?}",
        report.units
    );

    // The plugin really loaded: only its `codegen_crate` writes fallback
    // records (the W11 evidence, reused as this test's load proof).
    let fallbacks = FileStore::open(&dir.join("target/smelt/fallbacks.cas"))
        .expect("the fallback records store opens");
    for name in ["liba", "libb"] {
        assert!(
            fallbacks
                .get(&plugin_fallback_key(name))
                .expect("the store probes")
                .is_some(),
            "`{name}` carries a recorded fallback (the dylib was dlopen'd)"
        );
    }

    // The coordinator committed both units' metadata into the shared
    // arena, byte-for-byte the files `--emit=link,metadata` produced.
    for name in ["liba", "libb"] {
        let on_disk = fs::read(rmeta(&dir, name)).expect("the rmeta file exists");
        assert_eq!(
            arena_bytes(&dir, name),
            on_disk,
            "`{name}`'s committed metadata is the emitted `.rmeta`"
        );
    }

    // The zero-disk-read instrumentation: the bridge's serve journal has
    // liba's entry — the loaded plugin served liba's metadata from the
    // arena — and no libb entry, because nothing probed libb's own path.
    // The W50 settle: the serve may read the mid-flight attempt
    // generation (the §2.3.6 overlap), so the journal carries the
    // serve-time evidence while the committed record settles on the CG
    // pair (asserted above against the on-disk file).
    let _served = served_key(&dir, &rlib(&dir, "liba"))
        .expect("liba's metadata was served from the CAS arena");
    assert!(
        served_key(&dir, &rlib(&dir, "libb")).is_none(),
        "libb's own metadata was never probed through the loader"
    );

    // `smelt why libb`, first build: every group is fresh, the `deps`
    // group among them — with the SETTLED metadata key named (the
    // W43-correctness stable side: what the artifact's compile consumed,
    // never the mid-flight copy).
    let why = smelt_driver::run_why(&dir).expect("the generation record reads");
    let libb = why
        .units
        .iter()
        .find(|unit| unit.name == "libb")
        .expect("libb is in the generation");
    let added = match libb.report.group(Group::Deps) {
        smelt_cas::GroupDiff::Changed { added, .. } => added.clone(),
        smelt_cas::GroupDiff::Unchanged => panic!("a first build's deps group cannot be empty"),
    };
    assert!(
        added.contains(&smelt_cas::Key::of(&arena_bytes(&dir, "liba"))),
        "the settled metadata key is in libb's deps group: {added:?}"
    );

    // The warm cycle: nothing changed, nothing rebuilds — the record's
    // deps group names the settled key, so the explain is clean (INV-04;
    // the W50 settlement reconciliation this build's overlap exercises).
    let warm = smelt_driver::run_build(&request(&dir, &plugin)).expect("the warm build");
    assert!(
        warm.units.iter().all(|unit| !unit.rebuilt),
        "the warm cycle compiles nothing: {:?}",
        warm.units
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The `deps` group is the diff, not decoration: edit liba's body, rebuild,
/// and `smelt why libb` reports exactly the `deps` group — the old and the
/// new metadata keys named (§1.4: "Answers from recorded reads, never
/// guessing").
#[test]
fn an_edited_liba_surfaces_in_whys_deps_group_alone() {
    let plugin = plugin_dylib();
    let dir = scratch("why");
    copy_fixture_into(&dir);
    smelt_driver::run_build(&request(&dir, &plugin)).expect("the first build succeeds");

    let old_metadata = arena_bytes(&dir, "liba");
    fs::write(
        dir.join("liba/src/lib.rs"),
        "pub fn anchor() -> i32 { 41 }\n",
    )
    .expect("liba's source edits");
    let report = smelt_driver::run_build(&request(&dir, &plugin)).expect("the second build");
    let libb = report
        .units
        .iter()
        .find(|unit| unit.name == "libb")
        .expect("libb is scheduled");
    assert!(
        libb.rebuilt,
        "libb rebuilds: its dependency's bytes changed"
    );

    let new_metadata = arena_bytes(&dir, "liba");
    assert_ne!(
        old_metadata, new_metadata,
        "liba's committed metadata changed with its body"
    );

    let why = smelt_driver::run_why(&dir).expect("the generation record reads");
    let libb = why
        .units
        .iter()
        .find(|unit| unit.name == "libb")
        .expect("libb is in the generation");
    let (added, removed) = match libb.report.group(Group::Deps) {
        smelt_cas::GroupDiff::Changed { added, removed } => (added.clone(), removed.clone()),
        smelt_cas::GroupDiff::Unchanged => panic!("the deps group must change after the edit"),
    };
    assert!(
        added.contains(&smelt_cas::Key::of(&new_metadata)),
        "the new metadata key is named: {added:?}"
    );
    assert!(
        removed.contains(&smelt_cas::Key::of(&old_metadata)),
        "the replaced metadata key is named: {removed:?}"
    );
    assert_eq!(
        libb.report
            .changed()
            .into_iter()
            .map(smelt_cas::Group::code)
            .collect::<Vec<_>>(),
        vec![Group::Deps.code()],
        "the deps group alone explains libb's rerun: {:?}",
        libb.report.changed()
    );

    // And the no-op path survives the folded keys: one more build with no
    // edit answers from the stored reads, byte-identical inputs.
    let report = smelt_driver::run_build(&request(&dir, &plugin)).expect("the third build");
    assert!(
        report.already_built,
        "the stored reads still explain the inputs"
    );

    fs::remove_dir_all(&dir).unwrap();
}

/// The store's `Tag::Metadata` records are what the bridge probes; this
/// pins the key domain both sides of the seam derive (coordinator commit,
/// plugin serve) so they can never drift apart.
#[test]
fn the_metadata_key_domain_is_path_stable() {
    let path = PathBuf::from("/tmp/whatever/target/smelt/out/libliba.rlib");
    let first = smelt_cas::metadata_key(&path);
    let second = smelt_cas::metadata_key(&path);
    assert_eq!(first, second, "the same path resolves the same record key");
    assert_ne!(
        first,
        smelt_cas::metadata_key(&PathBuf::from("/tmp/other/libliba.rlib")),
        "a different path never aliases the record"
    );
    // The tag the coordinator packs is the one the format reserves for
    // front-end metadata bytes (§2.2 format.rs).
    let packed = Tag::Metadata.pack(false);
    assert_eq!(Tag::unpack(packed), Some((Tag::Metadata, false)));
}
