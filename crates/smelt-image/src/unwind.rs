//! The D-08 host edge (§2.5.5, §5 W21): the image's frames become
//! walkable when their `.eh_frame` records are registered with the host
//! unwinder.
//!
//! > "D-08 unwind formats: Linux emits `.eh_frame`/`.eh_frame_hdr` and
//! >  registers via `__register_frame`; macOS emits `__unwind_info`.
//! >  Registration is part of publish, before the GOT release store."
//!
//! The plan's Linux registration is this module's real seam:
//! [`register_frame_chain`] hands the host unwinder an FDE chain the way
//! `crtbegin` does — `__register_frame` over a contiguous `.eh_frame`
//! blob — and [`find_fde`] is the observable control:
//! `_Unwind_Find_FDE` must resolve the registered frame's FDE, which is
//! exactly "backtrace through a patched frame resolves" at the
//! frame-record level. The planted control lives beside it: a chain the
//! session never registered leaves the frame unresolvable.
//!
//! The macOS leg is D-08's other half, landed beside it:
//! [`unwind_info_section`] composes the Apple compact unwind v1
//! `__unwind_info` section over the image's registered ranges — the
//! format the macOS unwinder's own reader walks (`mach-o/compact_unwind_
//! encoding.h`'s v1 header, first-level index, regular second-level
//! page, DWARF-mode entries naming each chain's FDE record) — and
//! [`parse_unwind_info_section`]/[`resolve_unwind_info`] are the
//! host-neutral controls: the bytes round-trip to the registered ranges,
//! a pc inside a range resolves to its own entry, and the planted skip
//! (§3.7) resolves to the wrong frame. [`register_image_unwind`] is the
//! publish-side hand-off that keeps the two legs one registration: it
//! registers the Linux chains and composes the macOS section over the
//! same ranges, vouching each chain's FDE against the frame it names
//! (INV-01) — the section then rides the publish before the GOT release
//! store, exactly the D-08 ordering.

use std::fmt;

/// Everything the D-08 edge can refuse, named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnwindError {
    /// The host carries no Linux registration seam; its frames register
    /// through the composed `__unwind_info` section instead (the macOS
    /// lane's leg — registration is never faked).
    Unavailable,
    /// The chain's address is not 8-aligned — an `absptr` read would be
    /// unaligned on the `AArch64` lanes.
    Align,
    /// The composed chain's arithmetic overflowed.
    Format(&'static str),
}

impl fmt::Display for UnwindError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => formatter.write_str(
                "the D-08 Linux registration seam is unavailable on this \
                 host; the composed __unwind_info section is the macOS \
                 lane's registration artifact",
            ),
            Self::Align => formatter.write_str(
                "the FDE chain is not 8-aligned: an absptr read would be \
                 unaligned",
            ),
            Self::Format(message) => write!(formatter, "the FDE chain is malformed: {message}"),
        }
    }
}

impl std::error::Error for UnwindError {}

/// The unwinder's answer for one resolved pc (§2.5.6: the registered
/// frame's own bases — `func` is where the frame's code begins). The
/// layout is `_Unwind_Find_FDE`'s own `dwarf_eh_bases` — three pointers
/// the C ABI fills.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EhBases {
    /// The text base the FDE's encoding is relative to (null for absptr).
    pub tbase: *const u8,
    /// The data base the FDE's encoding is relative to (null for absptr).
    pub dbase: *const u8,
    /// The start of the frame's code — the pc range the FDE covers.
    pub func: *const u8,
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    // The host unwinder's registration entry (libgcc_s; every Rust binary
    // links it): `begin` names a contiguous .eh_frame blob the unwinder
    // scans and keeps — the caller's memory outlives the registration,
    // exactly the contract the image's mapped unwind region satisfies.
    fn __register_frame(begin: *const u8);
    // The resolution control: the FDE covering `pc`, or null.
    fn _Unwind_Find_FDE(pc: *const u8, bases: *mut EhBases) -> *const u8;
}

/// Whether this host carries the D-08 registration seam. The SDK's
/// `unwind.h` declares `__register_frame` / `_Unwind_Find_FDE` on macOS,
/// but a probe shows the macOS unwinder does not resolve a chain registered
/// for a JIT mapping (it answers null), so the seam stays Linux-only; macOS
/// publishes through the composed `__unwind_info` section instead.
#[must_use]
pub fn d08_registration_available() -> bool {
    cfg!(target_os = "linux")
}

