//! W91 acceptance: the plugin's `-O2` pipeline runs W88's `fold_consts`.
//!
//! The release tier's pass pipeline runs the plan's six passes in
//! [`smelt_cas::Pass::ORDER`]: `fold_consts` sits after `mem2reg`, before
//! `cse`. A covered leaf whose arithmetic is constant only after the
//! plugin's own inline pass folds to its constant — the release ingot
//! drops the spliced calls and executes the folded value — while a
//! shift by the word width stays unfolded (the W88 refusal), and two
//! release derivations emit byte-identical ingots (INV-03).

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

/// The W91 fold fixture: the leaf's operands arrive through calls the
/// plugin's inline pass splices, so the `^` is constant only after
/// inlining (`5 ^ 3 == 6`).
const FOLD_LIB: &str = "\
#[inline(never)]
pub fn seed() -> i64 {
    5
}

#[inline(never)]
pub fn bit() -> i64 {
    3
}

pub fn folded() -> i64 {
    seed() ^ bit()
}
";

/// The refusal fixture: `wide` shifts by 64 after the plugin inlines its
/// operands — W88 refuses to fold a shift at or past the word width —
/// while `narrow` shifts by 3 and folds.
const SHIFT_LIB: &str = "\
#[inline(never)]
pub fn seed() -> u64 {
    1
}

#[inline(never)]
pub fn three() -> u64 {
    3
}

#[inline(never)]
pub fn sixty_four() -> u64 {
    64
}

pub fn narrow() -> u64 {
    seed() << three()
}

pub fn wide() -> u64 {
    seed() << sixty_four()
}
";

/// The crate names the fixtures plant.
const FOLD_CRATE: &str = "foldw91";
const SHIFT_CRATE: &str = "shiftw91";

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
    dir.push(format!("smelt-codegen-w91-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The two-crate workspace copy with the W91 fixture crate planted beside
/// liba/libb.
fn workspace_with(name: &str, crate_name: &str, lib: &str) -> PathBuf {
    let dir = scratch(name);
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, &dir);
    std::fs::create_dir_all(dir.join(crate_name).join("src")).expect("the fixture crate creates");
    std::fs::write(
        dir.join(crate_name).join("Cargo.toml"),
        format!("[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("the manifest writes");
    std::fs::write(dir.join(crate_name).join("src").join("lib.rs"), lib)
        .expect("the lib source writes");
    let members = std::fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    std::fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            "members = [\"liba\", \"libb\"]",
            &format!("members = [\"liba\", \"libb\", \"{crate_name}\"]"),
        ),
    )
    .expect("the workspace members update");
    let lock = std::fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("{lock}\n[[package]]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\n"),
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

/// The dev tier's flags (no pipeline).
fn build_dev(root: &Path, driver: &Path, plugin: &Path) -> smelt_driver::BuildReport {
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: Some(plugin.to_path_buf()),
        flags: vec!["-Cdebug-assertions=no".to_owned()],
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    })
    .expect("the build succeeds")
}

/// The release tier: the plan's `-O2` pass pipeline runs over the lowered
/// SSA.
fn build_release(root: &Path, driver: &Path, plugin: &Path) -> smelt_driver::BuildReport {
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: Some(plugin.to_path_buf()),
        flags: vec![
            "-Cdebug-assertions=no".to_owned(),
            "-Copt-level=2".to_owned(),
        ],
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

/// One indexed ingot by its body's qualified def path.
fn ingot_of<'a>(ingots: &'a [(Key, Ingot)], qualified: &str) -> &'a Ingot {
    let symbol = symbol_of(qualified);
    &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == symbol)
        .unwrap_or_else(|| panic!("`{qualified}` carries an ingot"))
        .1
}

/// Whether the emitted machine code still carries a variable word shift:
/// the `AArch64` LSLV/LSRV words or the x86-64 `SHL`/`SHR r64, CL` form.
fn contains_variable_shift(code: &[u8]) -> bool {
    if cfg!(target_arch = "aarch64") {
        code.as_chunks::<4>().0.iter().any(|chunk| {
            let word = u32::from_le_bytes(*chunk);
            word & 0xFFE0_FC00 == 0x9AC0_2000 || word & 0xFFE0_FC00 == 0x9AC0_2400
        })
    } else {
        code.windows(3).any(|window| {
            matches!(window, [rex, 0xD3, rm] if (*rex == 0x48 || *rex == 0x49)
                && ((*rm & 0xF8) == 0xE0 || (*rm & 0xF8) == 0xE8))
        })
    }
}

