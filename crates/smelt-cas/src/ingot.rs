//! Ingot record + relocation encoders — the codegen→image boundary seam.
//!
//! §2.5.6 "Ingot record + zero-copy link" of `docs/ARCHITECTURE.md`:
//!
//! > "Emit `IngotHeader + code + Reloc[] + rodata + unwind + stackmap` into the
//! > CAS (§2.5.6)."
//! > "#[repr(C)] struct IngotHeader {           // 128 bytes ... }
//! >  #[repr(C)] struct Reloc {                 // 16 bytes, sorted by code_off }"
//! > "All `bytemuck::Pod+Zeroable` ... cast with `bytemuck::cast_ref` after a
//! > one-time layout assert — no deserialize."
//!
//! §2.5.3 "Relocation patching — exact encodings":
//!
//! > "AArch64 (assert these base words in tests): fn adrp(...) fn add(...)
//! > fn ldr(...) fn bl(...) fn b(...) fn br(...)
//! > x86-64 RIP-relative: CALL rel32 ...; MOV r64,[RIP+disp32] ..."
//!
//! This module is the stable, fully-testable half of `smelt-image`: the record
//! layout a codegen backend emits and the runtime links, plus the exact
//! instruction encoders the patcher writes into the RW view. The dual-map W^X
//! runtime and GOT release-store publish (§2.5.2, §2.5.4) are the runtime half,
//! gated by the "hot-patch soundness DST" of M3; they are not implemented here
//! and do not need nightly seams — `mmap`/`memfd_create` are stable `libc`.
//!
//! An [`Ingot`] is a CAS record under [`Tag::Ingot`](crate::Tag::Ingot), keyed
//! by the compile identity ([`compile_key`](crate::compile_key)); the header's
//! `key` field carries that BLAKE3 so a reopened ingot is verifiable against
//! the key it was stored under.

use bytemuck::{Pod, Zeroable, bytes_of, try_pod_read_unaligned};

use crate::error::Error;
use crate::format::Key;

/// On-media magic for an ingot record. §2.5.6: `magic:[u8;4] // 0..4 "INGT"`.
pub const MAGIC: [u8; 4] = *b"INGT";

/// Current ingot record version. §2.5.6: `version:u32 // 4..8`.
///
/// Version 2 tiles the record through the §2.5.6 sections the plan lists —
/// `IngotHeader + code + Reloc[] + rodata + unwind + stackmap` — where
/// version 1 stopped after the rodata and zero-filled the unwind/stackmap
/// header fields. A version-1 record is rejected by [`Ingot::from_bytes`]:
/// the tiling check cannot distinguish it from a truncated version-2 one.
pub const VERSION: u32 = 2;

/// Relocation kind, the §2.5.6 `Reloc.kind` discriminant:
/// `AdrpAdd|AdrpLdrGot|Bl|B|LdrLit|RipRel|RodataPtr|GotIndirectCall|DataPtr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RelocKind {
    /// `AArch64` `ADRP` + `ADD` pair addressing rodata or a symbol.
    AdrpAdd = 0,
    /// `AArch64` `ADRP` + `LDR` (GOT-indirect call) addressing a GOT entry.
    AdrpLdrGot = 1,
    /// `AArch64` `BL` (branch with link) — a direct call.
    Bl = 2,
    /// `AArch64` `B` (branch) — a direct jump.
    B = 3,
    /// `AArch64` `LDR` literal — a PC-relative load.
    LdrLit = 4,
    /// `x86-64` RIP-relative `CALL rel32` / `MOV r64,[RIP+disp32]`.
    RipRel = 5,
    /// A pointer to rodata, patched as an `ADRP+ADD` (`AArch64`) or RIP-relative
    /// load (`x86-64`).
    RodataPtr = 6,
    /// The W53 panic edge's call: an indirect call THROUGH a GOT entry, so
    /// the entry can name a FOREIGN address (the stock `core::panicking`
    /// body the executor binds). `x86-64` `CALL [RIP+disp32]` (6 B, the
    /// disp patches to the entry's address); `AArch64` the §2.5.3
    /// `ADRP+LDR+BR` trampoline (the [`RelocKind::AdrpLdrGot`] shape).
    GotIndirectCall = 7,
    /// A 64-bit pointer word inside the ingot's RODATA, patched to another
    /// rodata offset of the same ingot — the W53 Location record's file
    /// pointer. `code_off` names the RODATA offset of the pointer word
    /// (not a code site); `target` names the rodata offset it points at.
    DataPtr = 8,
}

impl RelocKind {
    /// Numeric discriminant written into [`Reloc::kind`].
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Whether a target this kind names is reached through its GOT entry —
    /// the call relocations a pending foreign symbol can serve (§5 W58:
    /// the mixed backend's unified ABI, a covered body calling an
    /// LLVM-tier body through the GOT). `B`, `RodataPtr`, `AdrpAdd`,
    /// `DataPtr`, and `LdrLit` name in-image slots or offsets, never a
    /// bindable symbol's entry.
    #[must_use]
    pub const fn is_got_call(self) -> bool {
        matches!(
            self,
            Self::Bl | Self::AdrpLdrGot | Self::GotIndirectCall | Self::RipRel
        )
    }