/// Compose the §2.5.6 `.eh_frame` chain for one frame: one CIE (empty
/// augmentation, so the FDE's `pc_begin` is an 8-byte `absptr`) followed
/// by one FDE covering `[frame_addr, frame_addr + code_len)`, then the
/// section terminator. 48 bytes, every field 4-aligned and the `absptr`
/// fields 8-aligned when the chain lands on an 8-aligned address.
///
/// The frame address is baked into the composed bytes — an `absptr`
/// cannot be baked into CAS bytes under ASLR, so the composer is the
/// registration-time step: compose at publish, register against the
/// image's mapped unwind region.
///
/// # Errors
///
/// Returns [`UnwindError::Format`] when the lengths overflow the u32
/// record fields.
pub fn eh_frame_chain(frame_addr: u64, code_len: u64) -> Result<Vec<u8>, UnwindError> {
    // The CIE: length, 0 id, version 1, empty augmentation, code-align 1,
    // data-align -8 (sleb128 0x78), return-address register 16 (x86-64
    // RA), three DW_CFA_nop — 16 bytes, so the FDE lands 8-aligned.
    let cie: [u8; 16] = [
        12, 0, 0, 0, // length: the content after this field
        0, 0, 0, 0,    // CIE_id: zero distinguishes a CIE
        0x01, // version
        0x00, // augmentation: empty — absptr FDE encoding
        0x01, // code_alignment_factor (uleb 1)
        0x78, // data_alignment_factor (sleb128 -8)
        0x10, // return_address_register (16)
        0x00, 0x00, 0x00, // DW_CFA_nop padding
    ];
    // The FDE: length, the CIE reference (the distance back from this
    // field to the CIE's start), pc_begin (absptr), pc_range, nop padding.
    let fde_len = u32::try_from(4 + 8 + 8 + 4).map_err(|_| UnwindError::Format("fde length"))?;
    let cie_ref = 20_u32; // the cie_ptr field sits at blob offset 20
    let mut chain = Vec::with_capacity(52);
    chain.extend_from_slice(&cie);
    chain.extend_from_slice(&fde_len.to_le_bytes());
    chain.extend_from_slice(&cie_ref.to_le_bytes());
    chain.extend_from_slice(&frame_addr.to_le_bytes());
    chain.extend_from_slice(&code_len.to_le_bytes());
    chain.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
    chain.extend_from_slice(&0_u32.to_le_bytes()); // the section terminator
    Ok(chain)
}

/// Register the FDE chain with the host unwinder (D-08: "registers via
/// `__register_frame`"). The chain must be 8-aligned — an `absptr` read
/// is unaligned otherwise — and it must outlive the registration: the
/// unwinder keeps the pointer, exactly the contract the image's mapped
/// unwind region satisfies.
///
/// # Errors
///
/// Returns [`UnwindError::Unavailable`] on a host without the Linux
/// seam and [`UnwindError::Align`] when the chain's address is not
/// 8-aligned.
pub fn register_frame_chain(chain: &'static [u8]) -> Result<(), UnwindError> {
    if chain.as_ptr().addr() % 8 != 0 {
        return Err(UnwindError::Align);
    }
    if chain.len() < 48 {
        return Err(UnwindError::Format(
            "the chain is shorter than one CIE + one FDE",
        ));
    }
    if !d08_registration_available() {
        return Err(UnwindError::Unavailable);
    }
    // SAFETY: the chain is 8-aligned, composed by `eh_frame_chain` (one
    // well-formed CIE + FDE + terminator), and the `&'static` lifetime is
    // the outlives contract the unwinder's retained pointer needs.
    #[cfg(target_os = "linux")]
    unsafe {
        __register_frame(chain.as_ptr());
    };
    Ok(())
}

