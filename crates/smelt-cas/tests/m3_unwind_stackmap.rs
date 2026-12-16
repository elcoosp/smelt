//! M3 acceptance tests: the §2.5.6 unwind + stackmap sections.
//!
//! Pinned verbatim from `docs/ARCHITECTURE.md`:
//!
//! §2.5.6 "Ingot record + zero-copy link":
//! > "Emit `IngotHeader + code + Reloc[] + rodata + unwind + stackmap` into
//! >  the CAS (§2.5.6)."
//! > "**Link (dev):** ... append rodata → append GOT entry → register
//! >  unwind."
//!
//! §2.5.1 "The 2 GiB virtual memory map (dev image, slotted)" reserves the
//! `.data/.bss` (`0x6400_0000`) and unwind/stackmap (`0x7400_0000`) regions;
//! the record today emits only `IngotHeader + code + Reloc[] + rodata` — the
//! header's unwind/stackmap length and offset fields are zero-filled (the
//! builder hardcodes them) and the parser would reject a record that carried
//! the sections. These tests pin the full §2.5.6 emission: the ingot record
//! carries the unwind table and the stack map, the image layout reserves the
//! plan's regions in the §2.5.1 order, and the dev link registers each
//! version's unwind and stackmap bytes at an address the runtime can
//! observe.

use smelt_cas::{Image, ImagePlan, Ingot, IngotBuilder, Key};

/// The fixture's unwind-table bytes: four bytes identifying the version.
const UNWIND_LEN: usize = 4;
/// The fixture's stack-map bytes: two bytes identifying the version.
const STACKMAP_LEN: usize = 2;

/// An ingot whose record carries a small unwind table and stack map, both
/// encoding the fixture's identity.
fn mapped_fixture(symbol: u64) -> Ingot {
    let identity = u32::try_from(symbol).expect("symbol fits u32");
    let key = Key::domain("smelt unwind test", &[&symbol.to_le_bytes()]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&[0xB8, 0, 0, 0, 0, 0xC3]);
    builder.unwind(&identity.to_le_bytes());
    builder.stackmap(&identity.to_le_bytes()[..2]);
    builder.finish().expect("fixture must build")
}

/// §2.5.6 emission: the record is `IngotHeader + code + Reloc[] + rodata +
/// unwind + stackmap`, the header's length and offset fields agree with the
/// tiling, and the record reopens byte-identical through the CAS round trip.
#[test]
fn the_record_carries_unwind_and_stackmap_in_the_plan_tiling() {
    let fixture = mapped_fixture(0x11);
    let header = fixture.header();

    // The tiling: the sections follow the rodata in the plan's order.
    let code_len = usize::try_from(header.code_len).expect("fits usize");
    let reloc_span = usize::try_from(header.reloc_count * 16).expect("fits usize");
    let rodata_len = usize::try_from(header.rodata_len).expect("fits usize");
    assert_eq!(
        usize::try_from(header.unwind_off).expect("fits usize"),
        128 + code_len + reloc_span + rodata_len,
        "the unwind table follows the rodata"
    );
    assert_eq!(
        usize::try_from(header.stackmap_off).expect("fits usize"),
        usize::try_from(header.unwind_off).expect("fits usize")
            + usize::try_from(header.unwind_len).expect("fits usize"),
        "the stack map follows the unwind table"
    );
    assert_eq!(
        usize::try_from(header.unwind_len).expect("fits usize"),
        UNWIND_LEN
    );
    assert_eq!(
        usize::try_from(header.stackmap_len).expect("fits usize"),
        STACKMAP_LEN
    );

    // The serialized form carries every section, in the plan's order.
    let bytes = fixture.to_bytes();
    let unwind_off = usize::try_from(header.unwind_off).expect("fits usize");
    let stackmap_off = usize::try_from(header.stackmap_off).expect("fits usize");
    assert_eq!(
        bytes.len(),
        stackmap_off + STACKMAP_LEN,
        "the record ends at the stack map"
    );
    assert_eq!(
        &bytes[unwind_off..unwind_off + UNWIND_LEN],
        &0x11_u32.to_le_bytes(),
        "the unwind bytes are the fixture's"
    );
    assert_eq!(
        &bytes[stackmap_off..stackmap_off + STACKMAP_LEN],
        &0x11_u32.to_le_bytes()[..2],
        "the stack-map bytes are the fixture's"
    );

    // The record reopens byte-identical with its sections intact.
    let reopened = Ingot::from_bytes(&bytes).expect("the record verifies");
    assert_eq!(reopened, fixture);
    assert_eq!(reopened.unwind(), fixture.unwind());
    assert_eq!(reopened.stackmap(), fixture.stackmap());
}

