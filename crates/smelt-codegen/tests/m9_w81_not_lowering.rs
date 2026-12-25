//! W81 acceptance (`docs/ARCHITECTURE.md` §5, D-04 subset v8 — bitwise
//! NOT):
//!
//! The bitwise NOT on an integer word (`!a`, the MIR `UnOp::Not` the
//! probe pinned, lowered to the core's pure `Op::Not` — the x86-64
//! MOV+NOT form, the `AArch64` MVN word) emits through the REAL plugin at
//! default dev flags and executes value-identical to stock. The bool `!`
//! arrives as the same MIR `Not` but is a 0/1 inversion rather than the
//! word complement, so that neighbour body stays refused and is recorded
//! honestly per body (the W58 mixed tier).

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see the W65 acceptance's note): this test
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

use smelt_cas::{FileStore, Ingot, Key, Store, Tag};

/// The W81 fixture crate: the covered integer bitwise-not body and the
/// still-refused bool not body (the MIR `Not` unary on bool is the 0/1
/// negation, not the word complement).
const NOT_LIB: &str = "\
#[inline(never)]
pub fn invert(a: i64) -> i64 {
    !a
}

#[inline(never)]
pub fn invert_bool(b: bool) -> bool {
    !b
}
";

/// The crate name the fixture plants.
const CRATE: &str = "notw81";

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
    let root = target.parent().expect("target has a parent");
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-driver", "--bin", "smelt-driver"])
        .current_dir(root)
        .status()
        .expect("the driver builds");
    assert!(built.success(), "the driver binary builds");
    driver
}

/// The plugin dylib this package built.
fn plugin_dylib() -> PathBuf {
    target_dir().join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w81-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The two-crate workspace copy with the W81 fixture crate planted beside
/// liba/libb: the same real workspace the W51–W65 acceptance builds.
fn workspace_with(name: &str) -> PathBuf {
    let dir = scratch(name);
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, &dir);
    std::fs::create_dir_all(dir.join(CRATE).join("src")).expect("the fixture crate creates");
    std::fs::write(
        dir.join(CRATE).join("Cargo.toml"),
        format!("[package]\nname = \"{CRATE}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("the manifest writes");
    std::fs::write(dir.join(CRATE).join("src").join("lib.rs"), NOT_LIB)
        .expect("the lib source writes");
    let members = std::fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    std::fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            "members = [\"liba\", \"libb\"]",
            &format!("members = [\"liba\", \"libb\", \"{CRATE}\"]"),
        ),
    )
    .expect("the workspace members update");
    let lock = std::fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("{lock}\n[[package]]\nname = \"{CRATE}\"\nversion = \"0.1.0\"\n"),
    )
    .expect("the lock updates");
    dir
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

/// The DEFAULT dev flags: the checked shapes are ON.
fn build(root: &Path, driver: &Path, plugin: &Path) -> smelt_driver::BuildReport {
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: Some(plugin.to_path_buf()),
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the build succeeds")
}

/// The per-crate ingot index a covered session wrote, decoded from the
/// evidence store.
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
                matches!(smelt_cas::Tag::unpack(tag), Some((Tag::Ingot, _))),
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

/// The stable symbol id of one body owner (`smelt_codegen::forge`
/// `SYMBOL_LABEL` seam).
fn symbol_of(qualified: &str) -> u64 {
    let folded = Key::domain(smelt_codegen::forge::SYMBOL_LABEL, &[qualified.as_bytes()]);
    let raw: [u8; 8] = folded.as_bytes()[..8]
        .try_into()
        .expect("a 32-byte key has an 8-byte prefix");
    u64::from_le_bytes(raw)
}

/// Enter one linked body on the host's ISA.
fn call_words(entry: &smelt_cas::EntryHandle, a: u64, b: u64) -> u64 {
    if cfg!(target_arch = "aarch64") {
        entry.call_aarch64_words(a, b)
    } else {
        entry.call_x86_64_words(a, b)
    }
}

/// The coverage + differential clause: the `!x` body emits an ingot
/// through the REAL plugin, links into the dev image, and is
/// value-identical to stock across the word grid; the bool neighbour has
/// no ingot.
#[test]
fn the_not_leaf_covers_through_the_real_plugin_and_runs_value_identical() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );
    let dir = workspace_with("cover");
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(
        ingots.len(),
        1,
        "the integer not body covers and the bool neighbour does not"
    );
    let invert_symbol = symbol_of(&format!("{CRATE}::invert"));
    assert_eq!(
        ingots[0].1.header().symbol,
        invert_symbol,
        "the indexed ingot is the integer not body"
    );
    let mut image =
        smelt_image::dev_image_for(smelt_image::host_isa()).expect("the dev image maps");
    image
        .link(&ingots[0].1)
        .expect("the emitted ingot links into the image");
    let handle = image
        .entry_handle(invert_symbol)
        .expect("the body published through the GOT");
    let values = [
        0_u64,
        1,
        2,
        7,
        0xFFFF_FFFF_FFFF_FFFF,
        0x8000_0000_0000_0000,
        0x7FFF_FFFF_FFFF_FFFF,
        0x5555_5555_5555_5555,
        0xAAAA_AAAA_AAAA_AAAA,
    ];
    for value in values {
        assert_eq!(
            call_words(&handle, value, 0),
            !value,
            "the forged not is value-identical to stock on {value:#x}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The honest-fallback clause: the bool `!` neighbour stays refused —
/// the mixed-emit record names its symbol and a reason that explains why
/// (the core's `Not` is a word complement), while the covered integer
/// body keeps its ingot.
#[test]
fn the_refused_bool_neighbour_records_an_honest_fallback() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("refused");
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(ingots.len(), 1, "only the integer not body emits an ingot");
    let refused_symbol = symbol_of(&format!("{CRATE}::invert_bool"));
    assert!(
        ingots
            .iter()
            .all(|(_, ingot)| ingot.header().symbol != refused_symbol),
        "no ingot is indexed for the refused bool neighbour"
    );
    let mixed = smelt_codegen::handle::mixed_emit_at(&evidence, CRATE)
        .expect("the mixed-emit record reads")
        .expect("the mixed crate carries its mixed-emit record");
    assert_eq!(mixed.covered(), 1, "one covered body");
    assert_eq!(mixed.refused().len(), 1, "one refused body");
    assert_eq!(
        mixed.refused()[0].symbol,
        refused_symbol,
        "the refused body's symbol is recorded"
    );
    assert!(
        mixed.refused()[0].reason.contains("D-04 v8 subset")
            && mixed.refused()[0].reason.contains("Not"),
        "the refusal reason names the word-complement boundary: {}",
        mixed.refused()[0].reason
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Byte-identity (INV-03): two fresh default-flag builds of the same
/// content emit byte-identical ingots under the same compile keys.
#[test]
fn build_twice_emits_byte_identical_ingots_at_the_not_op() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let first = workspace_with("identity-first");
    build(&first, &driver, &plugin);
    let first_store =
        FileStore::open(&first.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let first_ingots = crate_ingots(&first_store, CRATE);

    let second = workspace_with("identity-second");
    build(&second, &driver, &plugin);
    let second_store =
        FileStore::open(&second.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let second_ingots = crate_ingots(&second_store, CRATE);

    assert_eq!(
        first_ingots, second_ingots,
        "two derivations of the same content emit the same records (INV-03)"
    );
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}
