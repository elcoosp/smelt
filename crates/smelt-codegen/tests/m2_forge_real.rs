//! W12 acceptance (`docs/ARCHITECTURE.md` §5, Phase P2):
//!
//! > "**W12 · Forge `-O0` on the real MIR subset → Ingots · L · deps:
//! >  W10b, W11.**
//! >  Deliverables: D-04 subset emitter wired to `codegen_crate`; Ingot
//! >  records (§2.5.6) into CAS; GOT-trampoline spans reserved for
//! >  cross-function calls.
//! >  Acceptance: `cargo test -p smelt-codegen --test m2_forge_real` —
//! >  CORPUS-2's liba functions emit ingots whose code executes correctly
//! >  when linked by the W16 image (interim: encoder-level execution
//! >  test); unsupported item ⇒ whole-crate fallback fires (INV: §2.4.5);
//! >  build-twice byte-identity."
//!
//! The session evidence is the ingot record set: only the loaded plugin's
//! `codegen_crate` writes `Tag::Ingot` records (one per forge-covered body,
//! keyed by the §2.4.2 compile identity), so the per-crate ingot indexes
//! for liba's `anchor` and libb's `doubled` prove the D-04 v1 subset
//! lowered the live MIR and emitted through the cas `-O0` pipeline. The
//! interim encoder-level execution test links the emitted ingots through
//! the cas §2.5 image (`Image::dual_mapped` → `Image::link` writes the
//! §2.5.3 trampoline at the reserved span) and executes them through the
//! GOT — the W16 runtime crate is not built yet, so execution through the
//! cas image core is the honest interim.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this test
// binary links the driver's rustc sysroot dylibs through the dev
// dependency.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{FileStore, Ingot, Key, Store};

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there.
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The `smelt-driver` binary, built on demand: the tests drive the real
/// coordinator edge (INV-07), which spawns real worker processes.
fn driver_binary() -> PathBuf {
    let target = target_dir();
    let driver = target.join("smelt-driver");
    // Always (re)build: cargo is a no-op when fresh, and a stale binary
    // would handshake with an old protocol version.
    let root = target.parent().expect("target has a parent");
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-driver", "--bin", "smelt-driver"])
        .current_dir(root)
        .status()
        .expect("the driver builds");
    assert!(built.success(), "the driver binary builds");
    driver
}

/// The plugin dylib this package built: `crate-type = ["lib", "dylib"]`
/// produces `libsmelt_codegen.so` beside the rlib.
fn plugin_dylib() -> PathBuf {
    target_dir().join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w12-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the copy root creates");
    for entry in std::fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}

/// The dev-tier session flags (§2.4.3's `-O0`): the D-04 v1 subset's
/// arithmetic is the Forge core's unchecked word ops, so overflow-checked
/// MIR (`AddWithOverflow` + `Assert`) is recorded as a fallback reason and
/// grows by explicit sub-orders — the acceptance builds with the checks
/// off so CORPUS-2's integer arithmetic lands inside the subset.
fn dev_tier_flags() -> Vec<String> {
    vec!["-Cdebug-assertions=no".to_owned()]
}

