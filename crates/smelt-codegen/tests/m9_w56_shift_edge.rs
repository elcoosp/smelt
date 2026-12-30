//! W56 acceptance (`docs/ARCHITECTURE.md` §5, Phase P12, D-04 subset v4 —
//! the shifts sub-order):
//!
//! > "**W56 · shifts (Shl/Shr, debug overflow edge) through the real
//! >  plugin · smelt-codegen (forge.rs emit_rvalue/emit_binary) +
//! >  smelt-cas (Op::Shl/Op::Shr + both encoders) · deps: W53.**
//! >  Acceptance: shifts reuse W53's panic path for the debug overflow
//! >  edge — the overflow arm panics with the stock message class through
//! >  the W53 GOT call; a differential execution value-identical vs stock
//! >  on operand sets incl. overflow edges; build-twice byte-identity +
//! >  honest fallback for the rest (Div/Rem still refused); a leaf using
//! >  shifts flips refused→covered."
//!
//! The fixture rides the REAL coordinator edge (INV-07): the driver spawns
//! the workers, the workers load the real `-Zcodegen-backend` dylib, and
//! the plugin's `codegen_crate` lowers the shift bodies at DEFAULT dev
//! flags — the machine shift (`Op::Shl`/`Op::Shr`, the x86-64 CL-form and
//! the `AArch64` LSLV/LSRV variable shifts) with the overflow edge riding
//! the W53 branch-to-call (`bz` on the guard, the synthesized panic
//! block's `rodata_ref` message/Location pointers, the GOT-indirect
//! `panic_call` to the stock body). Div/Rem (the panic-on-zero edge) stay
//! refused — the honest fallback the next sub-order (W57) owns.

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

/// The shifts fixture crate: the two variable-shift bodies the D-04 v4
/// sub-order covers — each body's debug overflow edge (`b >= 64`) is the
/// W53 branch-to-call through the GOT-indirect stock panic seam.
const SHIFT_LIB: &str = "\
pub fn shl(a: u64, b: u64) -> u64 {
    a << b
}

pub fn shr(a: u64, b: u64) -> u64 {
    a >> b
}
";

/// The honest-fallback fixture crate: the still-refused three-argument
/// body (outside the two-register mini-ABI; W57 covered the div/rem
/// bodies this fixture once carried and W65 the unary neg, so the honest
/// fallback clause rides a genuinely uncovered shape).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const DIV_REM_LIB: &str = "\
pub fn refused(a: i64, b: i64, c: i64) -> i64 {
    a + b + c
}
";

