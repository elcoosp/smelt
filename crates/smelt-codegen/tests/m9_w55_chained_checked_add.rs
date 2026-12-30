//! W55 M1a (docs/ARCHITECTURE.md §5, Phase P13) — the chained checked-add
//! value path at fixture scale, the corpus mix shape through the REAL
//! plugin, quoted from the plan order:
//!
//! > "Acceptance: ... the W52 binding-table GOT ride still executes (probe
//! >  43, mix() through the GOT), run==build."
//!
//! and from the P13 execution ratchet's named red (the clause no prior
//! session ever reached):
//!
//! > "the forged mix returns 283 718 vs the generator's 280 600 (a
//! >  value-path defect in the chained checked-add lowering over
//! >  cross-crate calls at 3-call scale; every fixture-scale suite stays
//! >  green; the W51 differential covers single-check bodies)"
//!
//! The corpus's `mix()` is `dep_a::f000() + dep_b::f000() + dep_c::f000()`
//! — rustc lowers the chain as TWO `AddWithOverflow` tuples with the
//! first tuple's `.0` moved to a local that stays LIVE ACROSS THE THIRD
//! GOT CALL (`bb3: _1 = move _4.0; _5 = fc()`). The W51 differential
//! discipline ("the forged word equals the host's stock-semantics word",
//! through the W16 image link path) applies here to the chained shape the
//! W51 bodies never carried: a value minted by a checked add, held across
//! a cross-crate GOT call, read by the second checked add. The overflow
//! arm rides the W53 panic edge (the stock message class through the
//! GOT-indirect call, `catch_unwind` through the forged D-08 CFI frame).
//! The generator's operand magnitudes are the corpus's own (§4.3: the
//! operands stay far from overflow; the `mix_ov` body plants the one
//! overflow the corpus never draws).

#![feature(rustc_private)]
extern crate rustc_driver as rustc_driver_impl;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{FileStore, Ingot, Key, Store, Tag};
use smelt_driver::{BuildReport, BuildRequest, run_build};

/// The workspace target dir: the driver binary and the plugin dylib land
/// beside each other there (the `m9_w51` convention).
fn target_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root sits above the crate")
        .join("target/debug")
}

/// The `smelt-driver` binary, built on demand: the tests drive the real
/// coordinator edge (INV-07), which spawns real worker processes (the
/// `m9_w51` convention).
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