/// Resolve `pc` through the host unwinder: the frame's own code start
/// when an FDE covers it (the backtrace clause — the patched frame is
/// walkable), `None` when the unwinder knows nothing at that pc (the
/// planted skip's observable).
#[must_use]
pub fn find_fde(pc: u64) -> Option<u64> {
    if !d08_registration_available() {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        let mut bases = EhBases {
            tbase: std::ptr::null(),
            dbase: std::ptr::null(),
            func: std::ptr::null(),
        };
        // SAFETY: `pc` names an address the unwinder probes read-only (it
        // may be unknown — the answer is null), and `bases` is a valid
        // out-param.
        let fde = unsafe { _Unwind_Find_FDE(pc as *const u8, &raw mut bases) };
        if fde.is_null() {
            None
        } else {
            Some(bases.func.addr() as u64)
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pc;
        None
    }
}

// ---------------------------------------------------------------------------
// The D-08 macOS leg: the Apple compact unwind v1 `__unwind_info` section.
//
// The layout is the one the macOS unwinder's own reader walks
// (`mach-o/compact_unwind_encoding.h` v1: the 32-byte section header, the
// first-level index, the regular second-level page, 8-byte entries): the
// emitter composes it over the image's registered ranges, the parser is the
// host-neutral round-trip, and the resolve walk is the lookup the reader
// performs — index range, then the page's entries, each entry covering
// `[start_i, start_{i+1})`.
// ---------------------------------------------------------------------------

/// The v1 section magic (`UNWIND_SECTION_MAGIC`).
const UNWIND_SECTION_MAGIC: u32 = 0x0100_001B;
/// The v1 section version (`UNWIND_SECTION_VERSION`).
const UNWIND_SECTION_VERSION: u32 = 1;
/// The regular second-level page kind (`UNWIND_SECOND_LEVEL_REGULAR`).
const UNWIND_SECOND_LEVEL_REGULAR: u32 = 2;
/// The DWARF-mode encoding (`UNWIND_X86_64_MODE_DWARF` and
/// `UNWIND_ARM64_MODE_DWARF` share the value).
const UNWIND_MODE_DWARF: u32 = 0x0400_0000;
/// The DWARF entries' section-offset field
/// (`UNWIND_*_DWARF_SECTION_OFFSET`).
const UNWIND_DWARF_SECTION_OFFSET: u32 = 0x00FF_FFFF;
/// One composed chain's length: the CIE (16) + the FDE (28) + the
/// section terminator (4) — [`eh_frame_chain`]'s output.
const EH_FRAME_CHAIN_LEN: usize = 48;
/// The FDE record's offset inside a composed chain: its length field
/// begins right after the CIE.
const EH_FRAME_FDE_OFFSET: usize = 16;
/// The section's byte layout: header (32) + index (2 × 12) + page header
/// (8), then the entries.
const SECTION_ENTRIES_BASE: usize = 64;

/// One frame the image registered (§2.5.6), as the `__unwind_info`
/// section names it: its function offset inside the image's text and the
/// offset of its FDE record inside the concatenated composed chains (the
/// DWARF-mode encoding's section-offset field).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnwindFrame {
    /// The frame's function offset: its slot address less the image's
    /// text base.
    pub function_offset: u32,
    /// The frame's FDE record offset inside the publish's concatenated
    /// composed chains — the DWARF section offset the macOS unwinder's
    /// DWARF fallback reads.
    pub fde_offset: u32,
}

/// One frame a publish registers: its absolute slot address and the
/// composed `.eh_frame` chain that names the same range — the hand-off
/// vouches the two against each other (INV-01) before either leg
/// registers.
#[derive(Clone, Copy, Debug)]
pub struct FrameRegistration {
    /// The frame's absolute slot address (the FDE's `pc_begin`).
    pub frame_addr: u64,
    /// The composed chain ([`eh_frame_chain`]'s output) whose FDE names
    /// `frame_addr`. `&'static` because the Linux registration keeps the
    /// pointer, exactly the image's mapped unwind region's contract.
    pub chain: &'static [u8],
}

