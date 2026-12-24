//! On-media layouts. Every integer is little-endian. Payloads are 16-byte aligned.
//!
//! Head slots sit a sector apart so a torn write of one cannot touch the other.
//! Segment indexes are sorted by key. The `place` word stores `offset >> 4` in
//! the low 40 bits and a tag in the next 16.

use std::fmt;

use crate::error::Error;

/// Current on-media format.
pub const FORMAT_VERSION: u32 = 1;

/// Namespace written into every segment header.
pub const NAMESPACE: u64 = 1;

/// Bytes in one head slot.
pub const SLOT_LEN: usize = 64;

/// Offset of slot 0.
pub const SLOT0_OFF: usize = 0;

/// Offset of slot 1. A sector away from slot 0.
pub const SLOT1_OFF: usize = 4096;

/// Bytes occupied by the two slots and the gap between them.
pub const HEAD_BYTES: usize = 4160;

/// First legal segment offset. Page-aligned past the head.
pub const ARENA_OFF: usize = 8192;

/// High bit of a packed tag. Set when the record is executable.
pub const EXEC_BIT: u16 = 0x8000;

/// Low bits of a packed tag. The tag discriminant lives here.
pub const TAG_MASK: u16 = 0x7FFF;

/// Low bits of [`IndexEntry::place`] that store `offset >> 4`.
pub const PLACE_OFFSET_BITS: u32 = 40;

/// 32-byte content key.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key(pub(crate) [u8; 32]);

impl Key {
    /// Wraps 32 raw bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrows the raw bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// BLAKE3 of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        let started = std::time::Instant::now();
        let key = Self(*blake3::hash(bytes).as_bytes());
        crate::stats::add_us(
            crate::stats::CONTENT_HASH,
            crate::stats::elapsed_us(started.elapsed()),
        );
        crate::stats::add_bytes(crate::stats::CONTENT_HASH, bytes.len() as u64);
        crate::stats::bump(crate::stats::CONTENT_HASH);
        key
    }

    /// Domain-separated hash. Each part is length-prefixed so boundaries cannot alias.
    #[must_use]
    pub fn domain(label: &str, parts: &[&[u8]]) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(label.as_bytes());
        hasher.update(&[0]);
        for part in parts {
            let len = u64::try_from(part.len()).unwrap_or(u64::MAX);
            hasher.update(&len.to_le_bytes());
            hasher.update(part);
        }
        Self(*hasher.finalize().as_bytes())
    }

    /// First eight bytes as a big-endian integer, matching lexicographic key order.
    #[must_use]
    pub fn prefix(&self) -> u64 {
        let mut buf = [0_u8; 8];
        buf.copy_from_slice(&self.0[..8]);
        u64::from_be_bytes(buf)
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in &self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, formatter)
    }
}

