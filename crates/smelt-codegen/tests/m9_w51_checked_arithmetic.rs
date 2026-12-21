//! W51 slice 1 acceptance (`docs/ARCHITECTURE.md` §5, Phase P10 authoring):
//!
//! > "**W51 · D-04 subset v2 — overflow-checked integer arithmetic on the
//! >  real MIR path · L · crates: smelt-codegen (forge.rs emitter,
//! >  backend.rs, identity.rs) + smelt-cas (the Forge SSA/inst/encoder
//! >  core) · deps: W12, W46.**
//! >  Plan ground: §2.4.3 "The subset grows by explicit sub-orders, never
//! >  silently"; D-04; R5. Measured residual: the W45/W50 CORPUS-50 plugin
//! >  warm row records **0/20 Forge coverage** at DEFAULT dev flags — "the
//! >  generated leaf's checked_add bodies refuse the D-04 v1 subset".
//! >  The refusal site is forge.rs::emit_rvalue's BinOp arm."
//! >  Acceptance (slice 1): "checked Add/Sub/Mul + the overflow Assert
//! >  edge lower to Forge insts and a fixture crate's bodies emit ingots
//! >  that execute value-correctly via the W16 image link path, planted
//! >  control fires."
//!
//! The fixture crate rides the REAL coordinator edge (INV-07): the driver
//! spawns the workers, the workers load the real `-Zcodegen-backend`
//! dylib, and the plugin's `codegen_crate` attempts the emit at DEFAULT
//! dev flags — no `-Cdebug-assertions=no`, the very flag the W12 arm
//! needed because checked arithmetic sat outside the v1 subset. The
//! executed bodies are compared value-for-value against the host's stock
//! semantics (differential control), the overflow edge must TRAP — the
//! planted wrapping-instead-of-checked encoding would return the wrapped
//! word and exit 0, which the child-process control catches — and the
//! `^` bodies stay refused (the growth never widens silently, R5).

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

/// The checked-arithmetic fixture crate the W51 slice plants into the
/// two-crate workspace copy: three two-argument word bodies whose default
/// dev-flag MIR is exactly the shape §2.4.3 v1 refused — the
/// `AddWithOverflow`/`SubWithOverflow`/`MulWithOverflow` tuple + the
/// `!(_N.1)` overflow assert chain.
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

