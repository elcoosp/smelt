//! W125 acceptance (`docs/ARCHITECTURE.md` §5, control-flow joins):
//!
//! Forge now covers control-flow joins: `if`/`else` diamonds, multi-arm
//! `match` switches, and counted loop back edges through the `Op::Phi` /
//! `Op::PhiMove` edge-move lowering. The emitted bodies execute
//! value-identical to stock on the host ISA through the real plugin; a
//! still-unsupported neighbour keeps the honest per-body refusal and
//! mixed-emit record.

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

const LIB: &str = "\
#[inline(never)]
pub fn if_else(x: i64, y: i64) -> i64 {
    if x < y { x + 1 } else { y - 1 }
}

#[inline(never)]
pub fn match_arms(x: u64) -> u64 {
    match x {
        0 => 10,
        1 => 20,
        2 => 30,
        3 => 40,
        _ => x + 50,
    }
}

#[inline(never)]
pub fn sum_loop(b: u64) -> u64 {
    let mut total = 0u64;
    let mut i = 0u64;
    while i < b {
        total += i;
        i += 1;
    }
    total
}

#[inline(never)]
pub fn loop_overflow(limit: i64) -> i64 {
    let mut total: i64 = 9223372036854775807;
    let mut i: i64 = 0;
    while i < limit {
        total += i;
        i += 1;
    }
    total
}

#[inline(never)]
pub fn refused_float(x: f64) -> f64 {
    x + 1.0
}
";

const CRATE: &str = "floww125";
const COVERED: usize = 4;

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
    dir.push(format!("smelt-codegen-w125-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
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
    std::fs::write(dir.join(CRATE).join("src").join("lib.rs"), LIB).expect("the lib source writes");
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
        "the if/else, match, and loop bodies cover"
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

#[test]
fn the_if_else_and_match_joins_run_value_identical() {
    let (dir, image, symbols) = linked_image("joins");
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
    for x in [i64::MIN, -3, 0, 5, i64::MAX - 1] {
        for y in [i64::MIN + 1, -2, 0, 3, i64::MAX] {
            let expected = if x < y {
                x.wrapping_add(1)
            } else {
                y.wrapping_sub(1)
            };
            assert_eq!(
                call_words(&handle("if_else"), x.cast_unsigned(), y.cast_unsigned()),
                expected.cast_unsigned(),
                "if/else join x={x} y={y}"
            );
        }
    }
    for x in [0_u64, 1, 2, 3, 4, 7, u64::MAX] {
        let expected = match x {
            0 => 10,
            1 => 20,
            2 => 30,
            3 => 40,
            _ => x.wrapping_add(50),
        };
        assert_eq!(
            call_words(&handle("match_arms"), x, 0),
            expected,
            "multi-arm switch x={x}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_counted_loop_runs_value_identical() {
    let (dir, image, symbols) = linked_image("loop");
    let symbol = symbol_of(&format!("{CRATE}::sum_loop"));
    assert!(symbols.contains(&symbol), "the loop body emitted an ingot");
    let handle = image
        .entry_handle(symbol)
        .expect("the loop body published through the GOT");
    for b in [0_u64, 1, 2, 5, 10, 100] {
        assert_eq!(
            call_words(&handle, b, 0),
            b.wrapping_mul(b.wrapping_sub(1)) / 2,
            "counted loop sum b={b}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_loop_overflow_edge_panics_with_the_stock_message_class() {
    use std::panic::AssertUnwindSafe;
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("panic");
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(ingots.len(), COVERED, "the control-flow bodies cover");
    let symbol = symbol_of(&format!("{CRATE}::loop_overflow"));
    let (_, overflow) = ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == symbol)
        .expect("the overflow body emitted an ingot");
    let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
        .expect("the dual-map image opens")
        .with_isa(smelt_image::host_isa());
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .expect("the panic symbol reserves");
    for (_, ingot) in &ingots {
        image
            .link(ingot)
            .expect("every emitted ingot links into the image");
    }
    smelt_image::bind_stock_panic(&mut image).expect("the stock panic body binds");
    smelt_image::register_ingot_unwind(&image, overflow).expect("the CFI chain registers");
    let handle = image
        .entry_handle(symbol)
        .expect("the overflow body published through the GOT");
    assert_eq!(
        call_words(&handle, 1, 0),
        i64::MAX.cast_unsigned(),
        "the loop's first iteration does not overflow"
    );
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| call_words(&handle, 2, 0)));
    let payload = outcome
        .err()
        .unwrap_or_else(|| panic!("the second iteration should have panicked"));
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or_else(|| panic!("the panic payload is a string"));
    assert_eq!(
        message, "attempt to add with overflow",
        "the loop's overflow edge panics with the stock message class"
    );
    std::mem::forget(image);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_refused_neighbour_records_an_honest_fallback() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("refused");
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(
        ingots.len(),
        COVERED,
        "the control-flow bodies keep their ingots"
    );
    let mixed = smelt_codegen::handle::mixed_emit_at(&evidence, CRATE)
        .expect("the mixed-emit record reads")
        .expect("the mixed crate carries its mixed-emit record");
    assert_eq!(
        mixed.covered(),
        u32::try_from(COVERED).expect("the covered count fits u32")
    );
    assert_eq!(mixed.refused().len(), 1, "the float neighbour refuses");
    let float_symbol = symbol_of(&format!("{CRATE}::refused_float"));
    let reason = mixed
        .refused()
        .iter()
        .find_map(|body| (body.symbol == float_symbol).then_some(body.reason.as_str()))
        .expect("the float neighbour is recorded");
    assert!(
        reason.contains("outside the one-word values"),
        "the refused neighbour names its reason: {reason}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn build_twice_emits_byte_identical_control_flow_ingots() {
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