/// Enter one linked body on the host's ISA.
fn call_words(entry: &smelt_cas::EntryHandle, a: u64, b: u64) -> u64 {
    if cfg!(target_arch = "aarch64") {
        entry.call_aarch64_words(a, b)
    } else {
        entry.call_x86_64_words(a, b)
    }
}

/// The folded-constant clause: `folded`'s operands arrive by call in the
/// lowered MIR; the plugin's inline pass splices them and `fold_consts`
/// folds `5 ^ 3` to `6`, so the release ingot drops both call relocs,
/// shrinks, and executes to 6 through the real plugin.
#[test]
fn the_folded_leaf_emits_the_constant_and_runs_to_the_right_value() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );

    let dev = workspace_with("fold-dev", FOLD_CRATE, FOLD_LIB);
    build_dev(&dev, &driver, &plugin);
    let dev_store =
        FileStore::open(&dev.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let dev_ingots = crate_ingots(&dev_store, FOLD_CRATE);

    let release = workspace_with("fold-release", FOLD_CRATE, FOLD_LIB);
    build_release(&release, &driver, &plugin);
    let release_store =
        FileStore::open(&release.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let release_ingots = crate_ingots(&release_store, FOLD_CRATE);

    let dev_folded = ingot_of(&dev_ingots, "foldw91::folded");
    let release_folded = ingot_of(&release_ingots, "foldw91::folded");
    assert!(
        !dev_folded.relocs().is_empty(),
        "the dev tier keeps the two callee calls as GOT relocs"
    );
    assert!(
        release_folded.relocs().is_empty(),
        "the release pipeline inlined both callees and folded the xor: {:?}",
        release_folded.relocs()
    );
    assert!(
        release_folded.code().len() < dev_folded.code().len(),
        "the folded release body emits fewer instructions ({} < {} bytes)",
        release_folded.code().len(),
        dev_folded.code().len()
    );

    let symbol = symbol_of("foldw91::folded");
    let mut image =
        smelt_image::dev_image_for(smelt_image::host_isa()).expect("the dev image maps");
    image
        .link(release_folded)
        .expect("the folded ingot links into the image");
    let handle = image
        .entry_handle(symbol)
        .expect("the folded body published through the GOT");
    assert_eq!(
        call_words(&handle, 0, 0),
        5 ^ 3,
        "the folded release body returns 5 ^ 3"
    );

    let _ = std::fs::remove_dir_all(&dev);
    let _ = std::fs::remove_dir_all(&release);
}

/// The W88 refusal through the plugin: after inlining, `narrow` shifts by
/// 3 and folds to a constant, while `wide` shifts by 64 and stays
/// unfolded — its release ingot still carries the shift instruction and
/// is longer than `narrow`'s folded body.
#[test]
fn a_shift_by_the_word_width_stays_unfolded() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let dir = workspace_with("shift-release", SHIFT_CRATE, SHIFT_LIB);
    build_release(&dir, &driver, &plugin);
    let store = FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let ingots = crate_ingots(&store, SHIFT_CRATE);

    let narrow = ingot_of(&ingots, "shiftw91::narrow");
    let wide = ingot_of(&ingots, "shiftw91::wide");
    assert!(
        narrow.relocs().is_empty() && wide.relocs().is_empty(),
        "both bodies inline their operands before the shift"
    );
    assert!(
        !contains_variable_shift(narrow.code()),
        "the narrow shift folded to a constant: {:02x?}",
        narrow.code()
    );
    assert!(
        contains_variable_shift(wide.code()),
        "the word-width shift stays unfolded: {:02x?}",
        wide.code()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Byte-identity (INV-03): two fresh release builds of the fold fixture
/// emit byte-identical ingots under the same compile keys.
#[test]
fn build_twice_emits_byte_identical_ingots_at_the_fold() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let first = workspace_with("fold-identity-first", FOLD_CRATE, FOLD_LIB);
    build_release(&first, &driver, &plugin);
    let first_store =
        FileStore::open(&first.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let first_ingots = crate_ingots(&first_store, FOLD_CRATE);

    let second = workspace_with("fold-identity-second", FOLD_CRATE, FOLD_LIB);
    build_release(&second, &driver, &plugin);
    let second_store =
        FileStore::open(&second.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let second_ingots = crate_ingots(&second_store, FOLD_CRATE);

    assert_eq!(
        first_ingots, second_ingots,
        "two derivations of the same content emit the same records (INV-03)"
    );
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}
