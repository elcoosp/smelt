//! W21's D-08 macOS leg (`docs/ARCHITECTURE.md` §5 Phase P3, §7 D-08),
//! quoted from the plan:
//!
//! > "**W21 · Slot-overflow relayout + unwind/stackmap registration · M ·
//! >  deps: W20.**
//! >  Deliverables: §2.5.5 relayout on the real image; D-08 unwind formats
//! >  registered before publish."
//!
//! > "D-08 unwind formats: Linux emits `.eh_frame`/`__register_frame`;
//! >  macOS emits `__unwind_info` (compact unwind) for the image's
//! >  registered ranges."
//!
//! The Linux leg landed with the relayout acceptance (`m3_relayout.rs`:
//! `__register_frame` + `_Unwind_Find_FDE`); this file pins the macOS leg
//! end-to-end: the `__unwind_info` emitter composes the Apple compact
//! unwind v1 section over the image's registered ranges, the parser
//! round-trips it, the resolve walk answers a pc from the index/page
//! walk, and the planted skip resolves to the *wrong* frame (the §3.7
//! detector — a check without a planted bug lacks teeth). The section is
//! host-neutral bytes; the macOS lane consumes exactly these bytes (the
//! format libunwind's `__unwind_info` reader walks), and the publish
//! hand-off registers the same ranges through both legs — the Linux
//! chains beside the composed section — before the GOT release store.

use smelt_cas::{Image, ImagePlan, IngotBuilder, Key};
use smelt_image::unwind::{
    FrameRegistration, UnwindError, d08_registration_available, eh_frame_chain,
    eh_frame_fde_offset, find_fde, parse_unwind_info_section, register_frame_chain,
    register_image_unwind, resolve_unwind_info,
};

/// The Apple compact unwind v1 constants the emitter composes (the
/// `mach-o/compact_unwind_encoding.h` values the macOS unwinder reads).
const UNWIND_SECTION_MAGIC: u32 = 0x0100_001B;
const UNWIND_SECTION_VERSION: u32 = 1;
const UNWIND_SECOND_LEVEL_REGULAR: u32 = 2;
const UNWIND_MODE_DWARF: u32 = 0x0400_0000;

/// A 16-byte leaf body (`mov eax, imm32; ret`) under a content key, the
/// fixture shape the W21 acceptance uses, linked into a real image so the
/// registered ranges are the image's own slots.
fn leaf(image: &mut Image, symbol: u64) -> (u64, u64) {
    let key = Key::domain("smelt w21 unwind info", &[&symbol.to_le_bytes()]);
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&[0xB8, 0x10, 0x00, 0x00, 0x00, 0xC3]);
    builder.rodata(&symbol.to_le_bytes());
    let ingot = builder.finish().expect("the fixture ingot builds");
    let bound = image.link(&ingot).expect("the fixture links");
    (
        bound.slot_addr,
        u64::try_from(bound.code_len).expect("fits u64"),
    )
}

/// A composed, leaked 48-byte chain for one frame — the registration
/// contract (`register_frame_chain` keeps the pointer, exactly as the
/// image's mapped unwind region outlives every registration).
fn leaked_chain(frame_addr: u64, code_len: u64) -> &'static [u8] {
    let blob = eh_frame_chain(frame_addr, code_len).expect("the FDE chain composes");
    Box::leak(blob.into_boxed_slice())
}