fn build(root: &Path, driver: &Path, plugin: Option<&Path>) -> smelt_driver::BuildReport {
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: plugin.map(Path::to_path_buf),
        flags: dev_tier_flags(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the build succeeds")
}

/// The per-crate ingot index a W12 session wrote, with every indexed
/// ingot decoded from the same evidence store.
fn crate_ingots(store: &FileStore, name: &str) -> Vec<(Key, Ingot)> {
    let (_, bytes) = store
        .get(&smelt_cas::crate_ingot_index_key(name))
        .expect("the evidence store probes")
        .unwrap_or_else(|| panic!("`{name}` carries an ingot index (Forge emitted)"));
    let index = smelt_cas::CrateIngotIndex::decode(&bytes).expect("the ingot index decodes");
    index
        .keys()
        .iter()
        .map(|key| {
            let (tag, bytes) = store
                .get(key)
                .expect("the evidence store probes")
                .unwrap_or_else(|| panic!("an indexed ingot is missing from the store"));
            assert!(
                matches!(
                    smelt_cas::Tag::unpack(tag),
                    Some((smelt_cas::Tag::Ingot, _))
                ),
                "the record at an ingot key is an ingot"
            );
            let ingot = Ingot::from_bytes(&bytes).expect("the ingot decodes");
            assert_eq!(
                ingot.header().key,
                *key.as_bytes(),
                "the ingot's header key matches the key it is stored under (INV-01)"
            );
            (*key, ingot)
        })
        .collect()
}

/// The identity record a W10b session derived for one crate.
fn identity_of(store: &FileStore, name: &str) -> smelt_cas::IdentityRecord {
    let (_, bytes) = store
        .get(&smelt_cas::crate_identity_key(name))
        .expect("the evidence store probes")
        .unwrap_or_else(|| panic!("`{name}` carries an identity record"));
    smelt_cas::IdentityRecord::decode(&bytes).expect("the identity record decodes")
}

/// Every §2.5.6 record in the set is well-formed: the plan's magic, the
/// current version, real machine code in the code section.
fn assert_well_formed(records: &[(Key, Ingot)]) {
    for (key, ingot) in records {
        assert_eq!(
            ingot.header().magic,
            *b"INGT",
            "ingot {key:?} opens with INGT"
        );
        assert_eq!(
            ingot.header().version,
            smelt_cas::VERSION,
            "ingot {key:?} is the current record version"
        );
        assert!(
            !ingot.code().is_empty(),
            "ingot {key:?} carries machine code"
        );
    }
}

/// The interim encoder-level execution test (§5 W12): the cas image core
/// links the emitted ingots (§2.5.6 zero-copy link, §2.5.3 trampoline at
/// the reserved span) and the §2.5.4 GOT release store publishes them.
/// The caller executes 17 * 2 = 34 through its GOT-indirect call; the
/// callee executes 17.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn execute_the_emitted_pair(leaf_records: &[(Key, Ingot)], caller_records: &[(Key, Ingot)]) {
    let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
        .expect("the dual-map W^X image opens on Linux");
    // Link callees before callers (`Image::link` refuses a relocation
    // naming an unbound symbol): a leaf body carries no relocation, a
    // caller's §2.5.3 trampoline names its callee's symbol.
    let mut ordered: Vec<&Ingot> = leaf_records
        .iter()
        .chain(caller_records)
        .map(|(_, ingot)| ingot)
        .collect();
    ordered.sort_by_key(|ingot| usize::from(!ingot.relocs().is_empty()));
    for ingot in &ordered {
        image
            .link(ingot)
            .expect("every emitted ingot links into the image");
    }
    let calling_sites: Vec<&Ingot> = ordered
        .iter()
        .copied()
        .filter(|ingot| !ingot.relocs().is_empty())
        .collect();
    let patched = image
        .entry_handle(calling_sites[0].header().symbol)
        .expect("the caller published through the GOT");
    assert_eq!(patched.call_x86_64(), 34, "doubled() executes 17 * 2");
    let leaf_symbol = calling_sites[0].relocs()[0].target;
    let leaf = image
        .entry_handle(leaf_symbol)
        .expect("the callee published through the GOT");
    assert_eq!(leaf.call_x86_64(), 17, "anchor() executes 17");
}

/// The §5 W12 acceptance: CORPUS-2's functions emit ingots (liba's
/// `anchor` leaf and libb's `doubled`, whose cross-crate call reaches
/// liba through one §2.5.3 relocation), the emitted code executes
/// correctly through the image link, and the crates' evidence joins the
/// fallback the stock artifact-of-record still carries until W16 links
/// ingots.
#[test]
fn liba_functions_emit_ingots_and_the_emitted_code_executes() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );

    let dir = scratch("acceptance");
    copy_fixture_into(&dir);
    let report = build(&dir, &driver, Some(&plugin));

    // The plugin attempt still hands CG to stock rustc for the rlib (the
    // W16 image is the forge link; §1.4's slice reality keeps stock the
    // artifact of record), so both units report rebuilt through the
    // recorded fallback.
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "both units rebuild: {:?}",
        report.units
    );
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    for name in ["liba", "libb"] {
        assert!(
            smelt_codegen::handle::fallback_recorded_at(&evidence, name),
            "`{name}` carries the interim fallback record (§2.4.5)"
        );
    }

    // The W12 evidence: per-crate ingot indexes with one ingot per body,
    // keyed by the compile identity the W10b record carries (INV-01: the
    // key vouches for the bytes).
    let anchor_records = crate_ingots(&evidence, "liba");
    let doubled_records = crate_ingots(&evidence, "libb");
    let anchor_keys = identity_of(&evidence, "liba");
    let doubled_keys = identity_of(&evidence, "libb");
    for (keys, records, name) in [
        (&anchor_keys, &anchor_records, "liba"),
        (&doubled_keys, &doubled_records, "libb"),
    ] {
        assert_eq!(
            records.len(),
            keys.keys().len(),
            "one ingot per identity-derived body owner of `{name}`"
        );
        // W55: the emitted records sit at the RECORD key — the compile key
        // folded with the body's entry symbol — so the pairing is by
        // derivation count and INV-01's own vouch (the crate_ingots
        // helper asserts each header against its store key), plus the
        // distinctness the fold exists to guarantee: two content-twin
        // bodies under one bare compile key could never both own a
        // record.
        let mut record_keys: Vec<Key> = records.iter().map(|(key, _)| *key).collect();
        let before = record_keys.len();
        record_keys.sort_unstable();
        record_keys.dedup();
        assert_eq!(
            record_keys.len(),
            before,
            "every emitted record key of `{name}` is pairwise distinct (the W55 record-key \
             fold keeps content-twin bodies apart)"
        );
        assert!(
            !keys
                .keys()
                .iter()
                .any(|compile_key| record_keys.contains(compile_key)),
            "the record keys of `{name}` do not sit in the bare compile-key space (the \
             W55 fold keeps a cross-crate twin from serving another crate's body)"
        );
    }

    // The §2.5.6 GOT-trampoline spans: libb's `doubled` calls liba's
    // `anchor` through exactly one §2.5.3 relocation, and that
    // relocation's symbol id names exactly one emitted body — the symbol
    // is identical on both sides of the cross-crate call.
    assert_well_formed(&anchor_records);
    assert_well_formed(&doubled_records);
    let all_records = anchor_records.iter().chain(&doubled_records);
    let calling_sites: Vec<&Ingot> = all_records
        .clone()
        .filter(|(_, ingot)| !ingot.relocs().is_empty())
        .map(|(_, ingot)| ingot)
        .collect();
    assert_eq!(
        calling_sites.len(),
        1,
        "exactly one fixture body (`doubled`) carries a cross-function call"
    );
    let callee_symbol = calling_sites[0].relocs()[0].target;
    let called: Vec<&Ingot> = all_records
        .filter(|(_, ingot)| ingot.header().symbol == callee_symbol)
        .map(|(_, ingot)| ingot)
        .collect();
    assert_eq!(
        called.len(),
        1,
        "the call's relocation names exactly one emitted body (`anchor`)"
    );

    // The interim encoder-level execution: the pair executes through the
    // cas image on the plan's x86-64 lane.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    execute_the_emitted_pair(&anchor_records, &doubled_records);
    let _ = std::fs::remove_dir_all(&dir);
}