/// Record class stored in the high half of [`IndexEntry::place`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Tag {
    /// A whole blob whose key is the BLAKE3 of its payload.
    Blob = 1,
    /// A [`crate::cut`] manifest of content-defined chunks.
    Chunked = 2,
    /// An ingot emitted by the codegen backend.
    Ingot = 3,
    /// Front-end metadata bytes.
    Metadata = 4,
    /// A `-Cincremental` session image.
    Incremental = 5,
    /// A stored test verdict.
    TestResult = 6,
    /// A generation certificate.
    Certificate = 7,
    /// A commit manifest chaining the previous tip to a data segment.
    Manifest = 8,
    /// A grouped read-list of input digests, partitioned into the five
    /// plan-named groups (source, deps, env, link, flags). One root keeps every
    /// listed record; [`crate::explain`] diffs two read-lists group by group.
    ReadList = 9,
    /// An immutable `.rlib`. Eligible for hardlink restore.
    Rlib = 10,
    /// A native object the §3.3 `cc` compilation produced. The record is
    /// content-addressed — the key is the BLAKE3 of the object bytes —
    /// while the cache decision that produced it keys by compiler, flags,
    /// and source content ([`crate::native_key`]).
    NativeObject = 11,
    /// A code→tests reverse index (`smelt test` postings). Maps each
    /// [`crate::CodeId`] the test suite entered to the test keys that entered
    /// it; [`crate::select`] returns the tests whose entered set intersects a
    /// changed set. One root keeps every recorded test key.
    Postings = 12,
    /// The per-crate fallback record (§2.4.5): the units stock rustc
    /// compiled this generation after Forge could not. Domain-keyed by
    /// generation, so it is not content-addressed.
    Fallback = 13,
    /// A proc-macro expansion the sandbox keyed (§3.1): the key is derived
    /// from the macro dylib, the input stream, the reads the sandbox
    /// recorded, and the checkout when the macro loads a manifest reader —
    /// never the BLAKE3 of the payload.
    Sandbox = 14,
    /// A crate's compile-identity record (§2.4.2, W10b): the sorted
    /// per-item compile-key set the codegen backend derived from live
    /// MIR. Domain-keyed by crate name, so it is not content-addressed.
    Identity = 15,
    /// A crate's ingot index (§2.4.4, W12): the sorted compile-key set of
    /// the ingot records the backend emitted for the crate's forge-covered
    /// bodies. Domain-keyed by crate name, so it is not content-addressed.
    IngotIndex = 16,
    /// A crate's behaviour-selection record (§2.4.2, W26): the sorted
    /// compile-key→`CodeId` bindings and the per-`#[test]` entered-code
    /// sets the codegen backend derived from live MIR. Domain-keyed by
    /// crate name, so it is not content-addressed.
    Selection = 17,
    /// A compiled executable a bin unit linked (§2.4.5, W37): the stock
    /// `--crate-type=bin --emit=link` artifact of record. Content-addressed
    /// — the key is the BLAKE3 of the executable bytes — exactly like a
    /// recorded `.rlib`.
    Binary = 18,
    /// A crate's covered-emit record (§5, W46): the content key of the
    /// `crate_identity_key` record the backend's full-coverage Forge emit
    /// (the crate's `Tag::IngotIndex`) was derived alongside. Domain-keyed
    /// by crate name; the driver's artifact-of-record gate vouches the
    /// index against it, so a stale index never serves old code.
    CoveredEmit = 19,
    /// The linked-ingot binding table a fully covered unit's build exports
    /// as the unit's artifact of record (§5, W46 — the W16 image link
    /// consumed by the build path). Content-addressed: the key is the
    /// BLAKE3 of the binding-table bytes, byte-identical across checkouts.
    IngotLink = 20,
    /// A crate's mixed-emit record (§5, W58): the per-function backend
    /// mixing telemetry — the 32-byte content key of the identity
    /// derivation the attempt's partial ingot index belongs to, plus every
    /// body the Forge tier refused and why. Domain-keyed by crate name.
    /// The stock LLVM tier compiles the refused bodies; the covered
    /// bodies still link through the image with the refused targets
    /// reserved as pending externs (`Image::bind_extern`).
    MixedEmit = 21,
}

impl Tag {
    /// Numeric discriminant without the executable bit.
    #[must_use]
    pub const fn code(self) -> u16 {
        match self {
            Self::Blob => 1,
            Self::Chunked => 2,
            Self::Ingot => 3,
            Self::Metadata => 4,
            Self::Incremental => 5,
            Self::TestResult => 6,
            Self::Certificate => 7,
            Self::Manifest => 8,
            Self::ReadList => 9,
            Self::Rlib => 10,
            Self::NativeObject => 11,
            Self::Postings => 12,
            Self::Fallback => 13,
            Self::Sandbox => 14,
            Self::Identity => 15,
            Self::IngotIndex => 16,
            Self::Selection => 17,
            Self::Binary => 18,
            Self::CoveredEmit => 19,
            Self::IngotLink => 20,
            Self::MixedEmit => 21,
        }
    }

    /// Packs the tag and the executable bit into the value stored on media.
    #[must_use]
    pub const fn pack(self, executable: bool) -> u16 {
        let bit = if executable { EXEC_BIT } else { 0 };
        self.code() | bit
    }

    /// Splits a packed tag. Unknown discriminants are rejected.
    #[must_use]
    pub const fn unpack(bits: u16) -> Option<(Self, bool)> {
        let executable = bits & EXEC_BIT != 0;
        let tag = match bits & TAG_MASK {
            1 => Self::Blob,
            2 => Self::Chunked,
            3 => Self::Ingot,
            4 => Self::Metadata,
            5 => Self::Incremental,
            6 => Self::TestResult,
            7 => Self::Certificate,
            8 => Self::Manifest,
            9 => Self::ReadList,
            10 => Self::Rlib,
            11 => Self::NativeObject,
            12 => Self::Postings,
            13 => Self::Fallback,
            14 => Self::Sandbox,
            15 => Self::Identity,
            16 => Self::IngotIndex,
            17 => Self::Selection,
            18 => Self::Binary,
            19 => Self::CoveredEmit,
            20 => Self::IngotLink,
            21 => Self::MixedEmit,
            _ => return None,
        };
        Some((tag, executable))
    }