    /// Inverse of [`code`](Self::code). Unknown codes are rejected.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::AdrpAdd),
            1 => Some(Self::AdrpLdrGot),
            2 => Some(Self::Bl),
            3 => Some(Self::B),
            4 => Some(Self::LdrLit),
            5 => Some(Self::RipRel),
            6 => Some(Self::RodataPtr),
            7 => Some(Self::GotIndirectCall),
            8 => Some(Self::DataPtr),
            _ => None,
        }
    }
}

/// 128-byte ingot header. §2.5.6 layout, every field at its plan-named offset.
///
/// `bytemuck::Pod+Zeroable` so the runtime casts it in place with
/// `bytemuck::cast_ref` after a one-time layout assert — no deserialize.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct IngotHeader {
    /// `"INGT"`.
    pub magic: [u8; 4],
    /// The ingot record version, [`VERSION`].
    pub version: u32,
    /// BLAKE3 compile identity the ingot is keyed under.
    pub key: [u8; 32],
    /// Stable symbol id (ICF/dedup).
    pub symbol: u64,
    /// Code length in bytes.
    pub code_len: u32,
    /// Number of [`Reloc`] entries.
    pub reloc_count: u32,
    /// Rodata length in bytes.
    pub rodata_len: u32,
    /// Unwind table length in bytes.
    pub unwind_len: u32,
    /// Stack map length in bytes.
    pub stackmap_len: u32,
    /// `tier|pic|panic` flags packed per §2.5.6.
    pub flags: u32,
    /// Byte offset of the code from the start of the record.
    pub code_off: u32,
    /// Byte offset of the reloc table.
    pub reloc_off: u32,
    /// Byte offset of the rodata.
    pub rodata_off: u32,
    /// Byte offset of the unwind table.
    pub unwind_off: u32,
    /// Byte offset of the stack map.
    pub stackmap_off: u32,
    /// `log2` of the code alignment.
    pub align_log2: u32,
    /// Reserved, always zero.
    pub reserved: [u8; 32],
}

const _: () = {
    assert!(core::mem::size_of::<IngotHeader>() == 128);
    assert!(core::mem::offset_of!(IngotHeader, magic) == 0);
    assert!(core::mem::offset_of!(IngotHeader, version) == 4);
    assert!(core::mem::offset_of!(IngotHeader, key) == 8);
    assert!(core::mem::offset_of!(IngotHeader, symbol) == 40);
    assert!(core::mem::offset_of!(IngotHeader, code_len) == 48);
    assert!(core::mem::offset_of!(IngotHeader, reloc_count) == 52);
    assert!(core::mem::offset_of!(IngotHeader, rodata_len) == 56);
    assert!(core::mem::offset_of!(IngotHeader, unwind_len) == 60);
    assert!(core::mem::offset_of!(IngotHeader, stackmap_len) == 64);
    assert!(core::mem::offset_of!(IngotHeader, flags) == 68);
    assert!(core::mem::offset_of!(IngotHeader, code_off) == 72);
    assert!(core::mem::offset_of!(IngotHeader, reloc_off) == 76);
    assert!(core::mem::offset_of!(IngotHeader, rodata_off) == 80);
    assert!(core::mem::offset_of!(IngotHeader, unwind_off) == 84);
    assert!(core::mem::offset_of!(IngotHeader, stackmap_off) == 88);
    assert!(core::mem::offset_of!(IngotHeader, align_log2) == 92);
    assert!(core::mem::offset_of!(IngotHeader, reserved) == 96);
};

/// 16-byte relocation entry, sorted by `code_off`. §2.5.6 layout.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct Reloc {
    /// Code offset the patch applies at.
    pub code_off: u32,
    /// [`RelocKind`] discriminant.
    pub kind: u8,
    /// Reserved, always zero.
    pub pad: [u8; 3],
    /// Symbol id, rodata offset, or addend the encoder consumes.
    pub target: u64,
}

const _: () = {
    assert!(core::mem::size_of::<Reloc>() == 16);
    assert!(core::mem::offset_of!(Reloc, code_off) == 0);
    assert!(core::mem::offset_of!(Reloc, kind) == 4);
    assert!(core::mem::offset_of!(Reloc, target) == 8);
};

impl Reloc {
    /// Build a relocation from its kind and target, zeroing the reserved pad.
    #[must_use]
    pub const fn new(code_off: u32, kind: RelocKind, target: u64) -> Self {
        Self {
            code_off,
            kind: kind.code(),
            pad: [0; 3],
            target,
        }
    }

    /// The relocation kind, or `None` when the stored discriminant is unknown.
    #[must_use]
    pub const fn kind_enum(self) -> Option<RelocKind> {
        RelocKind::from_code(self.kind)
    }
}

/// An ingot: the header plus its code, relocs, rodata, unwind table, and
/// stack map, ready for the CAS.
///
/// Built with [`IngotBuilder`] and reopened with [`Ingot::from_bytes`]. The
/// serialized form is the §2.5.6 emission — `IngotHeader + code + Reloc[] +
/// rodata + unwind + stackmap` — tiled in that order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ingot {
    header: IngotHeader,
    code: Vec<u8>,
    relocs: Vec<Reloc>,
    rodata: Vec<u8>,
    unwind: Vec<u8>,
    stackmap: Vec<u8>,
}

impl Ingot {
    /// The 128-byte header, with the compile identity the ingot is keyed under.
    #[must_use]
    pub fn header(&self) -> IngotHeader {
        self.header
    }

    /// The code bytes.
    #[must_use]
    pub fn code(&self) -> &[u8] {
        &self.code
    }