/// §3.6 invariant 3, over the W12 records: two fresh builds of the same
/// content emit byte-identical ingots under the same compile keys.
#[test]
fn build_twice_emits_byte_identical_ingots() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let first = scratch("identity-first");
    copy_fixture_into(&first);
    build(&first, &driver, Some(&plugin));
    let first_store = FileStore::open(&first.join("target/smelt/fallbacks.cas"))
        .expect("the evidence store opens");
    let first_ingots = crate_ingots(&first_store, "liba");

    let second = scratch("identity-second");
    copy_fixture_into(&second);
    build(&second, &driver, Some(&plugin));
    let second_store = FileStore::open(&second.join("target/smelt/fallbacks.cas"))
        .expect("the evidence store opens");
    let second_ingots = crate_ingots(&second_store, "liba");

    assert_eq!(
        first_ingots, second_ingots,
        "two derivations of the same content emit the same records (INV-03)"
    );
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}

/// The planted unsupported fixture: a crate whose body cannot lower (three
/// arriving arguments — the mini-ABI reserves two call-argument registers)
/// joins the scratch workspace as a third member.
fn plant_unsupported_crate(dir: &Path) {
    std::fs::create_dir_all(dir.join("stub/src")).expect("the stub crate creates");
    std::fs::write(
        dir.join("stub/Cargo.toml"),
        "[package]\nname = \"stub\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("the stub manifest writes");
    std::fs::write(
        dir.join("stub/src/lib.rs"),
        "pub fn triple(a: u64, b: u64, c: u64) -> u64 {\n    a + b + c\n}\n",
    )
    .expect("the stub source writes");
    let members = std::fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    std::fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            "members = [\"liba\", \"libb\"]",
            "members = [\"liba\", \"libb\", \"stub\"]",
        ),
    )
    .expect("the workspace members update");
    let lock = std::fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("{lock}\n[[package]]\nname = \"stub\"\nversion = \"0.1.0\"\n"),
    )
    .expect("the lock updates");
}

/// The §2.4.5 control, planted through the real coordinator: a crate with
/// a body outside the v1 subset falls back the whole crate — no ingots, a
/// recorded reason — while its forge-compatible neighbours still emit, and
/// the build still answers with the stock rlib.
#[test]
fn an_unsupported_item_falls_back_the_whole_crate_and_the_neighbours_emit() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let dir = scratch("control");
    copy_fixture_into(&dir);
    plant_unsupported_crate(&dir);

    let report = build(&dir, &driver, Some(&plugin));
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "every unit answers, stock included: {:?}",
        report.units
    );
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    assert!(
        smelt_codegen::handle::fallback_recorded_at(&evidence, "stub"),
        "the unsupported crate carries its recorded fallback reason (§2.4.5)"
    );
    assert!(
        evidence
            .get(&smelt_cas::crate_ingot_index_key("stub"))
            .expect("the evidence store probes")
            .is_none(),
        "a fallen-back crate emits no ingots (its CG is stock rustc's)"
    );
    for name in ["liba", "libb"] {
        assert!(
            evidence
                .get(&smelt_cas::crate_ingot_index_key(name))
                .expect("the evidence store probes")
                .is_some(),
            "`{name}` is unaffected: one unsupported crate never demotes the workspace"
        );
    }
    assert!(
        dir.join("target/smelt/out/libstub.rlib").is_file(),
        "the stock re-invocation produced stub's rlib"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
