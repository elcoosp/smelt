//! W65 acceptance (`docs/ARCHITECTURE.md` §5, D-04 subset v7 — the
//! comparison set and unary negation):
//!
//! > "**W65 · D-04 v7 — the comparison set (Eq, Ne, Le, Gt, Ge) and
//! >  unary negation.** Acceptance: comparison bodies emit ingots through
//! >  the REAL plugin at default dev flags; value-identical vs stock
//! >  across operand grids (including signed negatives and
//! >  equal/unequal); the checked-neg overflow edge panics with the stock
//! >  message class through the GOT; core encoding pins."
//!
//! The fixture rides the REAL coordinator edge (INV-07): the driver
//! spawns the workers, the workers load the real `-Zcodegen-backend`
//! dylib, and the plugin's `codegen_crate` lowers the comparison bodies
//! (`Op::CmpEq`/`Op::CmpNe`/`Op::CmpLe`/`Op::CmpGt`/`Op::CmpGe` — the
//! x86-64 zero+CMP+SETcc form, the `AArch64` SUBS+CSET form) and the
//! negated body (`-a` lowered through the existing `Sub` as `0 - a`,
//! its MIR `OverflowNeg` assert riding the W53 panic edge with the stock
//! `attempt to negate with overflow` class).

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

/// The W65 fixture crate: the five comparison bodies plus the negated
/// body (the `Eq` assign and `OverflowNeg` assert rustc emits for `-a`).
const CMP_LIB: &str = "\
pub fn eq(a: i64, b: i64) -> bool {
    a == b
}

pub fn ne(a: i64, b: i64) -> bool {
    a != b
}

pub fn le(a: i64, b: i64) -> bool {
    a <= b
}

pub fn gt(a: i64, b: i64) -> bool {
    a > b
}

pub fn ge(a: i64, b: i64) -> bool {
    a >= b
}

pub fn neg(a: i64) -> i64 {
    -a
}
";