    /// The relocation table, sorted by `code_off`.
    #[must_use]
    pub fn relocs(&self) -> &[Reloc] {
        &self.relocs
    }

    /// The rodata bytes.
    #[must_use]
    pub fn rodata(&self) -> &[u8] {
        &self.rodata
    }

    /// The unwind-table bytes (§2.5.6: "unwind"; §2.5.6 dev link: "register
    /// unwind").
    #[must_use]
    pub fn unwind(&self) -> &[u8] {
        &self.unwind
    }

    /// The stack-map bytes (§2.5.6: "stackmap").
    #[must_use]
    pub fn stackmap(&self) -> &[u8] {
        &self.stackmap
    }

    /// Serialize the ingot as the §2.5.6 tiling: `IngotHeader + code +
    /// Reloc[] + rodata + unwind + stackmap`.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            128 + self.code.len()
                + self.relocs.len() * 16
                + self.rodata.len()
                + self.unwind.len()
                + self.stackmap.len(),
        );
        out.extend_from_slice(bytes_of(&self.header));
        out.extend_from_slice(&self.code);
        out.extend_from_slice(bytemuck::cast_slice(&self.relocs));
        out.extend_from_slice(&self.rodata);
        out.extend_from_slice(&self.unwind);
        out.extend_from_slice(&self.stackmap);
        out
    }

    /// Parse the ingot record. The header is verified and the slices are
    /// borrowed from `bytes`; relocs are copied out so the table is owned.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the buffer is too short,
    /// [`Error::BadMagic`] when the magic or version is wrong, and
    /// [`Error::Integrity`] when the header's length/offset fields disagree
    /// with the buffer or a reloc kind is unknown.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let header_bytes = bytes.get(..128).ok_or(Error::Truncated)?;
        let header: IngotHeader = try_pod_read_unaligned(header_bytes).map_err(|_| Error::Align)?;
        if header.magic != MAGIC {
            return Err(Error::BadMagic);
        }
        if header.version != VERSION {
            return Err(Error::BadMagic);
        }
        let code_off = usize::try_from(header.code_off).map_err(|_| Error::Overflow)?;
        let code_len = usize::try_from(header.code_len).map_err(|_| Error::Overflow)?;
        let reloc_off = usize::try_from(header.reloc_off).map_err(|_| Error::Overflow)?;
        let reloc_count = usize::try_from(header.reloc_count).map_err(|_| Error::Overflow)?;
        let rodata_off = usize::try_from(header.rodata_off).map_err(|_| Error::Overflow)?;
        let rodata_len = usize::try_from(header.rodata_len).map_err(|_| Error::Overflow)?;
        let unwind_off = usize::try_from(header.unwind_off).map_err(|_| Error::Overflow)?;
        let unwind_len = usize::try_from(header.unwind_len).map_err(|_| Error::Overflow)?;
        let stackmap_off = usize::try_from(header.stackmap_off).map_err(|_| Error::Overflow)?;
        let stackmap_len = usize::try_from(header.stackmap_len).map_err(|_| Error::Overflow)?;

        // The record is header(128) + code + relocs + rodata + unwind +
        // stackmap, laid out in that order (§2.5.6), so the offsets must
        // agree with the lengths and tiling.
        if code_off != 128
            || reloc_off != code_off + code_len
            || rodata_off != reloc_off + reloc_count * 16
            || unwind_off != rodata_off + rodata_len
            || stackmap_off != unwind_off + unwind_len
        {
            return Err(Error::Integrity);
        }
        let code = bytes
            .get(code_off..code_off + code_len)
            .ok_or(Error::Truncated)?
            .to_vec();
        let reloc_bytes = bytes
            .get(reloc_off..reloc_off + reloc_count * 16)
            .ok_or(Error::Truncated)?;
        // Read each 16-byte reloc with `try_pod_read_unaligned`: the reloc table
        // is not guaranteed to be aligned to `Reloc` (4-byte) within `bytes`,
        // so a single `cast_slice` would refuse an unaligned slice. The per-entry
        // read is the same zero-copy cast the runtime does at link time.
        let mut relocs = Vec::with_capacity(reloc_count);
        for i in 0..reloc_count {
            let entry = reloc_bytes
                .get(i * 16..i * 16 + 16)
                .ok_or(Error::Truncated)?;
            let reloc: Reloc = try_pod_read_unaligned(entry).map_err(|_| Error::Align)?;
            if RelocKind::from_code(reloc.kind).is_none() {
                return Err(Error::Integrity);
            }
            relocs.push(reloc);
        }
        let rodata = bytes
            .get(rodata_off..rodata_off + rodata_len)
            .ok_or(Error::Truncated)?
            .to_vec();
        let unwind = bytes
            .get(unwind_off..unwind_off + unwind_len)
            .ok_or(Error::Truncated)?
            .to_vec();
        let stackmap = bytes
            .get(stackmap_off..stackmap_off + stackmap_len)
            .ok_or(Error::Truncated)?
            .to_vec();
        // Reverify the header tile against the actual buffer length.
        let end = stackmap_off + stackmap_len;
        if end != bytes.len() {
            return Err(Error::Integrity);
        }
        Ok(Self {
            header,
            code,
            relocs,
            rodata,
            unwind,
            stackmap,
        })
    }
}