/// The plugin dylib this workspace built: always (re)built, cargo is a
/// no-op when fresh (the `m9_w51` convention).
fn plugin_dylib() -> PathBuf {
    let target = target_dir();
    let plugin = target.join(format!(
        "{}smelt_codegen{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    ));
    let root = target.parent().expect("target has a parent");
    let built = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["build", "-p", "smelt-codegen"])
        .current_dir(root)
        .status()
        .expect("the plugin builds");
    assert!(built.success(), "the plugin dylib builds");
    plugin
}

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-codegen-w55-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

/// One generated dependency crate: the §4.3 leaf shape (`let v = a OP b;`
/// then `v OP2 c`) or a planted big constant for the overflow arm. The
/// constants live in one place: the source text AND the expected values
/// derive from the same table (the corpus test's eval-from-source
/// discipline, at fixture scale).
fn dep_source(f000: &str, big: u64) -> String {
    format!("pub fn f000() -> u64 {{\n    {f000}\n}}\n\npub fn big() -> u64 {{\n    {big}\n}}\n")
}

/// The three dependencies' bodies and their stock values (the generator's
/// own bounds: the operands stay far from overflow, `*`/`+`/`^` only).
const DEP_A_F000: &str = "let v = 41 * 37;\n    v ^ 12";
const DEP_B_F000: &str = "let v = 73 + 29;\n    v * 11";
const DEP_C_F000: &str = "let v = 19 ^ 63;\n    v + 44";
/// The overflow arm's planted values: the FIRST chained add lands on 11
/// (no overflow, the flag clear), the SECOND overflows AFTER the third
/// GOT call returns — the chained shape's own edge. The values ride the
/// W53 differential's SIGNED edge (the core's `Op::AddOv` is the machine's
/// signed-overflow flag, the W51 contract the W53 pairs pinned): 11 +
/// `i64::MAX` flips the sign, the stock message class fires.
const DEP_A_BIG: u64 = 5;
const DEP_B_BIG: u64 = 6;
const DEP_C_BIG: u64 = i64::MAX as u64;

/// The chained crate's source: the corpus `mix()` shape, one call per DAG
/// edge, plus the overflow arm.
fn chained_source() -> String {
    "pub fn mix() -> u64 {\n    dep_a::f000() + dep_b::f000() + dep_c::f000()\n}\n\n\
     pub fn mix_ov() -> u64 {\n    dep_a::big() + dep_b::big() + dep_c::big()\n}\n"
        .to_owned()
}

/// The stock value of one dependency's `f000` (the generator's operands
/// are constants, so the host arithmetic is the stock comparator; the
/// corpus test's eval-from-source parse, at fixture scale).
fn dep_f000_value(source_f000: &str) -> u64 {
    let mut value = None;
    for line in source_f000.lines() {
        let line = line.trim();
        let rest = if let Some(rest) = line.strip_prefix("let v = ") {
            rest.trim_end_matches(';')
        } else if let Some(rest) = line.strip_prefix('v') {
            rest.trim()
        } else {
            continue;
        };
        let Some((lhs, op_byte, rhs)) = split_generator_op(rest) else {
            continue;
        };
        let left = if lhs.is_empty() {
            value.expect("the generator initializes v first")
        } else {
            lhs.parse::<u64>().expect("the left operand parses")
        };
        let right: u64 = rhs.trim().parse().expect("the right operand parses");
        value = Some(apply(op_byte, left, right));
    }
    value.expect("the leaf evaluates")
}

/// Split one generated statement rest at its op (`"41 * 37"` or `"^ 12"`):
/// the op whose left side is empty (the chained `v` read) or a bare
/// literal. Returns `(left, op, right)`.
fn split_generator_op(rest: &str) -> Option<(&str, char, &str)> {
    for op in ['*', '+', '^'] {
        if let Some((lhs, rhs)) = rest.split_once(op) {
            let lhs = lhs.trim();
            if lhs.is_empty() || lhs.parse::<u64>().is_ok() {
                return Some((lhs, op, rhs));
            }
        }
    }
    None
}

/// Apply one generator op — the wrapping forms keep the eval total (the
/// corpus test's `apply`, at fixture scale).
fn apply(op: char, left: u64, right: u64) -> u64 {
    match op {
        '*' => left.wrapping_mul(right),
        '+' => left.wrapping_add(right),
        '^' => left ^ right,
        other => panic!("the generator op `{other}` is one of *, +, ^"),
    }
}

/// The four-crate workspace (the §4.3 convention at fixture scale): three
/// dependency crates, one dependent, path deps, the lock resolved
/// offline. DEFAULT dev flags — the checked ops are the whole point.
fn workspace_chained(name: &str) -> PathBuf {
    let dir = scratch(name);
    for (crate_name, source) in [
        ("dep_a", dep_source(DEP_A_F000, DEP_A_BIG)),
        ("dep_b", dep_source(DEP_B_F000, DEP_B_BIG)),
        ("dep_c", dep_source(DEP_C_F000, DEP_C_BIG)),
    ] {
        let crate_dir = dir.join(crate_name);
        fs::create_dir_all(crate_dir.join("src")).expect("the dep crate creates");
        fs::write(
            crate_dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
            ),
        )
        .expect("the manifest writes");
        fs::write(crate_dir.join("src/lib.rs"), source).expect("the dep source writes");
    }
    let chained = dir.join("chained");
    fs::create_dir_all(chained.join("src")).expect("the chained crate creates");
    fs::write(
        chained.join("Cargo.toml"),
        "[package]\nname = \"chained\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\ndep_a = { path = \"../dep_a\" }\n\
         dep_b = { path = \"../dep_b\" }\n\
         dep_c = { path = \"../dep_c\" }\n",
    )
    .expect("the manifest writes");
    fs::write(chained.join("src/lib.rs"), chained_source()).expect("the chained source writes");
    fs::write(
        dir.join("Cargo.toml"),
        "[workspace]\nmembers = [\"dep_a\", \"dep_b\", \"dep_c\", \"chained\"]\nresolver = \"2\"\n",
    )
    .expect("the workspace manifest writes");
    let generated = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()))
        .args(["generate-lockfile", "--offline"])
        .current_dir(&dir)
        .status()
        .expect("the lockfile resolves");
    assert!(generated.success(), "the corpus lockfile resolves");
    dir
}

/// The DEFAULT dev flags (no `-Cdebug-assertions=no` — the checks are ON,
/// the `m9_w51` convention), two workers, the plugin attempt live.
fn build(root: &Path, driver: &Path, plugin: &Path) -> BuildReport {
    run_build(&BuildRequest {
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

/// The per-crate ingot index one session wrote (the `m9_w51` convention).
fn crate_ingots(store: &FileStore, name: &str) -> Vec<Ingot> {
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
            ingot
        })
        .collect()
}

/// The stable symbol id of one body owner (the `SYMBOL_LABEL` seam — the
/// first eight bytes of the domain-separated BLAKE3 over the
/// crate-qualified def path).
fn symbol_of(qualified: &str) -> u64 {
    let folded = Key::domain(smelt_codegen::forge::SYMBOL_LABEL, &[qualified.as_bytes()]);
    let raw: [u8; 8] = folded.as_bytes()[..8]
        .try_into()
        .expect("a 32-byte key has an 8-byte prefix");
    u64::from_le_bytes(raw)
}

/// The ingot whose header symbol names one body owner.
fn ingot_of<'a>(ingots: &'a [Ingot], qualified: &str) -> &'a Ingot {
    let symbol = symbol_of(qualified);
    ingots
        .iter()
        .find(|ingot| ingot.header().symbol == symbol)
        .unwrap_or_else(|| panic!("`{qualified}` is among the emitted ingots"))
}

