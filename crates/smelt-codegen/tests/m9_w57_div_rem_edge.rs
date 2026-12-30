//! W57 acceptance (`docs/ARCHITECTURE.md` §5, Phase P12, D-04 subset v5 —
//! the Div/Rem sub-order):
//!
//! > "Div/Rem (panic-on-zero edge) reuse W53's panic path … the subset
//! >  grows by explicit sub-orders, never silently" (§2.4.3).
//!
//! > "**W57 · Div/Rem (D-04 subset v5) through the real plugin ·
//! >  smelt-codegen (forge.rs emit_rvalue/emit_binary) + smelt-cas
//! >  (Op::Div/Op::Rem + both encoders) · deps: W53, W56.** Acceptance:
//! >  Div/Rem bodies emit ingots through the REAL plugin at default dev
//! >  flags; the zero-divisor arm AND the i64::MIN/-1 overflow arm panic
//! >  with the stock message classes through the W53 GOT-indirect call;
//! >  non-trapping arms value-identical vs stock (operand sets incl.
//! >  negative dividends, MIN/MAX edges); a fixture leaf using div/rem
//! >  flips refused→covered; INV-04 + build-twice byte-identity + honest
//! >  per-crate fallback for the rest; the -O2 release leg byte-identical
//! >  (Div/Rem are IMPURE — never added to is_pure)."
//!
//! The fixture rides the REAL coordinator edge (INV-07): the driver
//! spawns the workers, the workers load the real `-Zcodegen-backend`
//! dylib, and the plugin's `codegen_crate` lowers the div/rem bodies at
//! DEFAULT dev flags — the signed word division (`Op::Div`/`Op::Rem`, the
//! x86-64 fixed-register IDIV and the `AArch64` SDIV/MSUB fold) with BOTH
//! panic edges riding the W53 branch-to-call (`bz` on the violation word,
//! the synthesized panic block's `rodata_ref` message/Location pointers,
//! the GOT-indirect `panic_call` to the stock body).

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

use smelt_cas::{FileStore, Ingot, Key, Store, Tag};

/// The Div/Rem fixture crate: the two signed word bodies the D-04 v5
/// sub-order covers — each body's zero-divisor edge AND its
/// `i64::MIN / -1` overflow edge is the W53 branch-to-call through the
/// GOT-indirect stock panic seam (signed operands so the overflow edge
/// exists).
const DIV_REM_LIB: &str = "\
pub fn div(a: i64, b: i64) -> i64 {
    a / b
}

pub fn rem(a: i64, b: i64) -> i64 {
    a % b
}
";

/// The still-refused neighbor: a three-argument body (outside the
/// two-register mini-ABI — W57 covered the div/rem bodies the
/// honest-fallback clauses once carried and W65 covered the unary neg,
/// so the crate falls back honestly on a genuinely uncovered shape).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const NEG_LIB: &str = "\
pub fn refused(a: i64, b: i64, c: i64) -> i64 {
    a + b + c
}
";