/// Builds an [`Ingot`] from its parts. Relocs are kept sorted by `code_off`
/// (§2.5.6: "sorted by `code_off`") and the offsets/lengths are filled in.
#[derive(Debug)]
pub struct IngotBuilder {
    key: Key,
    symbol: u64,
    code: Vec<u8>,
    relocs: Vec<Reloc>,
    rodata: Vec<u8>,
    unwind: Vec<u8>,
    stackmap: Vec<u8>,
    align_log2: u32,
    flags: u32,
}

impl IngotBuilder {
    /// Start building an ingot keyed under `key` (the compile identity).
    #[must_use]
    pub fn new(key: Key) -> Self {
        Self {
            key,
            symbol: 0,
            code: Vec::new(),
            relocs: Vec::new(),
            rodata: Vec::new(),
            unwind: Vec::new(),
            stackmap: Vec::new(),
            align_log2: 4,
            flags: 0,
        }
    }

    /// Set the stable symbol id (ICF/dedup).
    pub fn symbol(&mut self, symbol: u64) -> &mut Self {
        self.symbol = symbol;
        self
    }

    /// Set the code bytes.
    pub fn code(&mut self, code: &[u8]) -> &mut Self {
        self.code = code.to_vec();
        self
    }

    /// Set the rodata bytes.
    pub fn rodata(&mut self, rodata: &[u8]) -> &mut Self {
        self.rodata = rodata.to_vec();
        self
    }

    /// Set the unwind-table bytes (§2.5.6: "unwind"). Defaults to empty.
    pub fn unwind(&mut self, unwind: &[u8]) -> &mut Self {
        self.unwind = unwind.to_vec();
        self
    }

    /// Set the stack-map bytes (§2.5.6: "stackmap"). Defaults to empty.
    pub fn stackmap(&mut self, stackmap: &[u8]) -> &mut Self {
        self.stackmap = stackmap.to_vec();
        self
    }

    /// Set the `log2` code alignment. Defaults to 4 (16-byte aligned code).
    pub fn align_log2(&mut self, align: u32) -> &mut Self {
        self.align_log2 = align;
        self
    }

    /// Set the packed `tier|pic|panic` flags.
    pub fn flags(&mut self, flags: u32) -> &mut Self {
        self.flags = flags;
        self
    }

    /// Add a relocation. Relocs are sorted by `code_off` on
    /// [`IngotBuilder::finish`].
    pub fn reloc(&mut self, reloc: Reloc) -> &mut Self {
        self.relocs.push(reloc);
        self
    }

    /// Finalize the ingot. Relocs are sorted by `code_off` and the header's
    /// offsets/lengths are filled in from the actual slices.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when a length or count does not fit a
    /// `u32`, and [`Error::Integrity`] when two relocs share a `code_off`.
    pub fn finish(mut self) -> Result<Ingot, Error> {
        self.relocs.sort_by_key(|r| r.code_off);
        // §2.5.6: relocs are "sorted by code_off"; duplicates would collide at
        // the same patch site, which is not a valid record. The spaces are
        // disjoint: a [`RelocKind::DataPtr`] record's `code_off` names a
        // RODATA offset (the patcher's site arithmetic runs on the
        // binding's rodata base), every other kind's names a CODE offset —
        // so a numeric tie across the two spaces patches two different
        // bytes and is not a collision (the W53 Location record's rodata
        // offset lands on a code offset whenever the fixture's file path
        // is short enough; the crate name must not decide the emit).
        let in_rodata_space = |kind: u8| RelocKind::from_code(kind) == Some(RelocKind::DataPtr);
        for pair in self.relocs.windows(2) {
            if pair[0].code_off == pair[1].code_off
                && in_rodata_space(pair[0].kind) == in_rodata_space(pair[1].kind)
            {
                return Err(Error::Integrity);
            }
        }
        for r in &self.relocs {
            if RelocKind::from_code(r.kind).is_none() {
                return Err(Error::Integrity);
            }
            if r.pad != [0; 3] {
                return Err(Error::Integrity);
            }
        }

        let code_len = u32::try_from(self.code.len()).map_err(|_| Error::Overflow)?;
        let reloc_count = u32::try_from(self.relocs.len()).map_err(|_| Error::Overflow)?;
        let rodata_len = u32::try_from(self.rodata.len()).map_err(|_| Error::Overflow)?;
        let unwind_len = u32::try_from(self.unwind.len()).map_err(|_| Error::Overflow)?;
        let stackmap_len = u32::try_from(self.stackmap.len()).map_err(|_| Error::Overflow)?;

        // §2.5.6 tiling: header(128), code, relocs, rodata, unwind, stackmap.
        let code_off = 128_u32;
        let reloc_off = code_off.checked_add(code_len).ok_or(Error::Overflow)?;
        let rodata_off = reloc_off
            .checked_add(reloc_count.checked_mul(16).ok_or(Error::Overflow)?)
            .ok_or(Error::Overflow)?;
        let unwind_off = rodata_off.checked_add(rodata_len).ok_or(Error::Overflow)?;
        let stackmap_off = unwind_off.checked_add(unwind_len).ok_or(Error::Overflow)?;

        let header = IngotHeader {
            magic: MAGIC,
            version: VERSION,
            key: *self.key.as_bytes(),
            symbol: self.symbol,
            code_len,
            reloc_count,
            rodata_len,
            unwind_len,
            stackmap_len,
            flags: self.flags,
            code_off,
            reloc_off,
            rodata_off,
            unwind_off,
            stackmap_off,
            align_log2: self.align_log2,
            reserved: [0; 32],
        };

        Ok(Ingot {
            header,
            code: self.code,
            relocs: self.relocs,
            rodata: self.rodata,
            unwind: self.unwind,
            stackmap: self.stackmap,
        })
    }
}

