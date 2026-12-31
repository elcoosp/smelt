//! W123 acceptance (`docs/ARCHITECTURE.md` §5, D-04 subset v9 — integer
//! casts and word-width canonicalization):
//!
//! The cast slice lowers MIR `Cast` through the real plugin: integer/char/
//! bool casts canonicalize a value to the destination width and
//! signedness (mask for unsigned, `Shl`+`Sar` for signed), and thin-pointer
//! and pointer-integer casts ride the word identity. Narrow scalar
//! arguments arrive canonicalized, and narrow `Add`/`Sub`/`Mul` (checked
//! or unchecked) keep their width's wrapping value and overflow flag so
//! the cast slice never widens a body's arithmetic semantics. The emitted
//! bodies execute value-identical to stock across boundary grids; a float
//! cast and a loop still refuse per body with honest reasons.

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

/// The W123 fixture: the cast bodies plus a narrow checked add/mul and two
/// refused neighbours (a float cast and a loop).
const CAST_LIB: &str = "\
#[inline(never)]
pub fn widen_u32(x: u32) -> u64 { x as u64 }

#[inline(never)]
pub fn narrow_u64(x: u64) -> u32 { x as u32 }

#[inline(never)]
pub fn sign_extend_i32(x: i32) -> i64 { x as i64 }

#[inline(never)]
pub fn signed_to_u32(x: i64) -> u32 { x as u32 }

#[inline(never)]
pub fn u64_to_i32(x: u64) -> i32 { x as i32 }

#[inline(never)]
pub fn bool_to_u64(b: bool) -> u64 { b as u64 }

#[inline(never)]
pub fn u8_to_i64(x: u8) -> i64 { x as i64 }

#[inline(never)]
pub fn i8_to_u64(x: i8) -> u64 { x as u64 }

#[inline(never)]
pub fn double_cast(x: u64) -> u64 { (x as u32) as u64 }

#[inline(never)]
pub fn ptr_to_usize(p: *const u64) -> usize { p as usize }

#[inline(never)]
pub fn ptr_cast(p: *const u64) -> *const u8 { p as *const u8 }

#[inline(never)]
pub fn narrow_add(x: u32, y: u32) -> u32 { x + y }

#[inline(never)]
pub fn narrow_mul(x: i32, y: i32) -> i32 { x * y }

#[inline(never)]
pub fn refused_float(x: f64) -> i64 { x as i64 }

#[inline(never)]
pub fn refused_loop(a: u64, b: u64) -> u64 {
    let mut total = 0u64;
    let mut i = 0u64;
    while i < b {
        total += a + i;
        i += 1;
    }
    total
}
";

const CRATE: &str = "castw123";
const COVERED: usize = 13;

fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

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

fn plugin_dylib() -> PathBuf {
    target_dir().join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ))
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w123-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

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
    std::fs::write(dir.join(CRATE).join("src").join("lib.rs"), CAST_LIB)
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
                matches!(Tag::unpack(tag), Some((Tag::Ingot, _))),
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

fn symbol_of(qualified: &str) -> u64 {
    let folded = Key::domain(smelt_codegen::forge::SYMBOL_LABEL, &[qualified.as_bytes()]);
    let raw: [u8; 8] = folded.as_bytes()[..8]
        .try_into()
        .expect("a 32-byte key has an 8-byte prefix");
    u64::from_le_bytes(raw)
}

fn call_words(entry: &smelt_cas::EntryHandle, a: u64, b: u64) -> u64 {
    if cfg!(target_arch = "aarch64") {
        entry.call_aarch64_words(a, b)
    } else {
        entry.call_x86_64_words(a, b)
    }
}

/// Build the fixture and link its ingots into a dev image; returns the
/// scratch dir, the image, and the covered symbols.
fn linked_image(name: &str) -> (PathBuf, smelt_cas::Image, Vec<u64>) {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );
    let dir = workspace_with(name);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(
        ingots.len(),
        COVERED,
        "the cast/width bodies cover; the float cast and loop refuse"
    );
    let mut image =
        smelt_image::dev_image_for(smelt_image::host_isa()).expect("the dev image maps");
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .expect("the panic symbol's GOT entry reserves");
    let mut symbols = Vec::with_capacity(ingots.len());
    for (_, ingot) in &ingots {
        image
            .link(ingot)
            .expect("every emitted ingot links into the image");
        symbols.push(ingot.header().symbol);
    }
    (dir, image, symbols)
}

fn low_u32(word: u64) -> u32 {
    u32::from_le_bytes(
        word.to_le_bytes()[..4]
            .try_into()
            .expect("four little-endian bytes"),
    )
}

fn low_i32(word: u64) -> i32 {
    i32::from_le_bytes(
        word.to_le_bytes()[..4]
            .try_into()
            .expect("four little-endian bytes"),
    )
}

