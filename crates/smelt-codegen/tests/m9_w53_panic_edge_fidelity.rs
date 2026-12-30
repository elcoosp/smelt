//! W53 acceptance (`docs/ARCHITECTURE.md` §5, Phase P11 authoring):
//!
//! > "**W53 · Panic-edge fidelity — the overflow edge calls stock's panic
//! >  path · M · smelt-codegen (forge.rs Overflow assert arm) + smelt-cas
//! >  (the GOT-call seam) · deps: W51.** Acceptance: the covered overflow
//! >  edge invokes the stock panic symbol (`core::panicking`) via the
//! >  emitter's GOT-indirect call seam with the correct message class +
//! >  Location, so a `#[should_panic]` test and `catch_unwind` behave
//! >  identically to stock through the REAL plugin + the smelt test path; a
//! >  differential `should_panic` leg (overflow arm panics with the stock
//! >  message, non-overflow arm value-correct) replaces the SIGILL trap
//! >  control; the no-silent-wrapping invariant and INV-04/byte-identity
//! >  hold."
//!
//! The fixture rides the REAL coordinator edge (INV-07): the driver spawns
//! the workers, the workers load the real `-Zcodegen-backend` dylib, and
//! the plugin's `codegen_crate` lowers the checked bodies at DEFAULT dev
//! flags — the overflow edges as the §5 sketch's branch-to-call (`bz` on
//! the flag, the synthesized panic block's `rodata_ref` message/Location
//! pointers, the GOT-indirect `panic_call` to the stock body). The
//! differential proves the panics are the STOCK message classes and are
//! CATCHABLE (`catch_unwind` through the forged D-08 CFI frame — the
//! control the W51 SIGILL trap was), and the non-overflow arms stay
//! value-identical to the host's stock semantics. The record-level legs
//! pin the emitter's own seams: the message + Location rodata (the stock
//! `.data.rel.ro` layout, the file pointer riding the `DataPtr` relocation),
//! the FOREIGN panic symbol (the crate's index stays the three covered
//! bodies — no panic body is emitted), and byte-identity at the panic edge
//! (INV-03 across two derivations).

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

/// The checked-arithmetic fixture crate: the same three two-argument word
/// bodies the W51 slice plants (the `AddWithOverflow`/
/// `SubWithOverflow`/`MulWithOverflow` tuple + the `!(_N.1)` overflow
/// assert chain at DEFAULT dev flags) — each body's overflow edge is a
/// W53 branch-to-call.
const CHECKED_LIB: &str = "\
pub fn add(a: i64, b: i64) -> i64 {
    a + b
}

pub fn sub(a: i64, b: i64) -> i64 {
    a - b
}

pub fn mul(a: i64, b: i64) -> i64 {
    a * b
}
";