/// `AArch64` relocation encoders. §2.5.3 "assert these base words in tests".
///
/// Every function is a pure bit-arithmetic over `(pc, target)` → `u32`, so the
/// encoders are testable on any host without an `AArch64` target or execution.
/// The plan writes branch offsets as signed shifts (`(t-pc)>>2`); the encoders
/// below compute the same words with unsigned two's-complement wrapping
/// arithmetic (`target.wrapping_sub(pc) >> 2`) and mask to the instruction's
/// immediate field, which is bit-identical to the signed form — a backwards
/// branch wraps to a large `u64` whose low bits equal the negative offset's
/// two's-complement encoding.
pub mod aarch64 {
    /// `ADRP Xd`: base `0x9000_0000`; `imm21=((target&~0xFFF)-(pc&~0xFFF))>>12`.
    #[must_use]
    pub fn adrp(rd: u32, pc: u64, target: u64) -> u32 {
        // Two's-complement page offset, mirroring the plan's signed shift.
        let imm = (target & !0xFFF).wrapping_sub(pc & !0xFFF) >> 12;
        let lo = u32::try_from(imm & 3).unwrap_or(0);
        // The immediate is 21 bits: immlo is 2, immhi is 19 (bits 23:5).
        // Masking with 0x7FFF dropped the top four bits, so a target more
        // than 64 MiB (16 384 pages) from the pc encoded the wrong page —
        // the W55 chained-add crash read the GOT through page 0.
        let hi = u32::try_from((imm >> 2) & 0x7FFFF).unwrap_or(0);
        (1 << 31) | (lo << 29) | (0b10000 << 24) | (hi << 5) | rd
    }

    /// `ADD Xd, Xn, #imm12` (immediate): `0x9100_0000|(imm12<<10)|(rn<<5)|rd`.
    #[must_use]
    pub fn add(rd: u32, rn: u32, imm12: u32) -> u32 {
        0x9100_0000 | (imm12 << 10) | (rn << 5) | rd
    }

    /// `LDR Xt, [Xn, #imm12*8]`: `0xF940_0000|(imm12<<10)|(rn<<5)|rt`.
    #[must_use]
    pub fn ldr(rt: u32, rn: u32, imm12: u32) -> u32 {
        0xF940_0000 | (imm12 << 10) | (rn << 5) | rt
    }

    /// `BL target` (branch with link): `0x9400_0000|(((t-pc)>>2) & 0x3FF_FFFF)`.
    #[must_use]
    pub fn bl(pc: u64, target: u64) -> u32 {
        let offset = target.wrapping_sub(pc) >> 2 & 0x3FF_FFFF;
        0x9400_0000 | u32::try_from(offset).unwrap_or(0)
    }

    /// `B target` (branch): `0x1400_0000|(((t-pc)>>2) & 0x3FF_FFFF)`.
    #[must_use]
    pub fn b(pc: u64, target: u64) -> u32 {
        let offset = target.wrapping_sub(pc) >> 2 & 0x3FF_FFFF;
        0x1400_0000 | u32::try_from(offset).unwrap_or(0)
    }

    /// `BR Xn`: `0xD61F_0000|(rn<<5)`.
    #[must_use]
    pub fn br(rn: u32) -> u32 {
        0xD61F_0000 | (rn << 5)
    }

    /// `BLR Xn` (branch with link): `0xD63F_0000|(rn<<5)`. The GOT call
    /// trampoline uses it so the callee's `RET` returns past the call.
    #[must_use]
    pub fn blr(rn: u32) -> u32 {
        0xD63F_0000 | (rn << 5)
    }
}

/// x86-64 RIP-relative relocation encoders. §2.5.3.
pub mod x86_64 {
    /// `CALL rel32`: `0xE8 || le32(target-(pc+5))`. Returns 5 bytes.
    ///
    /// The displacement is a signed 32-bit value; it wraps modulo 2³².
    #[must_use]
    pub fn call(pc: u64, target: u64) -> [u8; 5] {
        let disp = u32::try_from(target.wrapping_sub(pc + 5) & 0xFFFF_FFFF).unwrap_or(0);
        let mut out = [0_u8; 5];
        out[0] = 0xE8;
        out[1..5].copy_from_slice(&disp.to_le_bytes());
        out
    }

    /// `MOV r64, [RIP+disp32]`: `REX.W + 0x8B + ModRM(00,reg,101) || le32(target-(pc+7))`.
    ///
    /// `reg` is the 3-bit register index (0–7) loaded into. Returns 7 bytes.
    /// The displacement is a signed 32-bit value; it wraps modulo 2³².
    #[must_use]
    pub fn load_rip(reg: u8, pc: u64, target: u64) -> [u8; 7] {
        let disp = u32::try_from(target.wrapping_sub(pc + 7) & 0xFFFF_FFFF).unwrap_or(0);
        let mut out = [0_u8; 7];
        out[0] = 0x48; // REX.W
        out[1] = 0x8B;
        out[2] = 0x05 | ((reg & 0x7) << 3); // ModRM(00, reg, rm=101)
        out[3..7].copy_from_slice(&disp.to_le_bytes());
        out
    }
}