/// The covered integer cast bodies execute value-identical to stock.
#[test]
fn the_integer_cast_bodies_run_value_identical() {
    let (dir, image, symbols) = linked_image("cover-int");
    let handle = |name: &str| {
        let symbol = symbol_of(&format!("{CRATE}::{name}"));
        assert!(
            symbols.contains(&symbol),
            "the covered body `{name}` emitted an ingot"
        );
        image
            .entry_handle(symbol)
            .expect("the body published through the GOT")
    };
    let dirty_hi = 0xDEAD_BEEF_0000_0000_u64;
    for value in [
        0_u64,
        1,
        0xFF,
        0x8000,
        0x7FFF_FFFF,
        0x8000_0000,
        0xFFFF_FFFF,
    ] {
        let dirty = value | dirty_hi;
        assert_eq!(
            call_words(&handle("widen_u32"), dirty, 0),
            value,
            "u32 -> u64 canonicalizes the arriving word"
        );
        assert_eq!(
            call_words(&handle("narrow_u64"), dirty, 0),
            value,
            "u64 -> u32 masks the low 32 bits"
        );
    }
    for value in [0_i32, 1, -1, -128, 127, i32::MIN, i32::MAX] {
        let dirty = u64::from(value.cast_unsigned()) | dirty_hi;
        assert_eq!(
            call_words(&handle("sign_extend_i32"), dirty, 0),
            i64::from(value).cast_unsigned(),
            "i32 -> i64 sign-extends the low 32 bits"
        );
    }
    for value in [0_u8, 1, 127, 128, 255] {
        let dirty = u64::from(value) | dirty_hi;
        assert_eq!(
            call_words(&handle("u8_to_i64"), dirty, 0),
            u64::from(value),
            "u8 -> i64 zero-extends"
        );
    }
    for value in [0_i8, 1, -1, 127, -128] {
        let dirty = u64::from(value.cast_unsigned()) | dirty_hi;
        assert_eq!(
            call_words(&handle("i8_to_u64"), dirty, 0),
            i64::from(value).cast_unsigned(),
            "i8 -> u64 sign-extends"
        );
    }
    for word in [
        0_u64,
        1,
        (-1_i64).cast_unsigned(),
        0xFFFF_FFFF,
        (-2_147_483_649_i64).cast_unsigned(),
        i64::MIN.cast_unsigned(),
        i64::MAX.cast_unsigned(),
    ] {
        assert_eq!(
            call_words(&handle("signed_to_u32"), word, 0),
            u64::from(low_u32(word)),
            "i64 -> u32 truncates and zero-extends the u32 word"
        );
        assert_eq!(
            call_words(&handle("u64_to_i32"), word, 0),
            i64::from(low_i32(word)).cast_unsigned(),
            "u64 -> i32 truncates and sign-extends the i32 word"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pointer casts, bool cast, and narrow width-correct arithmetic.
#[test]
fn the_pointer_and_width_bodies_run_value_identical() {
    let (dir, image, symbols) = linked_image("cover-width");
    let handle = |name: &str| {
        let symbol = symbol_of(&format!("{CRATE}::{name}"));
        assert!(
            symbols.contains(&symbol),
            "the covered body `{name}` emitted an ingot"
        );
        image
            .entry_handle(symbol)
            .expect("the body published through the GOT")
    };
    assert_eq!(call_words(&handle("bool_to_u64"), 0, 0), 0);
    assert_eq!(call_words(&handle("bool_to_u64"), 1, 0), 1);
    let sample = 0x0000_1234_5678_9ABC_u64;
    assert_eq!(
        call_words(&handle("double_cast"), sample, 0),
        u64::from(low_u32(sample))
    );
    assert_eq!(call_words(&handle("ptr_to_usize"), sample, 0), sample);
    assert_eq!(call_words(&handle("ptr_cast"), sample, 0), sample);
    assert_eq!(call_words(&handle("narrow_add"), 100, 200), 300);
    assert_eq!(
        call_words(&handle("narrow_add"), 0xFFFF_FFFE, 1),
        0xFFFF_FFFF
    );
    assert_eq!(call_words(&handle("narrow_mul"), 17, 2), 34);
    assert_eq!(
        call_words(
            &handle("narrow_mul"),
            u64::from((-7_i32).cast_unsigned()),
            6
        ),
        i64::from(-42_i32).cast_unsigned()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The honest-fallback clause: the float cast and the loop stay refused,
/// and the mixed-emit record names each symbol and reason while the cast
/// bodies keep their ingots.
#[test]
fn the_refused_neighbours_record_honest_fallbacks() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("refused");
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(ingots.len(), COVERED, "the cast bodies keep their ingots");
    let mixed = smelt_codegen::handle::mixed_emit_at(&evidence, CRATE)
        .expect("the mixed-emit record reads")
        .expect("the mixed crate carries its mixed-emit record");
    assert_eq!(
        mixed.covered(),
        u32::try_from(COVERED).expect("the covered count fits u32"),
        "the covered body count"
    );
    assert_eq!(mixed.refused().len(), 2, "two refused neighbours");
    let reason_of = |symbol: u64| {
        mixed
            .refused()
            .iter()
            .find_map(|body| (body.symbol == symbol).then_some(body.reason.as_str()))
            .unwrap_or_else(|| panic!("the refused symbol {symbol:#x} is recorded"))
    };
    let float_symbol = symbol_of(&format!("{CRATE}::refused_float"));
    let loop_symbol = symbol_of(&format!("{CRATE}::refused_loop"));
    assert!(
        reason_of(float_symbol).contains("outside the one-word values"),
        "the float argument refuses honestly: {}",
        reason_of(float_symbol)
    );
    assert!(
        reason_of(loop_symbol).contains("loop back edge"),
        "the loop refuses honestly: {}",
        reason_of(loop_symbol)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Byte-identity (INV-03): two fresh builds of the same content emit
/// byte-identical cast ingots under the same compile keys.
#[test]
fn build_twice_emits_byte_identical_cast_ingots() {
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