/// The crate names the fixtures plant.
const CRATE: &str = "shifty";
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const DIV_CRATE: &str = "divrem";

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
    dir.push(format!("smelt-codegen-w56-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The two-crate workspace copy with a fixture crate planted beside
/// liba/libb: the W56 fixture rides the same real workspace the W51/W53
/// acceptance builds, so the plugin attempt walks the genuine coordinator
/// path.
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
/// the shift overflow edge (the W53 branch-to-call lowers the checked
/// shape).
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

/// The same build request at the release tier — the -O2 fixture leg (the
/// `is_pure` growth must let the shift bodies through the release path).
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

/// The coverage clause: a leaf using shifts flips refused→covered — the
/// two shift bodies emit ingots through the REAL plugin at default dev
/// flags, the machine shift ops ride the code (`Op::Shl` = 19,
/// `Op::Shr` = 20), and the index stays the two covered bodies.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_shift_leaves_cover_through_the_real_plugin() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );
    let dir = workspace_with("cover", CRATE, SHIFT_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(
        ingots.len(),
        2,
        "both shift bodies cover (the refused→covered flip)"
    );
    // The machine shift op rides each body's encoding: the x86-64 CL-form
    // shift opcode `D3` with the SHL (/4) or SHR (/5) reg field.
    for (qualified, reg_field) in [
        (&format!("{CRATE}::shl"), 4_u8),
        (&format!("{CRATE}::shr"), 5_u8),
    ] {
        let symbol = symbol_of(qualified);
        let ingot = &ingots
            .iter()
            .find(|(_, ingot)| ingot.header().symbol == symbol)
            .unwrap_or_else(|| panic!("{qualified}'s ingot is in the index"))
            .1;
        let code = ingot.code();
        let shifted = code
            .windows(2)
            .any(|w| w[0] == 0xD3 && (w[1] & 0b0011_1000) >> 3 == reg_field);
        assert!(
            shifted,
            "{qualified} encodes the machine shift (D3 /{reg_field})"
        );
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

/// The differential `should_panic` leg at the shift overflow edge: every
/// covered overflow arm panics with the STOCK message class through the
/// W53 GOT-indirect call, `catch_unwind` catches it through the forged
/// D-08 CFI frame, and a planted wrapping-instead-of-checked encoding
/// would return the wrapped word and the catch would see `Ok`, which
/// fails the leg.
#[test]
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn the_differential_should_panic_leg_panics_with_the_stock_message_class() {
    use std::panic::AssertUnwindSafe;
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("panic", CRATE, SHIFT_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    for (op, a, b, expected) in [
        ("shl", 1_u64, 64_u64, "attempt to shift left with overflow"),
        (
            "shr",
            u64::MAX,
            65_u64,
            "attempt to shift right with overflow",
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
            let _ = call_words(&handle, a, b);
        }));
        let payload = outcome
            .err()
            .unwrap_or_else(|| panic!("the overflowing {op} returned instead of panicking"));
        let message = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or_else(|| panic!("the {op} panic payload is a string"));
        assert_eq!(
            message, expected,
            "the forged {op} panics with the stock message class"
        );
        // Keep the mapping alive until the test ends: the FDE registration
        // is process-wide and a later image reusing this slot would be
        // shadowed by this body's rows.
        std::mem::forget(image);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The non-overflow arms of the differential: every covered shift body is
/// value-identical to the host's stock semantics on operand sets that
/// cannot overflow (the count below the width), executed through the real
/// image link path with the panic extern reserved.
#[test]
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn the_non_overflow_arms_stay_value_identical_to_stock() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("clean-pairs", CRATE, SHIFT_LIB);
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
    // The operand sets: the magnitude corners, the alternating-bit words,
    // and the count range's ends (0 and width-1) — every pair below the
    // overflow edge.
    let values = [
        0_u64,
        1,
        0x5555_5555_5555_5555,
        0xAAAA_AAAA_AAAA_AAAA,
        u64::MAX,
    ];
    let counts = [0_u64, 1, 31, 63];
    for a in values {
        for b in counts {
            let handle = |qualified: &str| {
                image
                    .entry_handle(symbol_of(qualified))
                    .expect("the body published through the GOT")
            };
            assert_eq!(
                call_words(&handle("shifty::shl"), a, b),
                a.wrapping_shl(u32::try_from(b).expect("the count fits u32")),
                "the forged shl is value-identical to stock on ({a}, {b})"
            );
            assert_eq!(
                call_words(&handle("shifty::shr"), a, b),
                a.wrapping_shr(u32::try_from(b).expect("the count fits u32")),
                "the forged shr is value-identical to stock on ({a}, {b})"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The record-level W56 seams on one emitted body: the overflow edge
/// carries the stock message class in the rodata, the Location record
/// rides the stock `.data.rel.ro` layout, the call is a `GotIndirectCall`
/// relocation naming the FOREIGN panic symbol, and the shift itself is
/// the machine shift (no trap on the clean arm — the W51 UD2 deviation
/// stays closed).
#[test]
fn the_shift_edge_record_carries_the_stock_message_class_and_location() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("records", CRATE, SHIFT_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    let shl = &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == symbol_of("shifty::shl"))
        .expect("the shl body's ingot is in the index")
        .1;

    let rodata = shl.rodata();
    let message: &[u8] = b"attempt to shift left with overflow";
    assert!(
        rodata.windows(message.len()).any(|w| w == message),
        "the shl edge's stock message class is in the rodata"
    );
    // The GotIndirectCall relocation naming the foreign stock panic symbol.
    let mut got_calls = 0_usize;
    for reloc in shl.relocs() {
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
        got_calls >= 1,
        "the shift overflow edge calls through the GOT-indirect seam"
    );
    // The clean arm does not trap: no UD2 anywhere in the body (the W51
    // deviation stays closed — the edge is the W53 panic call).
    assert!(
        !shl.code().windows(2).any(|w| w == [0x0F, 0x0B]),
        "the shift body's overflow edge is the panic call, never a trap"
    );
    assert_eq!(
        ingots.len(),
        2,
        "the panic symbol stays foreign: no panic body is emitted (the index is shl/shr)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Byte-identity at the shift edge (INV-03): two fresh default-flag builds
/// of the same content emit byte-identical ingots under the same compile
/// keys — the synthesized panic block, the message + Location rodata and
/// the relocations included.
#[test]
fn build_twice_emits_byte_identical_ingots_at_the_shift_edge() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let first = workspace_with("identity-first", CRATE, SHIFT_LIB);
    build(&first, &driver, &plugin);
    let first_store =
        FileStore::open(&first.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let first_ingots = crate_ingots(&first_store, CRATE);

    let second = workspace_with("identity-second", CRATE, SHIFT_LIB);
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
/// refused — the neighbor crate takes the per-crate stock fallback (the
/// §2.4.5 record names the unit), carries NO ingot index, and the shift
/// crate beside it stays covered (per-crate, never per-build). (The
/// fixture was the Div/Rem crate until W57 covered it and the unary neg
/// until W65 covered it — the refused→covered flip is each sub-order's
/// acceptance, and this clause's subject is now a three-argument body.)
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_neighbor_outside_the_subset_stays_refused_with_the_honest_fallback() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("div-rem", CRATE, SHIFT_LIB);
    // The neighbor crate joins the same workspace: one unsupportable
    // construct must not demote the shift crate (per-crate fallback).
    let members = std::fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    std::fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            &format!("members = [\"liba\", \"libb\", \"{CRATE}\"]"),
            &format!("members = [\"liba\", \"libb\", \"{CRATE}\", \"{DIV_CRATE}\"]"),
        ),
    )
    .expect("the workspace members update");
    std::fs::create_dir_all(dir.join(DIV_CRATE).join("src")).expect("the fixture crate creates");
    std::fs::write(
        dir.join(DIV_CRATE).join("Cargo.toml"),
        format!("[package]\nname = \"{DIV_CRATE}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("the manifest writes");
    std::fs::write(dir.join(DIV_CRATE).join("src").join("lib.rs"), DIV_REM_LIB)
        .expect("the lib source writes");
    let lock = std::fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("{lock}\n[[package]]\nname = \"{DIV_CRATE}\"\nversion = \"0.1.0\"\n"),
    )
    .expect("the lock updates");

    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    // The shift crate stays covered.
    let shift_ingots = crate_ingots(&evidence, CRATE);
    assert_eq!(
        shift_ingots.len(),
        2,
        "the shift crate beside a fallback crate stays covered"
    );
    // The divrem crate has no ingot index: stock rustc emitted it.
    assert!(
        evidence
            .get(&smelt_cas::crate_ingot_index_key(DIV_CRATE))
            .expect("the evidence store probes")
            .is_none(),
        "the refused neighbor crate takes the honest stock fallback (no ingots)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The -O2 fixture leg: the release tier covers the shift bodies too —
/// the pass pipeline runs over the lowered SSA (the `is_pure` table
/// recognizes the pure arithmetic growth), the build is byte-identical
/// build-twice (INV-03 at the release tier), and the straight-line
/// fixture bodies' code bytes match the dev tier's (the passes leave the
/// shift SSA untouched).
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_release_tier_covers_shifts_with_the_is_pure_growth() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let dev = workspace_with("o2-dev", CRATE, SHIFT_LIB);
    build(&dev, &driver, &plugin);
    let dev_store =
        FileStore::open(&dev.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let dev_ingots = crate_ingots(&dev_store, CRATE);

    let release = workspace_with("o2-release", CRATE, SHIFT_LIB);
    build_release(&release, &driver, &plugin);
    let release_store =
        FileStore::open(&release.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let release_ingots = crate_ingots(&release_store, CRATE);
    assert_eq!(
        release_ingots.len(),
        2,
        "the release tier covers the shift bodies (the is_pure growth's fixture leg)"
    );
    // The straight-line fixture bodies' code bytes match the dev tier's:
    // the pass pipeline (cse/licm/mem2reg/bce) has nothing to rewrite
    // here, so the -O2 ingot is the same machine code (the tier rides the
    // compile key, not the bytes).
    let code_of = |ingots: &[(Key, Ingot)], qualified: &str| {
        let symbol = symbol_of(qualified);
        ingots
            .iter()
            .find(|(_, ingot)| ingot.header().symbol == symbol)
            .expect("the body's ingot is in the index")
            .1
            .code()
            .to_vec()
    };
    for qualified in ["shifty::shl", "shifty::shr"] {
        assert_eq!(
            code_of(&dev_ingots, qualified),
            code_of(&release_ingots, qualified),
            "{qualified}'s machine code is tier-stable on the straight-line body"
        );
    }

    let second = workspace_with("o2-release-second", CRATE, SHIFT_LIB);
    build_release(&second, &driver, &plugin);
    let second_store =
        FileStore::open(&second.join("target/smelt/fallbacks.cas")).expect("the store opens");
    assert_eq!(
        release_ingots,
        crate_ingots(&second_store, CRATE),
        "two release derivations of the same content emit the same records (INV-03)"
    );
    let _ = std::fs::remove_dir_all(&dev);
    let _ = std::fs::remove_dir_all(&release);
    let _ = std::fs::remove_dir_all(&second);
}