/// The domain label a crate's ingot index keys itself under (§2.4.4/W12).
/// The crate name discriminates: two crates never alias their indexes.
pub const INGOT_INDEX_LABEL: &str = "smelt ingot index 1";

/// The CAS key of one crate's ingot index (§2.4.4, W12): the backend
/// emits one `Tag::Ingot` record per forge-covered body, keyed by the
/// §2.4.2 compile identity, and one `Tag::IngotIndex` record naming the
/// crate's emitted set. Domain-separated so an index never aliases a
/// content-addressed ingot or a certificate.
#[must_use]
pub fn crate_ingot_index_key(crate_name: &str) -> Key {
    Key::domain(INGOT_INDEX_LABEL, &[crate_name.as_bytes()])
}

/// The domain label a crate's ingot EMIT COUNT keys itself under (§5
/// W45's per-cycle evidence): the index record is latest-wins, so the
/// running little-endian u64 count under this domain — +1 per
/// `record_ingots` write — is the per-cycle Forge-emit attempt tally the
/// coverage fraction reads.
pub const INGOT_WRITE_COUNT_LABEL: &str = "smelt ingot write count 1";

/// The CAS key of one crate's running ingot-emit count (§5 W45).
#[must_use]
pub fn crate_ingot_write_count_key(crate_name: &str) -> Key {
    Key::domain(INGOT_WRITE_COUNT_LABEL, &[crate_name.as_bytes()])
}

/// The domain label a crate's covered-emit record keys itself under (§5
/// W46's coverage telemetry): the record carries the content key of the
/// identity derivation the crate's current ingot index belongs to, so a
/// stale index (an emit from an older source state) never vouches for a
/// newer attempt.
pub const COVERED_EMIT_LABEL: &str = "smelt covered emit 1";

/// The CAS key of one crate's covered-emit record (§5 W46): the 32-byte
/// content key of the `crate_identity_key` record the backend's
/// full-coverage emit was derived alongside. The driver's
/// artifact-of-record gate vouches the index against it — the index is
/// this attempt's emit only when the live identity record's key matches.
#[must_use]
pub fn covered_emit_key(crate_name: &str) -> Key {
    Key::domain(COVERED_EMIT_LABEL, &[crate_name.as_bytes()])
}

/// The domain label a crate's mixed-emit record keys itself under (§5
/// W58 — per-function backend mixing): the telemetry of an attempt whose
/// Forge emit covered part of the crate and refused the rest to the LLVM
/// tier. The record carries the content key of the identity derivation
/// the partial ingot index belongs to plus every refused body's symbol
/// and reason, so a stale partial index never vouches for a newer
/// attempt and the refusal story is explainable (`smelt why`).
pub const MIXED_EMIT_LABEL: &str = "smelt mixed emit 1";

/// The CAS key of one crate's mixed-emit record (§5 W58).
#[must_use]
pub fn mixed_emit_key(crate_name: &str) -> Key {
    Key::domain(MIXED_EMIT_LABEL, &[crate_name.as_bytes()])
}

/// The domain label the plugin's per-crate MIXED-EMIT COUNT keys itself
/// under (§5 W58): the mixed-emit record is latest-wins, so the running
/// little-endian u64 count under this domain — +1 per mixed record write —
/// is the per-cycle mixed-tier tally the coverage clause reads beside the
/// ingot-write and fallback counters.
pub const MIXED_EMIT_COUNT_LABEL: &str = "smelt mixed emit count 1";

/// The CAS key of one crate's running mixed-emit count (§5 W58).
#[must_use]
pub fn mixed_emit_count_key(crate_name: &str) -> Key {
    Key::domain(MIXED_EMIT_COUNT_LABEL, &[crate_name.as_bytes()])
}

/// One body the Forge tier refused on a mixed-emit attempt: the body's
/// stable symbol id (the same link id its ingots would carry) and the
/// lowering reason the LLVM tier's code answers for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedBody {
    /// Stable symbol id of the refused body owner.
    pub symbol: u64,
    /// The honest lowering refusal.
    pub reason: String,
}

/// A crate's mixed-emit record (§5 W58): the identity derivation this
/// attempt's partial ingot index belongs to, the number of covered
/// bodies, and the refused bodies in symbol order (INV-03 — the encoding
/// is deterministic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MixedEmitRecord {
    identity: [u8; 32],
    covered: u32,
    refused: Vec<RefusedBody>,
}

impl MixedEmitRecord {
    /// A record over `refused` (sorted by symbol — INV-03) and the
    /// identity key the partial index was derived alongside.
    #[must_use]
    pub fn new(identity: [u8; 32], covered: u32, mut refused: Vec<RefusedBody>) -> Self {
        refused.sort_by_key(|body| body.symbol);
        Self {
            identity,
            covered,
            refused,
        }
    }

    /// The identity derivation's content key.
    #[must_use]
    pub fn identity(&self) -> [u8; 32] {
        self.identity
    }

    /// The number of covered bodies the partial index names.
    #[must_use]
    pub fn covered(&self) -> u32 {
        self.covered
    }

    /// The refused bodies, in symbol order.
    #[must_use]
    pub fn refused(&self) -> &[RefusedBody] {
        &self.refused
    }

