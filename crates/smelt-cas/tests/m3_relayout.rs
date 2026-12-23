//! M3 acceptance tests: the §2.5.5 slot-overflow relayout.
//!
//! Pinned verbatim from `docs/ARCHITECTURE.md`:
//!
//! §2.5.5 "Slot overflow relayout":
//! > "If a function outgrows its slot, peregrine re-lays-out the image
//! >  (relocates the oversized function to a fresh slot, updates its GOT
//! >  entry, re-publishes). Rare; never on the common 1-line path.
//! >  Beyond relayout's reach → full peregrine release link."
//!
//! §3.5 "Slot overflows":
//! > "Handled by §2.5.5 relayout; beyond that, a full peregrine release link."
//!
//! The image runtime places every version in a fresh `.text` slot from a bump
//! cursor and never reclaims the superseded ones, so a hot patch into an
//! exhausted region is today refused with [`Error::Full`] instead of
//! re-laying-out the image around the live bindings. These tests pin the
//! plan's acceptance criterion: the exhaustion itself is handled by relayout —
//! dead slots reclaimed, live functions relocated, GOT entries updated and
//! re-published — and [`Error::Full`] is reserved for the state beyond
//! relayout's reach, the full-release-link handoff.

use smelt_cas::{
    Error, GOT_ENTRY_BYTES, Image, ImagePlan, Ingot, IngotBuilder, Key, Reloc, RelocKind,
    Violation, aarch64, drive_relayout, planted_relayout_stale_publish, relayout_schedule,
};

/// Six-byte fixture: `mov eax, imm32; ret`, so the served immediate
/// identifies the exact version observed.
const FIXTURE_LEN: usize = 6;

/// The symbols the schedule binds, one per granule.
const SYMBOLS: [u64; 8] = [0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8];

/// The version word a `(symbol, generation)` fixture serves: the symbol in
/// the high byte, the generation in the low byte, so a stale or cross-wired
/// read is always distinguishable.
fn version(symbol: u64, generation: u8) -> u32 {
    (u32::try_from(symbol).expect("symbol fits u32") << 8) | u32::from(generation)
}