/// The FDE record's offset of `chain_index`'s composed chain inside the
/// publish's concatenated chains: the CIE is 16 bytes and one chain is
/// 48 bytes, so frame `i`'s FDE sits at `16 + 48·i`. `None` when the
/// arithmetic exceeds the section-offset field.
#[must_use]
pub fn eh_frame_fde_offset(chain_index: usize) -> Option<u32> {
    let offset = EH_FRAME_FDE_OFFSET.checked_add(chain_index.checked_mul(EH_FRAME_CHAIN_LEN)?)?;
    u32::try_from(offset).ok()
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32, UnwindError> {
    let end = at
        .checked_add(4)
        .ok_or(UnwindError::Format("the read runs past the section"))?;
    bytes
        .get(at..end)
        .and_then(|field| <[u8; 4]>::try_from(field).ok())
        .map(u32::from_le_bytes)
        .ok_or(UnwindError::Format("the read runs past the section"))
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, UnwindError> {
    let end = at
        .checked_add(2)
        .ok_or(UnwindError::Format("the read runs past the section"))?;
    bytes
        .get(at..end)
        .and_then(|field| <[u8; 2]>::try_from(field).ok())
        .map(u16::from_le_bytes)
        .ok_or(UnwindError::Format("the read runs past the section"))
}

/// Compose the D-08 macOS leg's `__unwind_info` section over the image's
/// registered ranges: the v1 header (no common encodings, no
/// personalities — the image's frames are DWARF entries), a first-level
/// index of one range plus its sentinel (`text_end` bounds the covered
/// text), and one regular second-level page of DWARF-mode entries, each
/// naming its chain's FDE record. The entries cover
/// `[start_i, start_{i+1})` — the compact unwind entries' own bounding.
///
/// # Errors
///
/// Returns [`UnwindError::Format`] when the frame set is empty, exceeds
/// the page's `u16` entry count, is not sorted by function offset, or
/// when `text_end` fails to bound the last range.
pub fn unwind_info_section(frames: &[UnwindFrame], text_end: u32) -> Result<Vec<u8>, UnwindError> {
    if frames.is_empty() {
        return Err(UnwindError::Format("the section has no frames to cover"));
    }
    let count = u16::try_from(frames.len())
        .map_err(|_| UnwindError::Format("the page's u16 entry count cannot hold the frame set"))?;
    if frames
        .windows(2)
        .any(|pair| pair[0].function_offset >= pair[1].function_offset)
    {
        return Err(UnwindError::Format(
            "the registered ranges are not sorted by function offset",
        ));
    }
    if text_end <= frames[frames.len() - 1].function_offset {
        return Err(UnwindError::Format(
            "the sentinel must bound past the last registered range",
        ));
    }
    let section_len = u32::try_from(SECTION_ENTRIES_BASE + usize::from(count) * 8)
        .map_err(|_| UnwindError::Format("the section length exceeds the u32 field"))?;

    let mut out = Vec::with_capacity(SECTION_ENTRIES_BASE + usize::from(count) * 8);
    out.extend_from_slice(&UNWIND_SECTION_MAGIC.to_le_bytes());
    out.extend_from_slice(&UNWIND_SECTION_VERSION.to_le_bytes());
    // commonEncodingsArraySectionOffset/Count, personalityArraySection
    // Offset/Count: the image's frames are DWARF entries, so v1 carries
    // neither array.
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&32_u32.to_le_bytes()); // indexSectionOffset
    out.extend_from_slice(&2_u32.to_le_bytes()); // one range + the sentinel
    // The first-level index: the one range's entry, then the sentinel —
    // both LSDA offsets name the section's end (no LSDA index array).
    out.extend_from_slice(&frames[0].function_offset.to_le_bytes());
    out.extend_from_slice(&56_u32.to_le_bytes()); // secondLevelPagesSectionOffset
    out.extend_from_slice(&section_len.to_le_bytes());
    out.extend_from_slice(&text_end.to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&section_len.to_le_bytes());
    // The regular second-level page: kind, then the entries 8 bytes into
    // the page (the header's own width).
    out.extend_from_slice(&UNWIND_SECOND_LEVEL_REGULAR.to_le_bytes());
    out.extend_from_slice(&8_u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    for frame in frames {
        out.extend_from_slice(&frame.function_offset.to_le_bytes());
        out.extend_from_slice(&(UNWIND_MODE_DWARF | frame.fde_offset).to_le_bytes());
    }
    Ok(out)
}

/// The parsed section, kept private so the public parser's answer and
/// the resolve walk read one validated shape.
struct ParsedSection {
    frames: Vec<UnwindFrame>,
    /// The sentinel's bound: the end of the covered text.
    text_end: u32,
}

fn parse_section(section: &[u8]) -> Result<ParsedSection, UnwindError> {
    if section.len() < 32 {
        return Err(UnwindError::Format(
            "the section is shorter than its header",
        ));
    }
    if u32_at(section, 0)? != UNWIND_SECTION_MAGIC {
        return Err(UnwindError::Format(
            "the section's magic is not the compact unwind v1 magic",
        ));
    }
    if u32_at(section, 4)? != UNWIND_SECTION_VERSION {
        return Err(UnwindError::Format("the section is not the v1 version"));
    }
    // The v1 emitter composes no common encodings and no personalities;
    // a section carrying them is outside the emitted contract.
    if u32_at(section, 12)? != 0 || u32_at(section, 20)? != 0 {
        return Err(UnwindError::Format(
            "the v1 emitter composes no common encodings or personalities",
        ));
    }
    let index_at = usize::try_from(u32_at(section, 24)?)
        .map_err(|_| UnwindError::Format("the index offset exceeds the address space"))?;
    let index_count = usize::try_from(u32_at(section, 28)?)
        .map_err(|_| UnwindError::Format("the index count exceeds the address space"))?;
    if index_count < 2 {
        return Err(UnwindError::Format(
            "the index needs a range entry and its sentinel",
        ));
    }
    let index_len = index_at
        .checked_add(
            index_count
                .checked_mul(12)
                .ok_or(UnwindError::Format("the index runs past the section"))?,
        )
        .ok_or(UnwindError::Format("the index runs past the section"))?;
    if index_len > section.len() {
        return Err(UnwindError::Format("the index runs past the section"));
    }
    // The sentinel (the last entry) bounds the text and names no page.
    if u32_at(section, index_at + (index_count - 1) * 12 + 4)? != 0 {
        return Err(UnwindError::Format(
            "the sentinel index entry must name no second-level page",
        ));
    }
    let text_end = u32_at(section, index_at + (index_count - 1) * 12)?;

    let mut frames = Vec::new();
    for entry in 0..index_count - 1 {
        let base = index_at + entry * 12;
        let page_at = usize::try_from(u32_at(section, base + 4)?)
            .map_err(|_| UnwindError::Format("the page offset exceeds the address space"))?;
        if page_at == 0 {
            return Err(UnwindError::Format(
                "the index entry names no second-level page",
            ));
        }
        if u32_at(section, page_at)? != UNWIND_SECOND_LEVEL_REGULAR {
            return Err(UnwindError::Format(
                "the second-level page is not the regular kind",
            ));
        }
        let entries_at = page_at + usize::from(u16_at(section, page_at + 4)?);
        let entry_count = usize::from(u16_at(section, page_at + 6)?);
        if entry_count == 0 {
            return Err(UnwindError::Format("the page carries no entries"));
        }
        let entries_end = entries_at
            .checked_add(
                entry_count
                    .checked_mul(8)
                    .ok_or(UnwindError::Format("the entries run past the section"))?,
            )
            .ok_or(UnwindError::Format("the entries run past the section"))?;
        if entries_end > section.len() {
            return Err(UnwindError::Format("the entries run past the section"));
        }
        for slot in 0..entry_count {
            let at = entries_at + slot * 8;
            let function_offset = u32_at(section, at)?;
            let encoding = u32_at(section, at + 4)?;
            if encoding & !UNWIND_DWARF_SECTION_OFFSET != UNWIND_MODE_DWARF {
                return Err(UnwindError::Format(
                    "the entry's encoding is not a DWARF-mode entry",
                ));
            }
            frames.push(UnwindFrame {
                function_offset,
                fde_offset: encoding & UNWIND_DWARF_SECTION_OFFSET,
            });
        }
    }
    if frames
        .windows(2)
        .any(|pair| pair[0].function_offset >= pair[1].function_offset)
    {
        return Err(UnwindError::Format(
            "the registered ranges are not sorted by function offset",
        ));
    }
    Ok(ParsedSection { frames, text_end })
}

/// Parse a composed `__unwind_info` section back to its registered
/// ranges — the host-neutral round-trip control: the macOS leg's bytes
/// mean the same frames on every lane. The walk validates the v1 magic
/// and version, the emitter's no-common-encodings/no-personalities
/// layout, the regular second-level page, and the DWARF-mode entries,
/// in order — a torn section is refused, never served (INV-05).
///
/// # Errors
///
/// Returns [`UnwindError::Format`] for any v1 contract violation.
pub fn parse_unwind_info_section(section: &[u8]) -> Result<Vec<UnwindFrame>, UnwindError> {
    parse_section(section).map(|parsed| parsed.frames)
}

/// Resolve `pc` through the section the way the macOS unwinder's reader
/// does: the first-level index range covering `pc`, then the page's
/// entries — the last entry with `function_offset <= pc` owns it while
/// `pc` stays below the next entry's start (the entries' own bounding,
/// the page's last entry bounded by the index sentinel). `None` when the
/// pc falls outside the covered text — a range never registered leaves
/// the preceding entry's range as the answer, the planted skip's
/// observable (§3.7).
///
/// # Errors
///
/// Returns [`UnwindError::Format`] when the section violates the v1
/// contract.
pub fn resolve_unwind_info(section: &[u8], pc: u32) -> Result<Option<(u32, u32)>, UnwindError> {
    let parsed = parse_section(section)?;
    if pc >= parsed.text_end {
        return Ok(None);
    }
    // The reader's own walk, as a partition point: the first entry whose
    // start passes the pc bounds the entry before it — that entry owns
    // the range up to its successor's start (or the sentinel's bound).
    let above = parsed
        .frames
        .partition_point(|frame| frame.function_offset <= pc);
    if above == 0 {
        return Ok(None);
    }
    let owned = parsed.frames[above - 1];
    let bound = parsed
        .frames
        .get(above)
        .map_or(parsed.text_end, |next| next.function_offset);
    if pc < bound {
        Ok(Some((
            owned.function_offset,
            UNWIND_MODE_DWARF | owned.fde_offset,
        )))
    } else {
        Ok(None)
    }
}

/// The publish-side D-08 hand-off (§5 W21: "D-08 unwind formats
/// registered before publish"): the two legs register the same ranges in
/// one step. The Linux leg registers each composed chain through
/// [`register_frame_chain`] where the host carries the seam; the macOS
/// leg composes the `__unwind_info` section over the same ranges and
/// returns it — on the macOS lane those bytes are the registered
/// artifact the unwinder's own reader walks, and they ride the publish
/// before the GOT release store. Every chain is vouched against the
/// frame it claims (INV-01): the FDE's `pc_begin` must name the
/// registration's own slot address and cover real bytes.
///
/// # Errors
///
/// Returns [`UnwindError::Format`] when the registration set is empty, a
/// chain is not the composed 48-byte output, a chain's FDE does not name
/// its frame, a frame's function offset cannot be named inside the
/// section, or the frame set violates [`unwind_info_section`]'s
/// contract. Propagates [`register_frame_chain`]'s
/// [`UnwindError::Align`] on the Linux leg.
pub fn register_image_unwind(
    frames: &[FrameRegistration],
    text_base: u64,
    text_end: u32,
) -> Result<Vec<u8>, UnwindError> {
    if frames.is_empty() {
        return Err(UnwindError::Format("the publish registered no frames"));
    }
    for registration in frames {
        if registration.chain.len() != EH_FRAME_CHAIN_LEN {
            return Err(UnwindError::Format(
                "the composed chain is not the 48-byte eh_frame_chain output",
            ));
        }
        let pc_begin = u64::from_le_bytes(
            registration.chain[24..32]
                .try_into()
                .map_err(|_| UnwindError::Format("the chain is malformed"))?,
        );
        let pc_range = u64::from_le_bytes(
            registration.chain[32..40]
                .try_into()
                .map_err(|_| UnwindError::Format("the chain is malformed"))?,
        );
        if pc_begin != registration.frame_addr {
            return Err(UnwindError::Format(
                "the chain's FDE does not name the frame it registers",
            ));
        }
        if pc_range == 0 {
            return Err(UnwindError::Format("the chain's FDE covers no bytes"));
        }
        // The Linux leg registers where the host carries the seam; the
        // macOS leg's section below is the other lane's artifact.
        if d08_registration_available() {
            register_frame_chain(registration.chain)?;
        }
    }
    let section_frames = frames
        .iter()
        .enumerate()
        .map(|(index, registration)| {
            let address_offset =
                registration
                    .frame_addr
                    .checked_sub(text_base)
                    .ok_or(UnwindError::Format(
                        "the frame's function offset underflows the text base",
                    ))?;
            let function_offset = u32::try_from(address_offset).map_err(|_| {
                UnwindError::Format("the frame's function offset exceeds the u32 field")
            })?;
            let fde_offset = eh_frame_fde_offset(index).ok_or(UnwindError::Format(
                "the chain's FDE offset exceeds the section-offset field",
            ))?;
            Ok(UnwindFrame {
                function_offset,
                fde_offset,
            })
        })
        .collect::<Result<Vec<UnwindFrame>, UnwindError>>()?;
    unwind_info_section(&section_frames, text_end)
}