/// The crate names the fixtures plant.
const CRATE: &str = "divremw57";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const NEG_CRATE: &str = "refusedneighbor";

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
    dir.push(format!("smelt-codegen-w57-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The two-crate workspace copy with a fixture crate planted beside
/// liba/libb: the W57 fixture rides the same real workspace the
/// W51–W56 acceptance builds, so the plugin attempt walks the genuine
/// coordinator path.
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

/// The DEFAULT dev flags: the checks are ON, which is the whole point of
/// the div/rem edges (the W53 branch-to-call lowers the checked shape).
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

/// The same build request at the release tier — the -O2 fixture leg.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn build_release(root: &Path, driver: &Path, plugin: &Path) -> smelt_driver::BuildReport {
    smelt_driver::run_build(&smelt_driver::BuildRequest {
        root: root.to_path_buf(),
        workers: 2,
        driver: Some(driver.to_path_buf()),
        plugin: Some(plugin.to_path_buf()),
        flags: Vec::new(),
        profile: smelt_cas::Profile::Release,
        stock_demand: false,
    })
    .expect("the release build succeeds")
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

/// The coverage clause: a leaf using div/rem flips refused→covered — the
/// two signed bodies emit ingots through the REAL plugin at default dev
/// flags, the machine division rides the code (the x86-64 IDIV `F7 /7`),
/// and the index stays the two covered bodies.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_div_rem_leaves_cover_through_the_real_plugin() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );
    let dir = workspace_with("cover", CRATE, DIV_REM_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(
        ingots.len(),
        2,
        "both div/rem bodies cover (the refused→covered flip)"
    );
    // The machine division rides each body's encoding: the IDIV opcode
    // F7 with the /7 reg field (the ModRM's reg index).
    for qualified in [format!("{CRATE}::div"), format!("{CRATE}::rem")] {
        let symbol = symbol_of(&qualified);
        let ingot = &ingots
            .iter()
            .find(|(_, ingot)| ingot.header().symbol == symbol)
            .unwrap_or_else(|| panic!("{qualified}'s ingot is in the index"))
            .1;
        let idiv = ingot
            .code()
            .windows(2)
            .any(|w| w[0] == 0xF7 && (w[1] & 0b0011_1000) >> 3 == 7);
        assert!(idiv, "{qualified} encodes the machine IDIV (F7 /7)");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Execute one linked body with the mini-ABI's two word arguments on the
/// host's lane.
fn call_words(handle: &smelt_cas::EntryHandle, a: u64, b: u64) -> u64 {
    if cfg!(target_arch = "aarch64") {
        handle.call_aarch64_words(a, b)
    } else {
        handle.call_x86_64_words(a, b)
    }
}

/// The differential `should_panic` legs at BOTH edges: the zero-divisor
/// arm and the `i64::MIN`/-1 overflow arm of each body panic with the
/// STOCK message class through the W53 GOT-indirect call,
/// `catch_unwind` catches it through the forged D-08 CFI frame, and a
/// planted wrapping-instead-of-checked encoding would return the wrapped
/// word and the catch would see `Ok`, which fails the leg.
#[test]
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn the_zero_and_overflow_edges_panic_with_the_stock_message_classes() {
    use std::panic::AssertUnwindSafe;
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("panic", CRATE, DIV_REM_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    for (op, a, b, expected) in [
        ("div", 6_i64, 0_i64, "attempt to divide by zero"),
        ("div", i64::MIN, -1_i64, "attempt to divide with overflow"),
        (
            "rem",
            6_i64,
            0_i64,
            "attempt to calculate the remainder with a divisor of zero",
        ),
        (
            "rem",
            i64::MIN,
            -1_i64,
            "attempt to calculate the remainder with overflow",
        ),
    ] {
        let symbol = symbol_of(&format!("{CRATE}::{op}"));
        let ingot = &ingots
            .iter()
            .find(|(_, ingot)| ingot.header().symbol == symbol)
            .unwrap_or_else(|| panic!("{op}'s ingot is in the index"))
            .1;
        let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
            .expect("the dual-map image opens")
            .with_isa(smelt_image::host_isa());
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
            let _ = call_words(&handle, a.cast_unsigned(), b.cast_unsigned());
        }));
        let payload = outcome
            .err()
            .unwrap_or_else(|| panic!("the {op}({a}, {b}) edge returned instead of panicking"));
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or_else(|| panic!("the {op} panic payload is a string"));
        assert_eq!(
            message, expected,
            "the forged {op}({a}, {b}) edge panics with the stock message class"
        );
        // Keep the mapping alive until the test ends: the FDE registration
        // is process-wide and a later image reusing this slot would be
        // shadowed by this body's rows.
        std::mem::forget(image);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The non-trapping arms of the differential: every covered div/rem body
/// is value-identical to the host's stock semantics on operand sets that
/// cannot trap — the magnitude corners, the negative dividends, and the
/// MIN/MAX edges (every pair whose `checked_div` answers).
#[test]
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn the_non_trapping_arms_stay_value_identical_to_stock() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("clean-pairs", CRATE, DIV_REM_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
        .expect("the dual-map image opens")
        .with_isa(smelt_image::host_isa());
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .expect("the panic symbol's GOT entry reserves");
    for (_, ingot) in &ingots {
        image
            .link(ingot)
            .expect("every emitted ingot links into the image");
    }
    // The operand sets: the sign/zero corners, the negative dividends the
    // IDIV truncates toward zero with, and both signed extremes — every
    // pair whose stock division answers (never the zero divisor, never
    // MIN/-1: those are the should_panic edges above).
    let dividends = [0_i64, 1, -1, 7, -7, i64::MIN + 1, i64::MIN, i64::MAX];
    let divisors = [1_i64, 2, -2, 7, -7, i64::MAX];
    for a in dividends {
        for b in divisors {
            let expected_div = a.checked_div(b).expect("the pair cannot trap");
            let expected_rem = a.checked_rem(b).expect("the pair cannot trap");
            let handle = |qualified: &str| {
                image
                    .entry_handle(symbol_of(qualified))
                    .expect("the body published through the GOT")
            };
            assert_eq!(
                call_words(
                    &handle("divremw57::div"),
                    a.cast_unsigned(),
                    b.cast_unsigned()
                ),
                expected_div.cast_unsigned(),
                "the forged div is value-identical to stock on ({a}, {b})"
            );
            assert_eq!(
                call_words(
                    &handle("divremw57::rem"),
                    a.cast_unsigned(),
                    b.cast_unsigned()
                ),
                expected_rem.cast_unsigned(),
                "the forged rem is value-identical to stock on ({a}, {b})"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The record-level W57 seams on one emitted body: BOTH stock message
/// classes ride the rodata (the zero divisor and the MIN/-1 overflow),
/// the Location record rides the stock `.data.rel.ro` layout, TWO
/// `GotIndirectCall` relocations name the FOREIGN panic symbol (one per
/// edge), and the division itself is the machine IDIV (no UD2 anywhere —
/// the W51 deviation stays closed and the panic edges are real calls).
#[test]
fn the_div_rem_edge_record_carries_both_stock_message_classes() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("records", CRATE, DIV_REM_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    let div = &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == symbol_of("divremw57::div"))
        .expect("the div body's ingot is in the index")
        .1;
    let rem = &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == symbol_of("divremw57::rem"))
        .expect("the rem body's ingot is in the index")
        .1;

    // Each body's rodata carries ITS OWN zero class AND ITS OWN overflow
    // class — the four stock strings across the two bodies.
    let classes: [(&Ingot, &[&str]); 2] = [
        (
            div,
            &[
                "attempt to divide by zero",
                "attempt to divide with overflow",
            ],
        ),
        (
            rem,
            &[
                "attempt to calculate the remainder with a divisor of zero",
                "attempt to calculate the remainder with overflow",
            ],
        ),
    ];
    for (ingot, messages) in classes {
        let rodata = ingot.rodata();
        for message in messages {
            assert!(
                rodata
                    .windows(message.len())
                    .any(|w| w == message.as_bytes()),
                "the edge's stock message class `{message}` is in the rodata"
            );
        }
    }
    // BOTH edges call through the GOT-indirect seam, naming the foreign
    // stock panic symbol (the zero edge AND the MIN/-1 overflow edge).
    for (name, ingot) in [("div", div), ("rem", rem)] {
        let mut got_calls = 0_usize;
        for reloc in ingot.relocs() {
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
        assert!(
            got_calls >= 2,
            "both {name} edges call through the GOT-indirect seam"
        );
        // Neither edge traps: no UD2 anywhere in the body (the W51
        // deviation stays closed — both edges are the W53 panic call).
        assert!(
            !ingot.code().windows(2).any(|w| w == [0x0F, 0x0B]),
            "the {name} body's edges are the panic call, never a trap"
        );
    }
    assert_eq!(
        ingots.len(),
        2,
        "the panic symbol stays foreign: no panic body is emitted (the index is div/rem)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Byte-identity at the div/rem edges (INV-03): two fresh default-flag
/// builds of the same content emit byte-identical ingots under the same
/// compile keys — the two synthesized panic blocks, the four message
/// strings + the Location rodata and the relocations included.
#[test]
fn build_twice_emits_byte_identical_ingots_at_the_div_rem_edges() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let first = workspace_with("identity-first", CRATE, DIV_REM_LIB);
    build(&first, &driver, &plugin);
    let first_store =
        FileStore::open(&first.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let first_ingots = crate_ingots(&first_store, CRATE);

    let second = workspace_with("identity-second", CRATE, DIV_REM_LIB);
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

/// The honest fallback clause: a body outside the D-04 subset stays
/// refused — the neighbor crate (a three-argument body) takes the per-crate
/// stock fallback (the §2.4.5 record names the unit), carries NO ingot
/// index, and the div/rem crate beside it stays covered (per-crate,
/// never per-build).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_neighbor_outside_the_subset_stays_refused_beside_the_covered_div_crate() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("neighbor", CRATE, DIV_REM_LIB);
    // The refused neighbor crate joins the same workspace: one
    // unsupportable construct must not demote the div/rem crate
    // (per-crate fallback).
    let members = std::fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    std::fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            &format!("members = [\"liba\", \"libb\", \"{CRATE}\"]"),
            &format!("members = [\"liba\", \"libb\", \"{CRATE}\", \"{NEG_CRATE}\"]"),
        ),
    )
    .expect("the workspace members update");
    std::fs::create_dir_all(dir.join(NEG_CRATE).join("src")).expect("the fixture crate creates");
    std::fs::write(
        dir.join(NEG_CRATE).join("Cargo.toml"),
        format!("[package]\nname = \"{NEG_CRATE}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("the manifest writes");
    std::fs::write(dir.join(NEG_CRATE).join("src").join("lib.rs"), NEG_LIB)
        .expect("the lib source writes");
    let lock = std::fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("{lock}\n[[package]]\nname = \"{NEG_CRATE}\"\nversion = \"0.1.0\"\n"),
    )
    .expect("the lock updates");

    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    // The div/rem crate stays covered.
    let div_ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(
        div_ingots.len(),
        2,
        "the div/rem crate beside a fallback crate stays covered"
    );
    // The neighbor crate has no ingot index: stock rustc emitted it.
    assert!(
        evidence
            .get(&smelt_cas::crate_ingot_index_key(NEG_CRATE))
            .expect("the evidence store probes")
            .is_none(),
        "the refused neighbor crate takes the honest stock fallback (no ingots)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The -O2 fixture leg: the release tier covers the div/rem bodies too —
/// the pass pipeline runs over the lowered SSA (Div/Rem stay IMPURE: the
/// `is_pure` table never grew them, and CSE merges none of the edges' ops),
/// the release build is byte-identical build-twice (INV-03 at the release
/// tier), and the machine IDIV rides the release code.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_release_tier_covers_div_rem_with_the_is_pure_discipline() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let release = workspace_with("o2-release", CRATE, DIV_REM_LIB);
    build_release(&release, &driver, &plugin);
    let release_store =
        FileStore::open(&release.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let release_ingots = crate_ingots(&release_store, CRATE);
    assert_eq!(
        release_ingots.len(),
        2,
        "the release tier covers the div/rem bodies (the impure-op discipline's fixture leg)"
    );
    // The machine division rides the release code, and neither edge
    // merged away: both bodies keep their TWO panic calls.
    for qualified in ["divremw57::div", "divremw57::rem"] {
        let ingot = &release_ingots
            .iter()
            .find(|(_, ingot)| ingot.header().symbol == symbol_of(qualified))
            .expect("the body's ingot is in the index")
            .1;
        assert!(
            ingot
                .code()
                .windows(2)
                .any(|w| w[0] == 0xF7 && (w[1] & 0b0011_1000) >> 3 == 7),
            "{qualified} keeps the machine IDIV at the release tier"
        );
        let got_calls = ingot
            .relocs()
            .iter()
            .filter(|reloc| {
                Some(smelt_cas::RelocKind::GotIndirectCall)
                    == smelt_cas::RelocKind::from_code(reloc.kind)
            })
            .count();
        assert!(
            got_calls >= 2,
            "{qualified} keeps both panic edges at the release tier (never merged)"
        );
    }

    let second = workspace_with("o2-release-second", CRATE, DIV_REM_LIB);
    build_release(&second, &driver, &plugin);
    let second_store =
        FileStore::open(&second.join("target/smelt/fallbacks.cas")).expect("the store opens");
    assert_eq!(
        release_ingots,
        crate_ingots(&second_store, CRATE),
        "two release derivations of the same content emit the same records (INV-03)"
    );
    let _ = std::fs::remove_dir_all(&release);
    let _ = std::fs::remove_dir_all(&second);
}