/// The plan's acceptance, at the frame-record level: the section the
/// macOS leg emits covers every range the publish registered — parsing
/// it yields the registered frames in order, each carrying its own DWARF
/// FDE offset, and the Apple layout fields are where the unwinder reads
/// them (magic, version, one regular second-level page).
#[test]
fn the_emitted_section_covers_every_registered_range() {
    // Two real frames from a real image (a spacer keeps the first frame
    // off the region base, as the W21 fixture does).
    let mut image = Image::in_memory(ImagePlan::dev()).expect("the image opens");
    let _spacer = leaf(&mut image, 0xE0);
    let (first_addr, first_len) = leaf(&mut image, 0xE1);
    let (second_addr, second_len) = leaf(&mut image, 0xE2);

    let chains = [
        leaked_chain(first_addr, first_len),
        leaked_chain(second_addr, second_len),
    ];
    let frames: Vec<FrameRegistration> = chains
        .iter()
        .zip([first_addr, second_addr])
        .map(|(&chain, frame_addr)| FrameRegistration { frame_addr, chain })
        .collect();
    let text_end = u32::try_from(ImagePlan::dev().slots).expect("the slots region fits u32");

    // The publish hand-off: both legs register the same ranges.
    let section = register_image_unwind(&frames, 0, text_end).expect("the D-08 hand-off composes");

    // The Apple layout the macOS unwinder reads: the v1 magic, the v1
    // version, one index covering both frames + the sentinel, one
    // regular second-level page.
    let header_magic = u32::from_le_bytes(section[0..4].try_into().expect("u32"));
    let header_version = u32::from_le_bytes(section[4..8].try_into().expect("u32"));
    assert_eq!(header_magic, UNWIND_SECTION_MAGIC, "the v1 section magic");
    assert_eq!(header_version, UNWIND_SECTION_VERSION, "the v1 version");

    let parsed = parse_unwind_info_section(&section).expect("the section parses");
    assert_eq!(
        parsed.len(),
        2,
        "the section covers exactly the registered ranges"
    );
    assert_eq!(
        parsed[0].function_offset,
        u32::try_from(first_addr).expect("the slot fits u32"),
        "the first frame's function offset is its own slot"
    );
    assert_eq!(
        parsed[1].function_offset,
        u32::try_from(second_addr).expect("the slot fits u32"),
        "the second frame's function offset is its own slot"
    );
    // The DWARF entries point at each chain's FDE record inside the
    // concatenated composed chains (CIE 16 bytes, one 48-byte chain per
    // frame).
    assert_eq!(eh_frame_fde_offset(0), Some(16), "the first FDE's offset");
    assert_eq!(eh_frame_fde_offset(1), Some(64), "the second FDE's offset");
    assert_eq!(parsed[0].fde_offset, 16, "the first frame's FDE");
    assert_eq!(parsed[1].fde_offset, 64, "the second frame's FDE");

    // The second-level page is the regular kind the index walks.
    let index_offset =
        usize::try_from(u32::from_le_bytes(section[24..28].try_into().expect("u32")))
            .expect("the index offset fits usize");
    let page_offset = u32::from_le_bytes(
        section[index_offset + 4..index_offset + 8]
            .try_into()
            .expect("u32"),
    );
    let page_kind = u32::from_le_bytes(
        section[usize::try_from(page_offset).expect("fits usize")
            ..usize::try_from(page_offset).expect("fits usize") + 4]
            .try_into()
            .expect("u32"),
    );
    assert_eq!(page_kind, UNWIND_SECOND_LEVEL_REGULAR, "one regular page");
}

/// The round-trip: the emitter's bytes re-read to the registered frames
/// through the host-neutral parser, on every lane — the macOS leg's
/// format contract does not depend on which OS composes it.
#[test]
fn the_section_parses_to_the_registered_ranges() {
    let frames = [(0x1_0000_u64, 0x40_u64), (0x1_0100, 0x80), (0x1_0200, 0x20)];
    let chains: Vec<&'static [u8]> = frames
        .iter()
        .map(|(addr, len)| leaked_chain(*addr, *len))
        .collect();
    let registered: Vec<FrameRegistration> = chains
        .into_iter()
        .zip(frames.iter().copied())
        .map(|(chain, (frame_addr, _len))| FrameRegistration { frame_addr, chain })
        .collect();
    let section = register_image_unwind(&registered, 0, 0x2_0000).expect("the section composes");
    let parsed = parse_unwind_info_section(&section).expect("the section parses");
    let offsets: Vec<u32> = parsed.iter().map(|frame| frame.function_offset).collect();
    assert_eq!(
        offsets,
        vec![0x1_0000, 0x1_0100, 0x1_0200],
        "the round-trip preserves the registered range order"
    );
    assert!(
        parsed
            .iter()
            .all(|frame| frame.fde_offset & !0x00FF_FFFF == 0),
        "every FDE offset stays inside the section-offset field"
    );
    assert_eq!(
        parse_unwind_info_section(&[]),
        Err(UnwindError::Format(
            "the section is shorter than its header"
        )),
        "an empty buffer is refused, never served (INV-05)"
    );
}