/// Execute one linked body with the mini-ABI's no-argument signature on
/// the host's lane (the result arrives in `x0` on `AArch64`, `rax` on
/// x86-64).
fn call_words(handle: &smelt_cas::EntryHandle) -> u32 {
    if cfg!(target_arch = "aarch64") {
        handle.call_aarch64()
    } else {
        handle.call_x86_64()
    }
}

/// The chained checked-add differential (the M1a first failing test, the
/// acceptance's value clause at the corpus mix shape): the four-crate
/// workspace builds through the REAL driver + loaded plugin with every
/// unit covered, the four crates' ingots link into one image in
/// dependency order (the run path's crate-order discipline — the GOT
/// relocations patch against the dependencies' already-published
/// entries), and the forged `mix()` equals the stock `a + b + c` on the
/// generator-magnitude operand set. The overflow arm panics with the
/// stock message class through the W53 edge AFTER the third GOT call.
#[test]
fn the_chained_checked_add_survives_the_cross_crate_got_calls_value_identically() {
    let driver = driver_binary();
    let plugin = plugin_dylib();
    assert!(
        plugin.is_file(),
        "the plugin dylib builds: {}",
        plugin.display()
    );

    let dir = workspace_chained("mix-value");
    let report = build(&dir, &driver, &plugin);
    assert!(
        report.units.iter().all(|unit| unit.rebuilt),
        "every unit answers: {:?}",
        report.units
    );

    let evidence =
        FileStore::open(&dir.join("target/smelt/fallbacks.cas")).expect("the evidence store opens");
    let dep_a = crate_ingots(&evidence, "dep_a");
    let dep_b = crate_ingots(&evidence, "dep_b");
    let dep_c = crate_ingots(&evidence, "dep_c");
    let chained = crate_ingots(&evidence, "chained");
    assert_eq!(
        chained.len(),
        2,
        "chained emits exactly its two bodies (mix, mix_ov)"
    );

    // The stock comparator: the generator's own values (the corpus test's
    // eval-from-source discipline, at fixture scale).
    let fa = dep_f000_value(DEP_A_F000);
    let fb = dep_f000_value(DEP_B_F000);
    let fc = dep_f000_value(DEP_C_F000);
    let expected_mix =
        u32::try_from(fa.wrapping_add(fb).wrapping_add(fc)).expect("the mix value fits u32");
    assert_ne!(
        fa, 0_u64,
        "the operand set carries the generator's own magnitudes"
    );

    // The image link path (the W51 differential's executor, the corpus
    // ride's crate-order discipline): deps first, the dependent last, the
    // panic extern reserved before any link (the overflow edges patch
    // through its GOT entry).
    let mut image = smelt_cas::Image::dual_mapped(smelt_cas::ImagePlan::dev())
        .expect("the dual-map W^X image opens")
        // The executing lane's dialect: the ingots are emitted for the host.
        .with_isa(smelt_image::host_isa());
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .expect("the panic symbol's GOT entry reserves");
    for (name, ingots) in [
        ("dep_a", &dep_a),
        ("dep_b", &dep_b),
        ("dep_c", &dep_c),
        ("chained", &chained),
    ] {
        for ingot in ingots {
            image
                .link(ingot)
                .unwrap_or_else(|error| panic!("{name}'s ingot links: {error:?}"));
        }
    }

    // The value leg: the chained mix through the GOT calls answers the
    // stock word. A second generator-magnitude set would repeat the same
    // shape; the single chained body IS the corpus shape (one mix per
    // crate), so the corpus's own magnitudes ride the corpus leg.
    let handle = image
        .entry_handle(symbol_of("chained::mix"))
        .unwrap_or_else(|error| panic!("mix's entry resolves: {error:?}"));
    assert_eq!(
        call_words(&handle),
        expected_mix,
        "the forged chained::mix answers the stock value across the three GOT calls \
         (the P13 named red, fixture scale)"
    );

    // The overflow arm: `dep_a::big() + dep_b::big()` lands on 11, the
    // u64::MAX, the SECOND chained add overflows AFTER the third GOT call
    // returns — the stock message class through the W53 edge, caught
    // through the forged D-08 CFI frame (the W53 differential's own
    // executor seams).
    smelt_image::bind_stock_panic(&mut image).expect("the stock panic body binds");
    smelt_image::register_ingot_unwind(&image, ingot_of(&chained, "chained::mix_ov"))
        .expect("the mix_ov CFI chain registers");
    let ov_handle = image
        .entry_handle(symbol_of("chained::mix_ov"))
        .expect("the mix_ov entry resolves");
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call_words(&ov_handle)));
    let payload = outcome
        .err()
        .unwrap_or_else(|| panic!("the overflowing mix_ov returned instead of panicking"));
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .expect("the mix_ov panic payload is a string");
    assert_eq!(
        message, "attempt to add with overflow",
        "the chained overflow panics with the stock message class through the W53 edge"
    );

    let _ = fs::remove_dir_all(&dir);
}