/// A record whose sections do not tile — a stack map that claims a different
/// offset than the unwind table's end — is rejected, never served (§3.6
/// invariant 5: recovery returns committed values or absence, never wrong
/// bytes).
#[test]
fn a_nontiling_record_is_rejected() {
    let fixture = mapped_fixture(0x12);
    let mut bytes = fixture.to_bytes();
    // Corrupt the stack-map offset: the parser must reject the tiling.
    let stackmap_off_field = 88;
    let wrong = u32::try_from(usize::try_from(fixture.header().stackmap_off).expect("fits") + 1)
        .expect("offset fits u32")
        .to_le_bytes();
    bytes[stackmap_off_field..stackmap_off_field + 4].copy_from_slice(&wrong);
    assert!(Ingot::from_bytes(&bytes).is_err());
}

/// §2.5.1: `ImagePlan::dev` reproduces the plan's region table exactly —
/// `.rodata` at `0x4000_0000`, GOT at `0x6000_0000`, `.data/.bss` at
/// `0x6400_0000`, unwind/stackmap at `0x7400_0000`.
#[test]
fn the_dev_plan_reproduces_the_251_region_table() {
    let layout = ImagePlan::dev().layout();
    assert_eq!(layout.rodata_base, 0x4000_0000);
    assert_eq!(layout.got_base, 0x6000_0000);
    assert_eq!(layout.data_base, 0x6400_0000);
    assert_eq!(layout.unwind_base, 0x7400_0000);
    assert_eq!(
        layout.total_bytes, 0x7800_0000,
        "the map ends where §2.5.1 does"
    );
}

/// §2.5.6 "register unwind": the dev link copies each version's unwind table
/// and stack map into the unwind/stackmap region at addresses the runtime
/// can observe; a hot patch appends the new version's own registration, and
/// the old one stays untouched (the region is append-only, §2.5.1).
#[test]
fn the_link_registers_unwind_and_stackmap_per_version() {
    let plan = ImagePlan {
        slots: 256,
        rodata: 128,
        got_entries: 4,
        data: 64,
        unwind: 64,
    };
    let mut image = Image::in_memory(plan).expect("the plan fits a usize");

    let first = image.link(&mapped_fixture(0x21)).expect("fits");
    let first_unwind = image.unwind_addr_of(&first).expect("registered");
    let first_stackmap = image.stackmap_addr_of(&first).expect("registered");
    let served = image
        .code_at(first_unwind, UNWIND_LEN)
        .expect("inside the region");
    assert_eq!(
        served,
        &0x21_u32.to_le_bytes(),
        "the table is the fixture's"
    );
    let served = image
        .code_at(first_stackmap, STACKMAP_LEN)
        .expect("inside the region");
    assert_eq!(
        served,
        &0x21_u32.to_le_bytes()[..2],
        "the map is the fixture's"
    );

    // The hot patch appends its own registration; the first version's bytes
    // stay at their append-only addresses.
    let second = image.hot_patch(0x21, &mapped_fixture(0x21)).expect("fits");
    let second_unwind = image.unwind_addr_of(&second).expect("registered");
    assert_ne!(
        first_unwind, second_unwind,
        "each version registers its own table"
    );
    assert_eq!(
        image
            .code_at(first_unwind, UNWIND_LEN)
            .expect("append-only"),
        &0x21_u32.to_le_bytes(),
        "the first version's registration never moves"
    );
    assert_eq!(
        image
            .code_at(second_unwind, UNWIND_LEN)
            .expect("inside the region"),
        &0x21_u32.to_le_bytes(),
        "the second version's table is its own"
    );
}

/// The unwind/stackmap region is append-only (§2.5.1); exhausting it reports
/// the honest `Error::Full` — there is no relayout for this region, only the
/// slots region re-lays-out (§2.5.5).
#[test]
fn an_exhausted_unwind_region_reports_full() {
    let plan = ImagePlan {
        slots: 256,
        rodata: 128,
        got_entries: 4,
        data: 64,
        unwind: 8,
    };
    let mut image = Image::in_memory(plan).expect("the plan fits a usize");
    image
        .link(&mapped_fixture(0x31))
        .expect("one registration fits");
    let err = image
        .link(&mapped_fixture(0x32))
        .expect_err("two four-byte tables do not fit an eight-byte region");
    assert_eq!(err, smelt_cas::Error::Full);
}