    /// Encode the record: magic, wire version, identity key, covered
    /// count, refused count, then each refused body's symbol and reason.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when a count does not fit the field
    /// that stores it — an honest error, never a silently clamped count.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::with_capacity(8 + 32 + 8 + self.refused.len() * 16);
        out.extend_from_slice(&MIXED_EMIT_MAGIC);
        out.extend_from_slice(&MIXED_EMIT_VERSION.to_le_bytes());
        out.extend_from_slice(&self.identity);
        out.extend_from_slice(&self.covered.to_le_bytes());
        let count = u32::try_from(self.refused.len()).map_err(|_| Error::Overflow)?;
        out.extend_from_slice(&count.to_le_bytes());
        for body in &self.refused {
            out.extend_from_slice(&body.symbol.to_le_bytes());
            let len = u32::try_from(body.reason.len()).map_err(|_| Error::Overflow)?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(body.reason.as_bytes());
        }
        Ok(out)
    }

    /// Decode a record written by [`MixedEmitRecord::encode`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the bytes end mid-record,
    /// [`Error::Integrity`] on a foreign magic/version or a non-UTF-8
    /// reason — a torn or foreign record is an error, never silent bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let head = bytes.get(..8).ok_or(Error::Truncated)?;
        if head[..4] != MIXED_EMIT_MAGIC {
            return Err(Error::Integrity);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&head[4..8]);
        if u32::from_le_bytes(version) != MIXED_EMIT_VERSION {
            return Err(Error::Integrity);
        }
        let identity: [u8; 32] = bytes
            .get(8..40)
            .ok_or(Error::Truncated)?
            .try_into()
            .map_err(|_| Error::Truncated)?;
        let mut at = 40;
        let read_u32 = |at: &mut usize| -> Result<u32, Error> {
            let raw = bytes.get(*at..*at + 4).ok_or(Error::Truncated)?;
            *at += 4;
            Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
        };
        let covered = read_u32(&mut at)?;
        let count = read_u32(&mut at)? as usize;
        let mut refused = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            let raw = bytes.get(at..at + 8).ok_or(Error::Truncated)?;
            let mut symbol = [0_u8; 8];
            symbol.copy_from_slice(raw);
            at += 8;
            let len = read_u32(&mut at)? as usize;
            let reason = bytes.get(at..at + len).ok_or(Error::Truncated)?;
            let reason = String::from_utf8(reason.to_vec()).map_err(|_| Error::Integrity)?;
            at += len;
            refused.push(RefusedBody {
                symbol: u64::from_le_bytes(symbol),
                reason,
            });
        }
        Ok(Self {
            identity,
            covered,
            refused,
        })
    }
}

/// On-media magic for a mixed-emit record: `SMME`.
const MIXED_EMIT_MAGIC: [u8; 4] = *b"SMME";

/// The mixed-emit record's wire format version.
const MIXED_EMIT_VERSION: u32 = 1;

/// A crate's ingot index: the sorted, deduplicated set of compile keys the
/// backend's W12 emit produced for the crate's forge-covered bodies
/// (§2.4.4 "Emit `IngotHeader + code + Reloc[] + rodata + unwind +
/// stackmap` into the CAS"). No item names and no item order — the same
/// discipline the §2.4.2 identity record keeps (INV-03/INV-04).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrateIngotIndex {
    keys: Vec<Key>,
}

impl CrateIngotIndex {
    /// An index over `keys`: sorted and deduplicated (INV-03 — the
    /// encoding is deterministic).
    #[must_use]
    pub fn new(mut keys: Vec<Key>) -> Self {
        keys.sort_unstable();
        keys.dedup();
        Self { keys }
    }

    /// The indexed ingot keys, in increasing order.
    #[must_use]
    pub fn keys(&self) -> &[Key] {
        &self.keys
    }

    /// Encode the index: magic, wire version, count, then the keys in
    /// increasing order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when the key count does not fit the
    /// field that stores it — an honest error, never a silently clamped
    /// count.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::with_capacity(12 + self.keys.len() * 32);
        out.extend_from_slice(&INGOT_INDEX_MAGIC);
        out.extend_from_slice(&INGOT_INDEX_VERSION.to_le_bytes());
        let count = u32::try_from(self.keys.len()).map_err(|_| Error::Overflow)?;
        out.extend_from_slice(&count.to_le_bytes());
        for key in &self.keys {
            out.extend_from_slice(key.as_bytes());
        }
        Ok(out)
    }

    /// Decode an index written by [`CrateIngotIndex::encode`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the bytes end mid-record, and
    /// [`Error::Integrity`] when the magic or wire version is not one this
    /// crate writes — a torn or foreign record is an error, never silent
    /// bytes (§3.6 invariant 5).
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let head = bytes.get(..12).ok_or(Error::Truncated)?;
        if head[..4] != INGOT_INDEX_MAGIC {
            return Err(Error::Integrity);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&head[4..8]);
        if u32::from_le_bytes(version) != INGOT_INDEX_VERSION {
            return Err(Error::Integrity);
        }
        let mut count = [0_u8; 4];
        count.copy_from_slice(&head[8..12]);
        let count = u32::from_le_bytes(count) as usize;
        let mut keys = Vec::with_capacity(count.min(4096));
        let mut at = 12;
        for _ in 0..count {
            let raw = bytes.get(at..at + 32).ok_or(Error::Truncated)?;
            let mut slot = [0_u8; 32];
            slot.copy_from_slice(raw);
            keys.push(Key::from_bytes(slot));
            at += 32;
        }
        Ok(Self { keys })
    }
}

/// On-media magic for an ingot index: `SMII`, "smelt ingot index".
const INGOT_INDEX_MAGIC: [u8; 4] = *b"SMII";