/// The still-refused control body: `/` is `BinOp::Div`, outside the v2
/// subset (the core encodes no divide) — the growth is explicit, never
/// silent (§2.4.3, R5). (`^` joined the subset with W51 — the corpus
/// leaf's second-op bodies carry it — so the refused control must be a
/// genuinely uncovered op.)
const DIV_LIB: &str = "pub fn div(a: u64, b: u64) -> u64 {\n    a / b\n}\n";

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
    target_dir().join(format!("{}smelt_codegen.so", std::env::consts::DLL_PREFIX))
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w51-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// The two-crate workspace copy with `extra` planted beside liba/libb:
/// the W51 fixture rides the same real workspace the W12 acceptance
/// builds, so the plugin attempt walks the genuine coordinator path.
fn workspace_with(name: &str, extra: &str, lib: &str) -> PathBuf {
    let dir = scratch(name);
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/smelt/fixtures/two_crate");
    copy_tree(&fixture, &dir);
    std::fs::create_dir_all(dir.join(extra).join("src")).expect("the fixture crate creates");
    std::fs::write(
        dir.join(extra).join("Cargo.toml"),
        format!("[package]\nname = \"{extra}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
    )
    .expect("the manifest writes");
    std::fs::write(dir.join(extra).join("src").join("lib.rs"), lib).expect("the lib source writes");
    let members = std::fs::read_to_string(dir.join("Cargo.toml")).expect("the workspace reads");
    std::fs::write(
        dir.join("Cargo.toml"),
        members.replace(
            "members = [\"liba\", \"libb\"]",
            &format!("members = [\"liba\", \"libb\", \"{extra}\"]"),
        ),
    )
    .expect("the workspace members update");
    let lock = std::fs::read_to_string(dir.join("Cargo.lock")).expect("the lock reads");
    std::fs::write(
        dir.join("Cargo.lock"),
        format!("{lock}\n[[package]]\nname = \"{extra}\"\nversion = \"0.1.0\"\n"),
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

/// The DEFAULT dev flags: no `-Cdebug-assertions=no` — the checks are ON,
/// which is the whole point of the sub-order (the W45/W50 rows measured
/// 0/20 coverage at exactly these flags).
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

/// The identity record a W10b session derived for one crate.
fn identity_of(store: &FileStore, name: &str) -> smelt_cas::IdentityRecord {
    let (_, bytes) = store
        .get(&smelt_cas::crate_identity_key(name))
        .expect("the evidence store probes")
        .unwrap_or_else(|| panic!("`{name}` carries an identity record"));
    smelt_cas::IdentityRecord::decode(&bytes).expect("the identity record decodes")
}

/// The stable symbol id of one body owner (`smelt_codegen::forge`
/// `SYMBOL_LABEL` seam — the first eight bytes of the domain-separated
/// BLAKE3 over the crate-qualified def path). The ingot header carries it,
/// so the test names the body it executes without any name-based key
/// (INV-04 governs keys, not link symbols).
fn symbol_of(qualified: &str) -> u64 {
    let folded = Key::domain(smelt_codegen::forge::SYMBOL_LABEL, &[qualified.as_bytes()]);
    let raw: [u8; 8] = folded.as_bytes()[..8]
        .try_into()
        .expect("a 32-byte key has an 8-byte prefix");
    u64::from_le_bytes(raw)
}

/// The default-flag W51 slice-1 acceptance, the whole loop through the
/// real plugin: the checked crate EMITS (no fallback), the covered-emit
/// record lands (W46's telemetry), the ingots link into the W16 image,
/// and the executed words are value-identical to the host's stock
/// semantics on every covered pair.
#[test]
fn checked_bodies_emit_ingots_and_execute_value_identically() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );

    let dir = workspace_with("acceptance", "checked", CHECKED_LIB);
    let report = build(&dir, &driver, &plugin);
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "every unit answers: {:?}",
        report.units
    );

    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let ingots = crate_ingots(&evidence, "checked");
    assert_eq!(
        ingots.len(),
        3,
        "one ingot per covered body owner of `checked` (add/sub/mul)"
    );
    // The W46 covered-emit record lands for the covered crate (the
    // acceptance's telemetry clause — the vouch the warm path consumes).
    let (covered_tag, _) = evidence
        .get(&smelt_cas::covered_emit_key("checked"))
        .expect("the evidence store probes")
        .expect("the covered-emit record for `checked` exists");
    assert!(
        matches!(Tag::unpack(covered_tag), Some((Tag::CoveredEmit, _))),
        "the covered-emit record carries the CoveredEmit tag"
    );

    // The overflow edge is INSIDE the encoded words: SETO (0F 90) and the
    // MOVZX (0F B6) fold the flag; the check's UD2 (0F 0B) is the trap.
    let add_symbol = symbol_of("checked::add");
    let add_ingot = &ingots
        .iter()
        .find(|(_, ingot)| ingot.header().symbol == add_symbol)
        .expect("the add body's symbol names exactly one emitted ingot")
        .1;
    let code = add_ingot.code();
    assert!(
        code.windows(2).any(|w| w == [0x0F, 0x90]),
        "the add body encodes the overflow flag (SETO)"
    );
    assert!(
        code.windows(2).any(|w| w == [0x0F, 0xB6]),
        "the flag word materializes as 0/1 (MOVZX)"
    );
    // W53: the overflow edge calls the stock panic body through the
    // GOT-indirect seam — the W51 trap is replaced, never a silent wrap.
    assert!(
        code.windows(2).any(|w| w == [0xFF, 0x15]),
        "the overflow edge encodes the GOT-indirect call to the stock panic body"
    );
    assert!(
        !code.windows(2).any(|w| w == [0x0F, 0x0B]),
        "the overflow edge no longer traps (the W51 UD2 deviation is closed)"
    );

    // The differential execution: every covered pair through the W16
    // image link path, the forged word against the host's stock word.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    execute_value_identically(&ingots);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The link-and-execute loop: all three bodies link into one image and
/// execute through their symbols; the forged words equal the host's
/// stock-semantics words (differential control, the acceptance's
/// "value-identical on the covered bodies").
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn execute_value_identically(ingots: &[(Key, Ingot)]) {
    let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
        .expect("the dual-map W^X image opens on Linux");
    // The W53 panic seam: the covered bodies' overflow edges call the
    // stock panic body through the foreign symbol's GOT entry — reserved
    // before any link (pending; the differential pairs never take the
    // edge, so the entry stays unfilled here).
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .expect("the panic symbol's GOT entry reserves");
    for (_, ingot) in ingots {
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
        (i64::MIN + 1, -1),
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
            handle("checked::add").call_x86_64_words(a.cast_unsigned(), b.cast_unsigned()),
            add_stock(a, b).cast_unsigned(),
            "the forged add is value-identical to stock on ({a}, {b})"
        );
        assert_eq!(
            handle("checked::sub").call_x86_64_words(a.cast_unsigned(), b.cast_unsigned()),
            sub_stock(a, b).cast_unsigned(),
            "the forged sub is value-identical to stock on ({a}, {b})"
        );
        assert_eq!(
            handle("checked::mul").call_x86_64_words(a.cast_unsigned(), b.cast_unsigned()),
            mul_stock(a, b).cast_unsigned(),
            "the forged mul is value-identical to stock on ({a}, {b})"
        );
    }
}