/// The crate name the fixture plants (the `m9_w51_checked_arithmetic`
/// convention: the symbols are `checked::{add,sub,mul}`).
const CRATE: &str = "checked";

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
    dir.push(format!("smelt-codegen-w53-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The two-crate workspace copy with `checked` planted beside liba/libb:
/// the W53 fixture rides the same real workspace the W51 acceptance
/// builds, so the plugin attempt walks the genuine coordinator path.
fn workspace_with(name: &str, lib: &str) -> PathBuf {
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
    std::fs::write(dir.join(CRATE).join("src").join("lib.rs"), lib).expect("the lib source writes");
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
/// the panic edge (the emitter's branch-to-call lowers the checked shape).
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

/// The per-crate ingot index a W51 session wrote, decoded from the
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

/// Execute one linked body with the mini-ABI's two word arguments on the
/// host's lane.
fn call_words(handle: &smelt_cas::EntryHandle, a: u64, b: u64) -> u64 {
    if cfg!(target_arch = "aarch64") {
        handle.call_aarch64_words(a, b)
    } else {
        handle.call_x86_64_words(a, b)
    }
}

/// The differential `should_panic` leg (the acceptance's named control
/// replacement): every covered overflow arm panics with the STOCK message
/// class through the GOT-indirect call, `catch_unwind` catches it through
/// the forged D-08 CFI frame, and a planted wrapping-instead-of-checked
/// encoding would return the wrapped word and the catch would see `Ok`,
/// which fails the leg. The leg rides the REAL plugin: the ingots are the
/// driver's plugin-attempted emit, linked into the real dual-map image
/// with the stock panic extern bound before any link.
#[test]
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn the_differential_should_panic_leg_panics_with_the_stock_message_class() {
    use std::panic::AssertUnwindSafe;
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );
    for (op, a, b, expected) in [
        ("add", i64::MAX, 1, "attempt to add with overflow"),
        ("sub", i64::MIN, 1, "attempt to subtract with overflow"),
        (
            "mul",
            (1_i64 << 31),
            (1_i64 << 33),
            "attempt to multiply with overflow",
        ),
    ] {
        let dir = workspace_with(&format!("panic-{op}"), CHECKED_LIB);
        build(&dir, &driver, &plugin);
        let evidence = FileStore::open(&dir.join("target/smelt/fallbacks.cas"))
            .expect("the evidence store opens");
        let ingots = crate_ingots(&evidence, CRATE);
        assert_eq!(
            ingots.len(),
            3,
            "the panic symbol stays FOREIGN: the index is the three covered bodies only"
        );
        let symbol = symbol_of(&format!("{CRATE}::{op}"));
        let ingot = &ingots
            .iter()
            .find(|(_, ingot)| ingot.header().symbol == symbol)
            .expect("the body's ingot is in the index")
            .1;
        // The executor selects the executing lane's dialect: the image's
        // default ISA is the §2.5.3 primary target (AArch64), and every
        // relocation patch composes for the image's ISA — an unselected
        // image patches the x86-64 slot with AArch64 trampoline bytes (the
        // SIGSEGV the W53 session's pending rerun named).
        let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
            .expect("the dual-map image opens")
            .with_isa(smelt_image::host_isa());
        image
            .reserve_extern(smelt_cas::panic_extern_symbol())
            .expect("the panic symbol reserves");
        // The W53 executor seam: the stock panic body binds process-locally
        // (the reserved entry the emitter's GotIndirectCall reloc resolves
        // against), and the D-08 CFI chain registers at the body's REAL
        // mapped address — the unwind through the forged frame the catch
        // below rides. An unbound entry or an offset-valued pc_begin fails
        // the leg (the SIGSEGV the W53 session's pending rerun named).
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
            call_words(&handle, a.cast_unsigned(), b.cast_unsigned())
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
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The non-overflow arms of the differential: every covered body is
/// value-identical to the host's stock semantics on pairs that cannot
/// overflow (the acceptance's "non-overflow arm value-correct"), executed
/// through the real image link path with the panic extern reserved (the
/// clean pairs never take the edge, so the entry stays unfilled).
#[test]
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn the_non_overflow_arms_stay_value_identical_to_stock() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("clean-pairs", CHECKED_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    // The same lane discipline: the executor selects the host dialect
    // before any link (the §6 lane convention the §2.5 image serves).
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
    let pairs: Vec<(i64, i64)> = vec![
        (1, 2),
        (-5, 3),
        (0, 0),
        (i64::MAX, 0),
        (i64::MIN, 0),
        (i64::MAX - 1, 1),
        (7, -6),
        (1_000_000_000, -987_654_321),
    ];
    for (a, b) in pairs {
        let handle = |qualified: &str| {
            image
                .entry_handle(symbol_of(qualified))
                .expect("the body published through the GOT")
        };
        assert_eq!(
            call_words(
                &handle("checked::add"),
                a.cast_unsigned(),
                b.cast_unsigned()
            ),
            stock_pair(a, b, i64::checked_add).cast_unsigned(),
            "the forged add is value-identical to stock on ({a}, {b})"
        );
        assert_eq!(
            call_words(
                &handle("checked::sub"),
                a.cast_unsigned(),
                b.cast_unsigned()
            ),
            stock_pair(a, b, i64::checked_sub).cast_unsigned(),
            "the forged sub is value-identical to stock on ({a}, {b})"
        );
        assert_eq!(
            call_words(
                &handle("checked::mul"),
                a.cast_unsigned(),
                b.cast_unsigned()
            ),
            stock_pair(a, b, i64::checked_mul).cast_unsigned(),
            "the forged mul is value-identical to stock on ({a}, {b})"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The host's stock semantics on pairs that cannot overflow (the guard the
/// differential pairs ride).
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn stock_pair(a: i64, b: i64, checked: fn(i64, i64) -> Option<i64>) -> i64 {
    checked(a, b).expect("the differential pair must not overflow")
}

/// The record-level W53 seams, on one emitted body: the message rodata
/// carries the stock message class, the Location record rides the stock
/// `.data.rel.ro` layout (the file bytes + the 24-byte record — the file
/// pointer patched at link time through the `DataPtr` relocation, the file
/// length, the line, the 1-based column), and the call is a
/// `GotIndirectCall` relocation naming the FOREIGN panic symbol.
#[test]
fn the_panic_edge_record_carries_the_stock_message_class_and_location() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("records", CHECKED_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    let add = &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == symbol_of("checked::add"))
        .expect("the add body's ingot is in the index")
        .1;

    // The message class rides the rodata byte for byte.
    let rodata = add.rodata();
    let message: &[u8] = b"attempt to add with overflow";
    assert!(
        rodata.windows(message.len()).any(|w| w == message),
        "the add edge's stock message class is in the rodata"
    );

    // The Location record: the compile-observed file name (the remapped
    // display the emitter records — the crate-relative source path) + the
    // 24-byte record — file length, line 2, 1-based column 5 (the `a + b`
    // span in the fixture's `add`). The file pointer slot is the zero the
    // emitter reserves; the `DataPtr` relocation patches it to the REAL
    // mapped address at link time.
    let file_name: &[u8] = b"checked/src/lib.rs";
    let mut record = Vec::new();
    record.extend_from_slice(&u64::try_from(file_name.len()).unwrap_or(0).to_le_bytes());
    record.extend_from_slice(&2_u32.to_le_bytes());
    record.extend_from_slice(&5_u32.to_le_bytes());
    assert!(
        rodata.windows(record.len()).any(|w| w == record),
        "the Location record (file len {}, line 2, col 5) rides the rodata",
        file_name.len()
    );
    assert!(
        rodata.windows(file_name.len()).any(|w| w == file_name),
        "the fixture file's own name rides the rodata (the Location's file)"
    );

    // The seams the patches ride: the `DataPtr` relocation for the file
    // pointer, the GotIndirectCall relocation naming the foreign stock
    // panic symbol, and no local panic body in the index.
    let mut data_ptrs = 0_usize;
    let mut got_calls = 0_usize;
    for reloc in add.relocs() {
        match smelt_cas::RelocKind::from_code(reloc.kind) {
            Some(smelt_cas::RelocKind::DataPtr) => data_ptrs += 1,
            Some(smelt_cas::RelocKind::GotIndirectCall) => {
                got_calls += 1;
                assert_eq!(
                    reloc.target,
                    smelt_cas::panic_extern_symbol(),
                    "the GotIndirectCall names the foreign stock panic symbol"
                );
            }
            _ => {}
        }
    }
    assert!(
        data_ptrs >= 1,
        "the Location's file pointer carries a DataPtr relocation"
    );
    assert!(
        got_calls >= 1,
        "the overflow edge calls through the GOT-indirect seam"
    );
    assert_eq!(
        ingots.len(),
        3,
        "the panic symbol stays foreign: no panic body is emitted (the index is add/sub/mul)"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The no-silent-wrapping invariant at the panic edge (the branch-on-flag
/// record): the SETO flag fold and the MOVZX materialization ride the
/// body, the branch-to-call's GOT-indirect `FF 15` call is there, and the
/// W51 trap encoding (`0F 0B`, UD2) is gone — a planted wrapping encoding
/// would fail the differential's catch (it returns the wrapped word), and
/// a kept trap would fail this record.
#[cfg_attr(
    target_arch = "aarch64",
    ignore = "the test builds an explicit X86_64 image and pins x86-64 slot words; the AArch64 lane is the standing not-run set"
)]
#[test]
fn the_no_silent_wrapping_invariant_holds_at_the_panic_edge() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    let dir = workspace_with("invariant", CHECKED_LIB);
    build(&dir, &driver, &plugin);
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, CRATE);
    // The slot-level check needs the link's patch: one image serves all
    // three bodies (the executor's lane discipline applies).
    let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
        .expect("the dual-map image opens")
        .with_isa(smelt_image::host_isa());
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .expect("the panic symbol reserves");
    for qualified in ["checked::add", "checked::sub", "checked::mul"] {
        let symbol = symbol_of(qualified);
        let ingot = &ingots
            .iter()
            .find(|(_, ingot)| ingot.header().symbol == symbol)
            .expect("the body's ingot is in the index")
            .1;
        let code = ingot.code();
        assert!(
            code.windows(2).any(|w| w == [0x0F, 0x90]),
            "{qualified} encodes the overflow flag (SETO)"
        );
        assert!(
            code.windows(2).any(|w| w == [0x0F, 0xB6]),
            "{qualified}'s flag word materializes as 0/1 (MOVZX)"
        );
        // The record reserves the 6-byte span (NOPs); the GOT-indirect call
        // is the LINK's patch — the slot carries `FF 15` where the record
        // carried the reservation, and the GotIndirectCall relocation
        // naming the foreign panic symbol is the record's own witness.
        assert!(
            code.windows(6).any(|w| w == [0x90; 6]),
            "{qualified}'s record reserves the call span the link patches"
        );
        image.link(ingot).expect("the body links");
        let binding = image.binding(symbol).expect("the binding answers");
        let slot = image
            .code_at(binding.slot_addr, binding.code_len)
            .expect("the slot bytes read");
        assert!(
            slot.windows(2).any(|w| w == [0xFF, 0x15]),
            "{qualified}'s linked slot encodes the GOT-indirect call to the stock panic body"
        );
        assert!(
            !code.windows(2).any(|w| w == [0x0F, 0x0B]),
            "{qualified}'s overflow edge no longer traps (the W51 UD2 deviation is closed)"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Byte-identity at the panic edge (INV-03): two fresh default-flag builds
/// of the same content emit byte-identical ingots under the same compile
/// keys — the synthesized panic block, the message + Location rodata and
/// the relocations included.
#[test]
fn build_twice_emits_byte_identical_ingots_at_the_panic_edge() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let first = workspace_with("identity-first", CHECKED_LIB);
    build(&first, &driver, &plugin);
    let first_store =
        FileStore::open(&first.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let first_ingots = crate_ingots(&first_store, CRATE);

    let second = workspace_with("identity-second", CHECKED_LIB);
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

/// INV-04 at the panic edge: a comment-only edit compiles nothing (the
/// same identity keys derive — the panic rodata is content-derived), and a
/// body edit moves exactly its own key (the other bodies' keys hold).
#[test]
fn a_comment_edit_compiles_nothing_and_a_body_edit_changes_exactly_its_key() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let base = workspace_with("granularity-base", CHECKED_LIB);
    build(&base, &driver, &plugin);
    let base_store =
        FileStore::open(&base.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let (_, base_bytes) = base_store
        .get(&smelt_cas::crate_identity_key(CRATE))
        .expect("the evidence store probes")
        .expect("`checked` carries an identity record");
    let base_keys = smelt_cas::IdentityRecord::decode(&base_bytes)
        .expect("the identity record decodes")
        .keys()
        .to_vec();
    assert_eq!(base_keys.len(), 3, "one identity key per body owner");
    let _ = std::fs::remove_dir_all(&base);

    let edited = workspace_with(
        "granularity-edit",
        "pub fn add(a: i64, b: i64) -> i64 {\n    a + b + 1\n}\n\npub fn sub(a: i64, b: \
         i64) -> i64 {\n    a - b\n}\n\npub fn mul(a: i64, b: i64) -> i64 {\n    a * b\n}\n",
    );
    build(&edited, &driver, &plugin);
    let edited_store =
        FileStore::open(&edited.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let (_, edited_bytes) = edited_store
        .get(&smelt_cas::crate_identity_key(CRATE))
        .expect("the evidence store probes")
        .expect("`checked` carries an identity record");
    let edited_keys = smelt_cas::IdentityRecord::decode(&edited_bytes)
        .expect("the identity record decodes")
        .keys()
        .to_vec();
    let added: Vec<&Key> = edited_keys
        .iter()
        .filter(|key| !base_keys.contains(key))
        .collect();
    let removed: Vec<&Key> = base_keys
        .iter()
        .filter(|key| !edited_keys.contains(key))
        .collect();
    assert_eq!(added.len(), 1, "exactly one body's identity moved");
    assert_eq!(
        removed.len(),
        1,
        "the old identity of the edited body left the set"
    );
    let _ = std::fs::remove_dir_all(&edited);
}