/// The ingot index's wire format version.
const INGOT_INDEX_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    use super::{IngotBuilder, Key, Reloc, RelocKind, aarch64, x86_64};

    fn key(seed: u8) -> Key {
        let mut raw = [0_u8; 32];
        raw[0] = seed;
        Key::from_bytes(raw)
    }

    #[test]
    fn adrp_base_word_matches_plan() {
        // Plan §2.5.3: base 0x9000_0000; imm=1 ⇒ (1<<29) ⇒ 0xB000_0000.
        assert_eq!(aarch64::adrp(0, 0x4000_0000, 0x4000_1000), 0xB000_0000);
    }

    #[test]
    fn add_and_ldr_pack_their_immediates() {
        assert_eq!(
            aarch64::add(0, 1, 0x42),
            0x9100_0000 | (0x42 << 10) | (1 << 5)
        );
        assert_eq!(
            aarch64::ldr(2, 3, 8),
            0xF940_0000 | (8 << 10) | (3 << 5) | 2
        );
    }

    #[test]
    fn bl_and_b_encode_signed_offsets() {
        // Forward and backward branches both encode via two's-complement
        // wrapping arithmetic, bit-identical to the plan's signed shift.
        assert_eq!(
            aarch64::bl(0x1000, 0x1100),
            0x9400_0000
                | u32::try_from(0x1100_u64.wrapping_sub(0x1000) >> 2 & 0x3FF_FFFF).unwrap_or(0)
        );
        assert_eq!(
            aarch64::b(0x2000, 0x1FF0),
            0x1400_0000
                | u32::try_from(0x1FF0_u64.wrapping_sub(0x2000) >> 2 & 0x3FF_FFFF).unwrap_or(0)
        );
    }

    #[test]
    fn br_packs_register() {
        assert_eq!(aarch64::br(16), 0xD61F_0000 | (16 << 5));
    }

    #[test]
    fn blr_packs_register() {
        assert_eq!(aarch64::blr(16), 0xD63F_0000 | (16 << 5));
    }

    #[test]
    fn x86_64_call_and_load_rip_match_plan() {
        let call = x86_64::call(0x1000, 0x1230);
        assert_eq!(call[0], 0xE8);
        assert_eq!(&call[1..5], (0x1230_u32.wrapping_sub(0x1005)).to_le_bytes());

        let mov = x86_64::load_rip(0, 0x2000, 0x2030);
        assert_eq!(mov[0], 0x48);
        assert_eq!(mov[1], 0x8B);
        assert_eq!(mov[2], 0x05);
        assert_eq!(&mov[3..7], (0x2030_u32.wrapping_sub(0x2007)).to_le_bytes());
    }

    #[test]
    fn ingot_round_trips() {
        let k = key(1);
        let mut builder = IngotBuilder::new(k);
        builder.symbol(0x99);
        builder.code(&[0x10, 0x20, 0x30, 0x40]);
        builder.rodata(b"abc");
        builder.reloc(Reloc::new(0, RelocKind::Bl, 0x42));
        let ingot = builder.finish().unwrap();
        let bytes = ingot.to_bytes();
        let reopened = super::Ingot::from_bytes(&bytes).unwrap();
        assert_eq!(reopened, ingot);
    }

    #[test]
    fn relocs_must_be_sorted_and_unique_by_code_off() {
        let k = key(2);
        let mut builder = IngotBuilder::new(k);
        // Inserted out of order; finish() sorts them.
        builder.reloc(Reloc::new(4, RelocKind::Bl, 0));
        builder.reloc(Reloc::new(0, RelocKind::Bl, 0));
        let ingot = builder.finish().unwrap();
        assert_eq!(ingot.relocs()[0].code_off, 0);
        assert_eq!(ingot.relocs()[1].code_off, 4);
    }

    #[test]
    fn duplicate_code_off_is_rejected() {
        let k = key(3);
        let mut builder = IngotBuilder::new(k);
        builder.reloc(Reloc::new(0, RelocKind::Bl, 0));
        builder.reloc(Reloc::new(0, RelocKind::Bl, 1));
        assert!(builder.finish().is_err());
    }

    #[test]
    fn from_bytes_rejects_truncated_and_bad_magic() {
        assert!(super::Ingot::from_bytes(&[]).is_err());
        let k = key(4);
        let ingot = IngotBuilder::new(k).finish().unwrap();
        let mut bytes = ingot.to_bytes();
        bytes[0] = 0; // corrupt magic
        assert!(super::Ingot::from_bytes(&bytes).is_err());
    }

    #[test]
    fn ingot_index_round_trips_sorted_and_domain_separated() {
        let index = super::CrateIngotIndex::new(vec![key(9), key(1), key(9)]);
        assert_eq!(index.keys(), &[key(1), key(9)], "sorted and deduplicated");
        let bytes = index.encode().unwrap();
        assert_eq!(super::CrateIngotIndex::decode(&bytes).unwrap(), index);
        // The crate name discriminates: two crates never alias indexes.
        assert_ne!(
            super::crate_ingot_index_key("liba"),
            super::crate_ingot_index_key("libb")
        );
        let mut corrupt = bytes.clone();
        corrupt[0] = 0; // corrupt magic
        assert!(super::CrateIngotIndex::decode(&corrupt).is_err());
        assert!(super::CrateIngotIndex::decode(&bytes[..8]).is_err());
    }
}