/// The crate name the fixture plants.
const CRATE: &str = "cmpw65";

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
    dir.push(format!("smelt-codegen-w65-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The two-crate workspace copy with the W65 fixture crate planted
/// beside liba/libb: the same real workspace the W51–W58 acceptance
/// builds, so the plugin attempt walks the genuine coordinator path.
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
    std::fs::write(dir.join(CRATE).join("src").join("lib.rs"), CMP_LIB)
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

/// The DEFAULT dev flags: the checks are ON, which is the whole point of
/// the negate edge (the W53 branch-to-call lowers the checked shape).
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
/// evidence store (one `Tag::Ingot` per forge-covered body under its
/// §2.4.2 compile key).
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
/// `SYMBOL_LABEL` seam — the first eight bytes of the domain-separated
/// BLAKE3 over the crate-qualified def path).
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

/// The coverage clause: the five comparison bodies AND the negated body
/// emit ingots through the REAL plugin at default dev flags, and every
/// symbol is present in the per-crate index.
#[test]
fn the_comparison_and_neg_leaves_cover_through_the_real_plugin() {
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
        6,
        "all six comparison/neg bodies cover (the refused→covered flip)"
    );
    for name in ["eq", "ne", "le", "gt", "ge", "neg"] {
        let symbol = symbol_of(&format!("{CRATE}::{name}"));
        assert!(
            ingots
                .iter()
                .any(|(_, ingot)| ingot.header().symbol == symbol),
            "{name}'s ingot is in the index"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The non-trapping arms of the differential: every comparison body is
/// value-identical to the host's stock semantics across an operand grid
/// (signed negatives, the extremes, equal/unequal pairs), and the
/// negated body is value-identical off the `i64::MIN` edge.
#[test]
fn the_non_trapping_arms_stay_value_identical_to_stock() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("clean-pairs");
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    let mut image =
        smelt_image::dev_image_for(smelt_image::host_isa()).expect("the dev image maps");
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .expect("the panic symbol's GOT entry reserves");
    for (_, ingot) in &ingots {
        image
            .link(ingot)
            .expect("every emitted ingot links into the image");
    }
    let handle = |name: &str| {
        image
            .entry_handle(symbol_of(&format!("{CRATE}::{name}")))
            .expect("the body published through the GOT")
    };
    let values = [0_i64, 1, -1, 2, -2, 7, -7, i64::MIN + 1, i64::MIN, i64::MAX];
    for a in values {
        for b in values {
            let expected = [
                ("eq", u64::from(a == b)),
                ("ne", u64::from(a != b)),
                ("le", u64::from(a <= b)),
                ("gt", u64::from(a > b)),
                ("ge", u64::from(a >= b)),
            ];
            for (name, want) in expected {
                assert_eq!(
                    call_words(&handle(name), a.cast_unsigned(), b.cast_unsigned()),
                    want,
                    "the forged {name} is value-identical to stock on ({a}, {b})"
                );
            }
        }
    }
    for a in values.into_iter().filter(|value| *value != i64::MIN) {
        assert_eq!(
            call_words(&handle("neg"), a.cast_unsigned(), 0),
            a.wrapping_neg().cast_unsigned(),
            "the forged neg is value-identical to stock on {a}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The checked-neg overflow edge: `-i64::MIN` panics with the stock
/// `attempt to negate with overflow` class through the W53 GOT-indirect
/// call, `catch_unwind` catches it through the forged D-08 CFI frame,
/// and a planted wrapping-instead-of-checked encoding would return
/// `i64::MIN` and the catch would see `Ok`.
#[test]
fn the_negate_overflow_edge_panics_with_the_stock_message_class() {
    use std::panic::AssertUnwindSafe;
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("panic");
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    let symbol = symbol_of(&format!("{CRATE}::neg"));
    let ingot = &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == symbol)
        .unwrap_or_else(|| panic!("neg's ingot is in the index"))
        .1;
    let mut image =
        smelt_image::dev_image_for(smelt_image::host_isa()).expect("the dev image maps");
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .expect("the panic symbol reserves");
    assert!(
        ingot.unwind().len() >= 48,
        "the emitter composed the CFI chain the unwind rides"
    );
    image.link(ingot).expect("the body links");
    smelt_image::bind_stock_panic(&mut image).expect("the stock panic body binds");
    smelt_image::register_ingot_unwind(&image, ingot).expect("the CFI chain registers");
    let handle = image
        .entry_handle(symbol)
        .expect("the body published through the GOT");
    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let _ = call_words(&handle, i64::MIN.cast_unsigned(), 0);
    }));
    let payload = outcome
        .err()
        .unwrap_or_else(|| panic!("the neg(i64::MIN) edge returned instead of panicking"));
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or_else(|| panic!("the neg panic payload is a string"));
    assert_eq!(
        message, "attempt to negate with overflow",
        "the forged neg(i64::MIN) edge panics with the stock message class"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The record-level seam on the negated body: the stock negate message
/// class rides the rodata, the `GotIndirectCall` relocation names the
/// FOREIGN panic symbol, and the edge is the panic call, never a trap
/// (no UD2 anywhere).
#[test]
fn the_negate_edge_record_carries_the_stock_message_class() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("records");
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    let neg = &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == symbol_of("cmpw65::neg"))
        .expect("the neg body's ingot is in the index")
        .1;
    let message = "attempt to negate with overflow";
    assert!(
        neg.rodata()
            .windows(message.len())
            .any(|w| w == message.as_bytes()),
        "the stock negate message class is in the rodata"
    );
    let mut got_calls = 0_usize;
    for reloc in neg.relocs() {
        if Some(smelt_cas::RelocKind::GotIndirectCall)
            == smelt_cas::RelocKind::from_code(reloc.kind)
        {
            got_calls += 1;
            assert_eq!(
                reloc.target,
                smelt_cas::panic_extern_symbol(),
                "the GotIndirectCall names the foreign stock panic symbol"
            );
        }
    }
    assert_eq!(got_calls, 1, "the negate edge calls through the GOT seam");
    assert!(
        !neg.code().windows(2).any(|w| w == [0x0F, 0x0B]),
        "the negate edge is the panic call, never a trap"
    );
    assert_eq!(
        ingots.len(),
        6,
        "the panic symbol stays foreign: no panic body is emitted"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Byte-identity (INV-03): two fresh default-flag builds of the same
/// content emit byte-identical ingots under the same compile keys — the
/// comparison bodies, the negate edge's synthesized panic block, its
/// rodata and relocations included.
#[test]
fn build_twice_emits_byte_identical_ingots_at_the_comparison_ops() {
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