/// The resolve walk: a pc inside a frame's range answers that frame's
/// entry, and the ranges bound each other exactly as the compact unwind
/// entries do (`[start_i, start_{i+1})`).
#[test]
fn a_pc_resolves_inside_its_range_and_misses_outside() {
    let frames = [(0x1_0000_u64, 0x40_u64), (0x1_0100, 0x80)];
    let chains: Vec<&'static [u8]> = frames
        .iter()
        .map(|(addr, len)| leaked_chain(*addr, *len))
        .collect();
    let registered: Vec<FrameRegistration> = chains
        .into_iter()
        .zip(frames.iter().copied())
        .map(|(chain, (frame_addr, _len))| FrameRegistration { frame_addr, chain })
        .collect();
    let section = register_image_unwind(&registered, 0, 0x2_0000).expect("the section composes");

    let (offset, encoding) = resolve_unwind_info(&section, 0x1_0000)
        .expect("the section parses")
        .expect("inside");
    assert_eq!(offset, 0x1_0000, "the range's own start resolves to itself");
    assert_eq!(
        encoding & !0x00FF_FFFF,
        UNWIND_MODE_DWARF,
        "the entry is a DWARF-mode entry"
    );
    assert_eq!(encoding & 0x00FF_FFFF, 16, "the entry names the first FDE");

    let (offset, _) = resolve_unwind_info(&section, 0x1_0100)
        .expect("the section parses")
        .expect("the second range");
    assert_eq!(
        offset, 0x1_0100,
        "the second frame's start resolves to itself"
    );

    let (offset, _) = resolve_unwind_info(&section, 0x1_00FF)
        .expect("the section parses")
        .expect("inside the first frame's span");
    assert_eq!(offset, 0x1_0000, "a mid-body pc answers its own frame");

    // A pc past the last frame's start still resolves to it — the last
    // entry's range runs to the index sentinel's bound — and only a pc
    // past the sentinel answers nothing.
    let (offset, _) = resolve_unwind_info(&section, 0x1_FFFF)
        .expect("the section parses")
        .expect("the last entry's range runs to the sentinel");
    assert_eq!(offset, 0x1_0100, "the last entry bounds at the sentinel");
    assert_eq!(
        resolve_unwind_info(&section, 0x2_0000).expect("the section parses"),
        None,
        "a pc past the covered text resolves to nothing"
    );
}

/// §3.7's planted control: a frame the publish skipped is not in the
/// section — resolving its pc answers the *wrong* frame (the preceding
/// entry's range), the observable a stale or incomplete registration
/// leaves behind. A corrupted section is refused, never served (INV-05).
#[test]
fn the_planted_skip_resolves_to_the_wrong_frame() {
    let frames = [(0x1_0000_u64, 0x40_u64), (0x1_0100, 0x40_u64)];
    let chains: Vec<&'static [u8]> = frames
        .iter()
        .map(|(addr, len)| leaked_chain(*addr, *len))
        .collect();
    let all: Vec<FrameRegistration> = chains
        .iter()
        .copied()
        .zip(frames.iter().copied())
        .map(|(chain, (frame_addr, _len))| FrameRegistration { frame_addr, chain })
        .collect();

    // The honest section covers both frames; the planted one skips the
    // second frame the publish registered.
    let honest = register_image_unwind(&all, 0, 0x2_0000).expect("the section composes");
    let planted = register_image_unwind(&all[..1], 0, 0x2_0000).expect("the section composes");

    let skipped = resolve_unwind_info(&planted, 0x1_0100)
        .expect("the planted section parses")
        .expect("the skipped frame's pc lands in the preceding range");
    assert_ne!(
        skipped.0, 0x1_0100,
        "the planted skip never answers the skipped frame"
    );
    assert_eq!(
        skipped.0, 0x1_0000,
        "the skipped pc resolves into the preceding frame's range — the detector"
    );
    let covered = resolve_unwind_info(&honest, 0x1_0100)
        .expect("the honest section parses")
        .expect("the honest section covers the frame");
    assert_eq!(
        covered.0, 0x1_0100,
        "the honest hand-off answers its own frame"
    );

    // A corrupted section (a flipped magic byte) is refused at parse.
    let mut torn = honest.clone();
    torn[0] ^= 0xFF;
    assert!(
        parse_unwind_info_section(&torn).is_err(),
        "a torn section is reported, never served (INV-05)"
    );
}