    /// True when the key must equal the BLAKE3 of the payload.
    #[must_use]
    pub const fn content_addressed(self) -> bool {
        matches!(
            self,
            Self::Blob | Self::Rlib | Self::NativeObject | Self::Binary
        )
    }
}

/// Whether the packed tag marks an executable record.
#[must_use]
pub const fn exec_bit(bits: u16) -> bool {
    bits & EXEC_BIT != 0
}

/// 128-byte segment header.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SegHeader {
    /// `SMCS`.
    pub magic: [u8; 4],
    /// [`FORMAT_VERSION`].
    pub format: u32,
    /// Store namespace.
    pub namespace: u64,
    /// Index entry count.
    pub count: u32,
    /// Reserved. Always zero.
    pub pad: u32,
    /// Byte offset of the index from the start of the segment.
    pub index_off: u64,
    /// Smallest key in the index. Zero when `count` is zero.
    pub lowest_key: [u8; 32],
    /// Largest key in the index. Zero when `count` is zero.
    pub highest_key: [u8; 32],
    /// Reserved. Always zero.
    pub reserved: [u8; 32],
}

/// 48-byte sorted index entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct IndexEntry {
    /// Record key.
    pub key: [u8; 32],
    /// `offset >> 4` in bits 0..40, the packed tag in bits 40..56, and
    /// [`COLD_BIT`] in bit 56.
    pub place: u64,
    /// Payload length in bytes.
    pub len: u32,
    /// CRC32C of key, packed tag, and payload.
    pub crc: u32,
}

/// 48-byte segment footer. The digest covers every byte before itself.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SegFooter {
    /// `SMSE`.
    pub magic: [u8; 4],
    /// Index entry count. Matches the header.
    pub count: u32,
    /// Index offset. Matches the header.
    pub index_off: u64,
    /// BLAKE3 of every preceding byte.
    pub digest: [u8; 32],
}

const _: () = {
    assert!(core::mem::size_of::<SegHeader>() == 128);
    assert!(core::mem::size_of::<IndexEntry>() == 48);
    assert!(core::mem::size_of::<SegFooter>() == 48);
    assert!(core::mem::align_of::<IndexEntry>() <= 8);
};

/// Packs a 16-aligned segment-relative offset and a packed tag.
///
/// # Errors
///
/// Returns [`Error::Align`] when `offset` is not a multiple of 16, and
/// [`Error::Overflow`] when the shifted offset does not fit in 40 bits.
pub fn pack_place(offset: u64, tag: u16) -> Result<u64, Error> {
    if offset & 0xF != 0 {
        return Err(Error::Align);
    }
    let shifted = offset >> 4;
    if shifted >= 1_u64 << PLACE_OFFSET_BITS {
        return Err(Error::Overflow);
    }
    Ok(shifted | (u64::from(tag) << PLACE_OFFSET_BITS))
}

/// Inverse of [`pack_place`].
#[must_use]
pub fn unpack_place(place: u64) -> (u64, u16) {
    let mask = (1_u64 << PLACE_OFFSET_BITS) - 1;
    let offset = (place & mask) << 4;
    let tag_bits = (place >> PLACE_OFFSET_BITS) & u64::from(u16::MAX);
    let tag = u16::try_from(tag_bits).unwrap_or(0);
    (offset, tag)
}

/// Bit 56 of a packed place: the record's payload is stored in the cold
/// tier — zstd-compressed on the wire, decompressed before it is served
/// (§2.2.5 "Cold tier zstd; edit-loop records raw"). The bit sits above the
/// packed tag, so [`unpack_place`] never sees it.
pub const COLD_BIT: u64 = 1 << 56;

/// Marks a packed place as cold-tier stored.
#[must_use]
pub const fn place_mark_cold(place: u64) -> u64 {
    place | COLD_BIT
}

