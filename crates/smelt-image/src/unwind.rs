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
//! The macOS leg's `__unwind_info` emitter is the plan's own deferral
//! (§2.5.2's named deferrals); on a host without the Linux seam the
//! module reports [`UnwindError::Unavailable`] instead of pretending —
//! the honest degrade, never a fake registration.

use std::fmt;

/// Everything the D-08 edge can refuse, named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnwindError {
    /// The host carries no registration seam (the plan's macOS leg is a
    /// named deferral; registration is never faked).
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
                "the D-08 registration seam is unavailable on this host (the \
                 macOS __unwind_info leg is a named deferral)",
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

/// Whether this host carries the D-08 Linux registration seam.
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
    if !d08_registration_available() {
        return Err(UnwindError::Unavailable);
    }
    if chain.as_ptr().addr() % 8 != 0 {
        return Err(UnwindError::Align);
    }
    if chain.len() < 48 {
        return Err(UnwindError::Format(
            "the chain is shorter than one CIE + one FDE",
        ));
    }
    // SAFETY: the chain is 8-aligned, composed by `eh_frame_chain` (one
    // well-formed CIE + FDE + terminator), and the `&'static` lifetime is
    // the outlives contract the unwinder's retained pointer needs.
    unsafe { __register_frame(chain.as_ptr()) };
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
    let mut bases = EhBases {
        tbase: std::ptr::null(),
        dbase: std::ptr::null(),
        func: std::ptr::null(),
    };
    // SAFETY: `pc` names an address the unwinder probes read-only (it may
    // be unknown — the answer is null), and `bases` is a valid out-param.
    let fde = unsafe { _Unwind_Find_FDE(pc as *const u8, &raw mut bases) };
    if fde.is_null() {
        None
    } else {
        Some(bases.func.addr() as u64)
    }
}