/// The hand-off on the real image: the same publish registers both legs —
/// the Linux chains through `__register_frame` (the frame becomes
/// walkable, the W21 clause) and the macOS section over the same ranges —
/// and both answer for the same pc. On a host without the Linux seam the
/// section still composes: it is the macOS lane's registered artifact.
#[test]
fn the_publish_handoff_registers_both_legs_on_the_real_image() {
    let mut image = Image::in_memory(ImagePlan::dev()).expect("the image opens");
    let _spacer = leaf(&mut image, 0xD0);
    let (addr, len) = leaf(&mut image, 0xD1);
    let chains = [leaked_chain(addr, len)];
    let frames: Vec<FrameRegistration> = chains
        .iter()
        .copied()
        .map(|chain| FrameRegistration {
            frame_addr: addr,
            chain,
        })
        .collect();
    let text_end = u32::try_from(ImagePlan::dev().slots).expect("the slots region fits u32");

    let section = register_image_unwind(&frames, 0, text_end).expect("the hand-off composes");
    let parsed = parse_unwind_info_section(&section).expect("the section parses");
    assert_eq!(parsed.len(), 1, "the section covers the publish's frame");
    assert_eq!(
        parsed[0].function_offset,
        u32::try_from(addr).expect("the slot fits u32"),
        "the section's range is the frame's own slot"
    );

    // The Linux leg's observable: the same publish's chain is walkable
    // through the host unwinder.
    if d08_registration_available() {
        let resolved = find_fde(addr).expect("the registered frame resolves");
        assert_eq!(resolved, addr, "the resolution names the frame's own pc");
    }

    // The section leg's observable, on every host: the frame's own
    // pc (its slot address) resolves to its own DWARF entry.
    let (offset, encoding) = resolve_unwind_info(&section, u32::try_from(addr).expect("fits"))
        .expect("the section parses")
        .expect("the frame's pc resolves");
    assert_eq!(offset, u32::try_from(addr).expect("fits"));
    assert_eq!(
        encoding & 0x00FF_FFFF,
        16,
        "the entry names the frame's FDE"
    );

    // The hand-off refuses registrations that cannot name a range
    // honestly: a frame before the text base is a Format error, never a
    // wrapped offset — the chain composes for the frame it names, so the
    // vouch passes and the underflow is what fires.
    let bad = FrameRegistration {
        frame_addr: 0x8,
        chain: leaked_chain(0x8, 8),
    };
    assert_eq!(
        register_image_unwind(&[bad], 0x1_0000, 0x2_0000)
            .expect_err("a frame before the text base is refused"),
        UnwindError::Format("the frame's function offset underflows the text base"),
    );
}

/// `register_frame_chain` keeps its host honesty: on a host without the
/// Linux seam it reports `Unavailable` (never a fake registration), and
/// a short chain is a Format refusal on every host.
#[test]
fn the_linux_leg_keeps_its_honest_refusals() {
    let short: &'static [u8] = Box::leak(vec![0u8; 8].into_boxed_slice());
    assert!(
        matches!(register_frame_chain(short), Err(UnwindError::Format(_))),
        "a chain too short for one CIE + FDE is refused"
    );
    if !d08_registration_available() {
        let long: &'static [u8] = Box::leak(vec![0u8; 64].into_boxed_slice());
        assert_eq!(
            register_frame_chain(long),
            Err(UnwindError::Unavailable),
            "a host without the Linux seam reports it honestly"
        );
    }
}