/// The fixture ingot for `(symbol, generation)`.
fn fixture(symbol: u64, generation: u8) -> Ingot {
    let version = version(symbol, generation);
    let imm = version.to_le_bytes();
    let key = Key::domain(
        "smelt relayout test",
        &[&symbol.to_le_bytes(), &[generation]],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.finish().expect("fixture must build")
}

/// The version a fixture's code bytes serve, from the `mov eax, imm32`
/// immediate.
fn version_of(code: &[u8]) -> u32 {
    u32::from_le_bytes([code[1], code[2], code[3], code[4]])
}

/// The served version of `symbol` through its GOT entry: load-acquire the
/// entry (§2.5.4 "Consumers load-acquire") and read the slot's bytes.
fn served(image: &Image, symbol: u64) -> u32 {
    let addr = image.entry(symbol).expect("the symbol is bound");
    let code = image
        .code_at(addr, FIXTURE_LEN)
        .expect("the entry addresses mapped bytes");
    version_of(code)
}

/// Eight live 64-byte granules exhaust the slots region, so the schedule
/// drives exactly the two §2.5.5 states: exhaustion handled by relayout, and
/// the beyond-relayout's-reach handoff.
fn relayout_plan() -> ImagePlan {
    ImagePlan {
        slots: 512,
        rodata: 256,
        got_entries: 16,
        data: 64,
        unwind: 256,
    }
}

/// §2.5.5 acceptance: a hot patch into an exhausted slots region succeeds via
/// relayout — the dead slot is reclaimed, every live function keeps serving
/// its published version through its GOT entry — and a later link relayouts
/// again; [`Error::Full`] arrives only beyond relayout's reach (§3.5).
#[test]
fn slot_exhaustion_relayouts_and_every_symbol_serves_its_version() {
    let mut image = Image::in_memory(relayout_plan()).expect("the plan fits a usize");

    // Seven versions occupy seven granules; the cursor rests at 448 of 512.
    for &symbol in &SYMBOLS[..7] {
        image
            .link(&fixture(symbol, 1))
            .expect("the region holds seven granules");
    }

    // The eighth granule goes to A's second version; the region is now full.
    image
        .hot_patch(SYMBOLS[0], &fixture(SYMBOLS[0], 2))
        .expect("the last granule is free");
    assert_eq!(served(&image, SYMBOLS[0]), version(SYMBOLS[0], 2));

    // §2.5.5: the exhausted region relayouts around the live bindings —
    // A's first version is dead and its granule is reclaimed — so B's hot
    // patch places a fresh slot instead of refusing with `Error::Full`.
    let patched = image
        .hot_patch(SYMBOLS[1], &fixture(SYMBOLS[1], 2))
        .expect("relayout reclaims the dead slot");
    assert_eq!(
        image.entry(SYMBOLS[1]).expect("bound"),
        patched.slot_addr,
        "the GOT entry names the fresh slot"
    );

    // Every symbol still serves its published version through its entry.
    assert_eq!(served(&image, SYMBOLS[0]), version(SYMBOLS[0], 2));
    assert_eq!(served(&image, SYMBOLS[1]), version(SYMBOLS[1], 2));
    for &symbol in &SYMBOLS[2..7] {
        assert_eq!(served(&image, symbol), version(symbol, 1));
    }

    // A new symbol relayouts again: B's superseded slot is now the dead one.
    image
        .link(&fixture(SYMBOLS[7], 1))
        .expect("the second relayout frees a granule");
    assert_eq!(served(&image, SYMBOLS[7]), version(SYMBOLS[7], 1));
    for &symbol in &SYMBOLS[..2] {
        assert_eq!(served(&image, symbol), version(symbol, 2));
    }
    for &symbol in &SYMBOLS[2..7] {
        assert_eq!(served(&image, symbol), version(symbol, 1));
    }

    // Beyond relayout's reach (§3.5): all eight granules are live, so an
    // eleventh placement hands off to the full peregrine release link — the
    // honest `Error::Full`.
    let err = image
        .hot_patch(SYMBOLS[7], &fixture(SYMBOLS[7], 2))
        .expect_err("the live set fills the region");
    assert_eq!(err, Error::Full);
}

/// The caller fixture for the re-patch identity check: a 16-byte body whose
/// first 12 bytes the §2.5.3 GOT trampoline overwrites, with one `Bl`
/// relocation naming the callee.
fn caller(symbol: u64, generation: u8, callee: u64) -> Ingot {
    let version = version(symbol, generation);
    let imm = version.to_le_bytes();
    let key = Key::domain(
        "smelt relayout test",
        &[&symbol.to_le_bytes(), &[generation]],
    );
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    let mut code = vec![0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3];
    code.extend_from_slice(&[0x90; 10]);
    builder.code(&code);
    builder.reloc(Reloc::new(0, RelocKind::Bl, callee));
    builder.finish().expect("fixture must build")
}

/// The oracle holds the §2.5.5 relayout schedule: a region exhausted by two
/// superseded versions re-lays-out around the live set, and every symbol —
/// moved or not — serves its published version through an up-to-date entry.
#[test]
fn the_relayout_schedule_drives_clean() {
    let report = drive_relayout(&relayout_schedule());
    assert!(
        report.violations.is_empty(),
        "an honest relayout drives clean: {:?}",
        report.violations
    );
}

/// The §3.7 planted-bug control: a relayout that relocates functions but
/// skips their GOT re-publish is caught — the entries still name the
/// superseded slots, so the oracle reports `StaleBinding` and, through the
/// stale entries, served bytes nobody published.
#[test]
fn a_stale_relayout_publish_is_caught() {
    let report = planted_relayout_stale_publish();
    assert!(
        report
            .violations
            .iter()
            .filter(|v| **v == Violation::StaleBinding)
            .count()
            >= 1,
        "the stale entries are flagged: {:?}",
        report.violations
    );
    assert!(
        report
            .violations
            .iter()
            .filter(|v| **v == Violation::WrongBytes)
            .count()
            >= 1,
        "the stale entries serve unpublished bytes: {:?}",
        report.violations
    );
}

/// §2.5.5 re-patch identity: a relocated caller's call-site bytes equal the
/// exact §2.5.3 trampoline encoding for the *new* site and the callee's
/// unchanged GOT entry — the relocation is re-patched, not copied stale.
#[test]
fn a_relocated_call_site_is_repatched_against_its_new_address() {
    const CALLEE: u64 = 0xC1;
    const CALLER: u64 = 0xC2;
    let plan = relayout_plan();
    let mut image = Image::in_memory(plan).expect("the plan fits a usize");

    image.link(&fixture(CALLEE, 1)).expect("granule 0");
    image.link(&caller(CALLER, 1, CALLEE)).expect("granule 1");
    image
        .hot_patch(CALLEE, &fixture(CALLEE, 2))
        .expect("granule 2");
    image
        .hot_patch(CALLER, &caller(CALLER, 2, CALLEE))
        .expect("granule 3");
    // Four fillers exhaust the region; two granules are dead.
    for symbol in [0xC3_u64, 0xC4, 0xC5, 0xC6] {
        image.link(&fixture(symbol, 1)).expect("granule");
    }

    // §2.5.5: this hot patch relayouts — the live set compacts down, and the
    // caller's third version lands in the space the relayout freed. The
    // entry names the fresh slot.
    let moved = image
        .hot_patch(CALLER, &caller(CALLER, 3, CALLEE))
        .expect("relayout reclaims the dead granules");
    assert_eq!(
        image.entry(CALLER).expect("bound"),
        moved.slot_addr,
        "the entry names the fresh slot"
    );

    // The callee's GOT entry is unchanged (append-only GOT): the re-patched
    // trampoline targets the same entry from the caller's new site.
    let callee = image.binding(CALLEE).expect("bound");
    let got_addr = Image::got_base_of(&plan)
        + u64::try_from(callee.got_entry * GOT_ENTRY_BYTES).expect("entry fits u64");
    let site = moved.slot_addr;
    let expected: Vec<u8> = [
        aarch64::adrp(16, site, got_addr),
        aarch64::ldr(16, 16, u32::try_from((got_addr & 0xFFF) / 8).unwrap_or(0)),
        aarch64::blr(16),
    ]
    .iter()
    .flat_map(|word| word.to_le_bytes())
    .collect();
    let actual = image.code_at(site, 12).expect("the moved slot is mapped");
    assert_eq!(actual, expected, "the trampoline is re-encoded in place");

    // The re-patched trampoline is the caller's observable identity (its
    // first 12 bytes are the call site), and the callee still serves its
    // published version.
    assert_eq!(served(&image, CALLEE), version(CALLEE, 2));
}