/// The host's stock `a + b` on pairs that cannot overflow (the guard the
/// differential pairs ride — checked wrapping helpers are nightly-stable
/// only for the wrapping forms, and the fixture's own semantics ARE
/// checked).
fn add_stock(a: i64, b: i64) -> i64 {
    assert!(
        a.checked_add(b).is_some(),
        "the differential pair must not overflow"
    );
    a + b
}

fn sub_stock(a: i64, b: i64) -> i64 {
    assert!(
        a.checked_sub(b).is_some(),
        "the differential pair must not overflow"
    );
    a - b
}

fn mul_stock(a: i64, b: i64) -> i64 {
    assert!(
        a.checked_mul(b).is_some(),
        "the differential pair must not overflow"
    );
    a * b
}

/// The planted-wrapping control, run in a child process because the
/// honest overflow edge KILLS the executor (the trap). `SMELT_W51_TRAP`
/// names the op the child executes with an overflowing pair; the child
/// rebuilds the fixture through the real driver, links the body, and
/// executes — stock semantics would panic ("attempt to add with
/// overflow"), the honest Forge encoding traps (SIGILL), and a planted
/// wrapping-instead-of-checked encoding would RETURN the wrapped word and
/// exit 0. The parent asserts the signal death.
/// The W53 differential `should_panic` leg (the SIGILL trap control
/// replaced): the overflow arms panic with the stock message class
/// through the linked image — the panics are CATCHABLE (stock semantics),
/// so the leg runs in-process under `catch_unwind`. A planted
/// wrapping-instead-of-checked encoding would return the wrapped word and
/// the catch would see `Ok`, which fails the leg.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn the_overflow_edge_panics_with_the_stock_message() {
    use std::panic::AssertUnwindSafe;
    let driver = driver_binary();
    let plugin = plugin_dylib();
    for (op, a, b, expected) in [
        ("add", i64::MAX, 1, "attempt to add with overflow"),
        ("sub", i64::MIN, 1, "attempt to subtract with overflow"),
        ("mul", (1_i64 << 31), (1_i64 << 33), "attempt to multiply with overflow"),
    ] {
        let dir = workspace_with(&format!("panic-{op}"), "checked", CHECKED_LIB);
        build(&dir, &driver, &plugin);
        let evidence = FileStore::open(&dir.join("target/smelt/fallbacks.cas"))
            .expect("the evidence store opens");
        let ingots = crate_ingots(&evidence, "checked");
        let symbol = symbol_of(&format!("checked::{op}"));
        let ingot = &ingots
            .iter()
            .find(|(_, ingot)| ingot.header().symbol == symbol)
            .expect("the body's ingot is in the index")
            .1;
        let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
            .expect("the dual-map image opens");
        image
            .reserve_extern(smelt_cas::panic_extern_symbol())
            .expect("the panic symbol reserves");
        image.link(ingot).expect("the body links");
        image
            .bind_extern(smelt_cas::panic_extern_symbol(), stock_panic_address())
            .expect("the stock panic body binds");
        // The D-08 walkability: the emitter's CFI chain rides the ingot's
        // unwind region; patch the frame address and register it.
        let binding = image.binding(symbol).expect("the binding answers");
        let mut chain = ingot.unwind().to_vec();
        assert!(chain.len() >= 48, "the emitter composed the CFI chain");
        chain[24..32].copy_from_slice(&binding.slot_addr.to_le_bytes());
        let words = chain.len().div_ceil(8);
        let storage: &'static mut [u64] = Box::leak(vec![0_u64; words].into_boxed_slice());
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(storage.as_mut_ptr().cast::<u8>(), words * 8)
        };
        bytes[..chain.len()].copy_from_slice(&chain);
        // The D-08 host seam, declared locally (the registration the walk
        // through the forged frame needs).
        unsafe extern "C" {
            fn __register_frame(begin: *const u8);
        }
        unsafe { __register_frame(bytes.as_ptr()) };

        let handle = image
            .entry_handle(symbol)
            .expect("the body published through the GOT");
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
            handle.call_x86_64_words(a.cast_unsigned(), b.cast_unsigned())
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
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The stock panic body's address in this process (the mangled-name
/// linkage the W53 executor seam derives).
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[repr(C)]
struct StockLocation {
    file_ptr: *const u8,
    file_len: u64,
    line: u32,
    col: u32,
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe extern "Rust" {
    #[link_name = "_RNvNtCshASGq61UpBG_4core9panicking5panic"]
    fn stock_panic(msg_ptr: *const u8, msg_len: usize, location: *const StockLocation) -> !;
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn stock_panic_address() -> u64 {
    let pointer: unsafe extern "Rust" fn(*const u8, usize, *const StockLocation) -> ! = stock_panic;
    pointer as *const () as usize as u64
}

/// §3.6 invariant 3 at the v2 subset: two fresh default-flag builds of the
/// same content emit byte-identical ingots under the same compile keys
/// (the new MIR shapes normalize through the same identity derivation).
#[test]
fn build_twice_emits_byte_identical_ingots_at_default_flags() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let first = workspace_with("identity-first", "checked", CHECKED_LIB);
    build(&first, &driver, &plugin);
    let first_store =
        FileStore::open(&first.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let first_ingots = crate_ingots(&first_store, "checked");

    let second = workspace_with("identity-second", "checked", CHECKED_LIB);
    build(&second, &driver, &plugin);
    let second_store =
        FileStore::open(&second.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let second_ingots = crate_ingots(&second_store, "checked");

    assert_eq!(
        first_ingots, second_ingots,
        "two derivations of the same content emit the same records (INV-03)"
    );
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}

/// INV-04 granularity at the v2 subset: a comment-only edit compiles
/// nothing (the identity keys are unchanged — the same derivation), and a
/// body edit changes exactly its own key (the other bodies' keys hold).
#[test]
fn a_comment_edit_compiles_nothing_and_a_body_edit_changes_exactly_its_key() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let base = workspace_with("granularity-base", "checked", CHECKED_LIB);
    build(&base, &driver, &plugin);
    let base_store =
        FileStore::open(&base.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let base_keys = identity_of(&base_store, "checked").keys().to_vec();
    assert_eq!(base_keys.len(), 3, "one identity key per body owner");
    let _ = std::fs::remove_dir_all(&base);

    // The comment-only edit: the source bytes move, the MIR does not.
    let commented = workspace_with(
        "granularity-comment",
        "checked",
        &format!("// corpus pad comment\n{CHECKED_LIB}"),
    );
    build(&commented, &driver, &plugin);
    let comment_store =
        FileStore::open(&commented.join("target/smelt/fallbacks.cas")).expect("the store opens");
    assert_eq!(
        identity_of(&comment_store, "checked").keys().to_vec(),
        base_keys,
        "a comment edit compiles nothing: the same body identities derive (INV-04)"
    );
    let _ = std::fs::remove_dir_all(&commented);

    // The body edit: `add` grows one checked op — exactly its key moves.
    let edited = workspace_with(
        "granularity-edit",
        "checked",
        "pub fn add(a: i64, b: i64) -> i64 {\n    a + b + 1\n}\n\npub fn sub(a: i64, \
         b: i64) -> i64 {\n    a - b\n}\n\npub fn mul(a: i64, b: i64) -> i64 {\n    a * \
         b\n}\n",
    );
    build(&edited, &driver, &plugin);
    let edited_store =
        FileStore::open(&edited.join("target/smelt/fallbacks.cas")).expect("the store opens");
    let edited_keys = identity_of(&edited_store, "checked").keys().to_vec();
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

/// The growth stays explicit (§2.4.3, R5): a `^` body is still outside the
/// subset — the crate falls back whole with a recorded reason and emits no
/// ingots, while the workspace's forge-compatible neighbours still emit.
#[test]
fn a_div_body_still_falls_back_the_whole_crate() {
    let driver = driver_binary();
    let plugin = plugin_dylib();

    let dir = workspace_with("control", "checked", DIV_LIB);
    let report = build(&dir, &driver, &plugin);
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "every unit answers, stock included: {:?}",
        report.units
    );
    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    assert!(
        smelt_codegen::handle::fallback_recorded_at(&evidence, "checked"),
        "the still-refused body records its fallback reason (§2.4.5)"
    );
    assert!(
        evidence
            .get(&smelt_cas::crate_ingot_index_key("checked"))
            .expect("the evidence store probes")
            .is_none(),
        "a crate with an uncovered body emits no ingots (never a partial crate)"
    );
    assert!(
        evidence
            .get(&smelt_cas::covered_emit_key("checked"))
            .expect("the evidence store probes")
            .is_none(),
        "a fallen-back crate carries no covered-emit vouch"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