/// Whether a packed place marks a cold-tier record.
#[must_use]
pub const fn place_is_cold(place: u64) -> bool {
    place & COLD_BIT != 0
}

/// On-media head slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// Monotonic commit number. The slot lives at offset `(generation % 2) * 4096`.
    pub generation: u64,
    /// First eight bytes of the tip segment digest.
    pub seg_id: u64,
    /// Tip segment length in bytes.
    pub seg_len: u64,
    /// CRC32C of the tip segment.
    pub seg_crc: u32,
}

impl Slot {
    /// Serializes the slot, including its checksum.
    #[must_use]
    pub fn encode(self) -> [u8; SLOT_LEN] {
        let mut raw = [0_u8; SLOT_LEN];
        raw[..4].copy_from_slice(b"SMHS");
        raw[4..8].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
        raw[8..16].copy_from_slice(&self.generation.to_le_bytes());
        raw[16..24].copy_from_slice(&self.seg_id.to_le_bytes());
        raw[24..32].copy_from_slice(&self.seg_len.to_le_bytes());
        raw[32..36].copy_from_slice(&self.seg_crc.to_le_bytes());
        let checksum = crate::crc::crc32c(&raw[..60]);
        raw[60..64].copy_from_slice(&checksum.to_le_bytes());
        raw
    }

    /// Parses a slot.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`], [`Error::BadMagic`], or [`Error::BadCrc`].
    /// When `skip_crc` is set the slot checksum is ignored. That switch is the
    /// planted-bug control for the durability oracle.
    pub fn decode(raw: &[u8], skip_crc: bool) -> Result<Self, Error> {
        let raw = raw.get(..SLOT_LEN).ok_or(Error::Truncated)?;
        if &raw[..4] != b"SMHS" {
            return Err(Error::BadMagic);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&raw[4..8]);
        if u32::from_le_bytes(version) != FORMAT_VERSION {
            return Err(Error::BadMagic);
        }
        if !skip_crc {
            let mut stored = [0_u8; 4];
            stored.copy_from_slice(&raw[60..64]);
            if u32::from_le_bytes(stored) != crate::crc::crc32c(&raw[..60]) {
                return Err(Error::BadCrc);
            }
        }
        Ok(Self {
            generation: read_u64(&raw[8..16])?,
            seg_id: read_u64(&raw[16..24])?,
            seg_len: read_u64(&raw[24..32])?,
            seg_crc: read_u32(&raw[32..36])?,
        })
    }
}

pub(crate) fn read_u64(bytes: &[u8]) -> Result<u64, Error> {
    let mut buf = [0_u8; 8];
    buf.copy_from_slice(bytes.get(..8).ok_or(Error::Truncated)?);
    Ok(u64::from_le_bytes(buf))
}

pub(crate) fn read_u32(bytes: &[u8]) -> Result<u32, Error> {
    let mut buf = [0_u8; 4];
    buf.copy_from_slice(bytes.get(..4).ok_or(Error::Truncated)?);
    Ok(u32::from_le_bytes(buf))
}

pub(crate) fn align_up(value: usize, align: usize) -> Result<usize, Error> {
    debug_assert!(align.is_power_of_two());
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|sum| sum & !mask)
        .ok_or(Error::Overflow)
}

#[cfg(test)]
mod tests {
    use super::{Key, Slot, pack_place, unpack_place};

    #[test]
    fn slot_round_trip_rejects_a_flipped_checksum() {
        let slot = Slot {
            generation: 7,
            seg_id: 0x1122_3344_5566_7788,
            seg_len: 4096,
            seg_crc: 0xAABB_CCDD,
        };
        let mut raw = slot.encode();
        assert_eq!(Slot::decode(&raw, false).unwrap().generation, 7);
        raw[61] ^= 0xFF;
        assert!(Slot::decode(&raw, false).is_err());
        assert_eq!(Slot::decode(&raw, true).unwrap().generation, 7);
    }

    #[test]
    fn place_round_trip() {
        let packed = pack_place(4096, 0x8003).unwrap();
        assert_eq!(unpack_place(packed), (4096, 0x8003));
    }

    #[test]
    fn prefix_follows_lexicographic_order() {
        let mut low = [0_u8; 32];
        let mut high = [0_u8; 32];
        low[0] = 1;
        high[0] = 2;
        assert!(Key::from_bytes(low).prefix() < Key::from_bytes(high).prefix());
    }
}
