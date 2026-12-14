//! Segment builder and checker.
//!
//! A segment is a header, 16-aligned payloads, a sorted index, and a footer
//! whose BLAKE3 covers every preceding byte. Callers address payloads with
//! the relative offset packed into [`crate::format::IndexEntry::place`].

use bytemuck::bytes_of;

use crate::crc::{crc32c, crc32c_parts};
use crate::error::Error;
use crate::format::{
    FORMAT_VERSION, IndexEntry, Key, NAMESPACE, SegHeader, Tag, align_up, pack_place, read_u32,
    read_u64,
};

/// One record queued into [`build`].
pub struct Record<'a> {
    /// Content or logical key.
    pub key: Key,
    /// Packed tag, including the executable bit.
    pub tag: u16,
    /// Payload bytes. Not copied until [`build`].
    pub bytes: &'a [u8],
}

/// A sealed segment and the checksums the head slot records.
pub struct Built {
    /// Exact segment bytes, including zero padding to 16.
    pub bytes: Vec<u8>,
    /// Footer digest.
    pub digest: [u8; 32],
    /// CRC32C of `bytes`.
    pub crc: u32,
    /// The sorted index the bytes carry — the delta link's cache entry
    /// without a re-parse (§5 W43's residual fix: the commit hands the
    /// chain cache the index it just built).
    pub index: Vec<IndexEntry>,
}

/// Builds a segment. `records` must be sorted by key and contain no duplicates.
///
/// # Errors
///
/// Returns [`Error::Overflow`] or [`Error::Align`] when a length or offset does
/// not fit the on-media fields, and [`Error::Layout`] when the records are not
/// strictly sorted.
pub fn build(records: &[Record<'_>]) -> Result<Built, Error> {
    if !sorted_unique(records) {
        return Err(Error::Layout);
    }
    let count = u32::try_from(records.len()).map_err(|_| Error::Overflow)?;
    let mut cursor = size_of::<SegHeader>();
    for record in records {
        cursor = align_up(cursor, 16)?;
        cursor = cursor
            .checked_add(record.bytes.len())
            .ok_or(Error::Overflow)?;
    }
    let index_off = align_up(cursor, 8)?;
    let index_bytes = records
        .len()
        .checked_mul(size_of::<IndexEntry>())
        .ok_or(Error::Overflow)?;
    let footer_off = index_off.checked_add(index_bytes).ok_or(Error::Overflow)?;
    let digest_at = footer_off.checked_add(16).ok_or(Error::Overflow)?;
    let total = align_up(digest_at.checked_add(32).ok_or(Error::Overflow)?, 16)?;

    let mut bytes = vec![0_u8; total];
    let mut index = Vec::with_capacity(records.len());
    cursor = size_of::<SegHeader>();
    for record in records {
        cursor = align_up(cursor, 16)?;
        let end = cursor + record.bytes.len();
        bytes
            .get_mut(cursor..end)
            .ok_or(Error::Truncated)?
            .copy_from_slice(record.bytes);
        let place = pack_place(
            u64::try_from(cursor).map_err(|_| Error::Overflow)?,
            record.tag,
        )?;
        let len = u32::try_from(record.bytes.len()).map_err(|_| Error::Overflow)?;
        index.push(IndexEntry {
            key: *record.key.as_bytes(),
            place,
            len,
            crc: entry_crc(&record.key, record.tag, record.bytes),
        });
        cursor = end;
    }

    let lowest = records
        .first()
        .map_or([0_u8; 32], |record| *record.key.as_bytes());
    let highest = records
        .last()
        .map_or([0_u8; 32], |record| *record.key.as_bytes());
    let header = SegHeader {
        magic: *b"SMCS",
        format: FORMAT_VERSION,
        namespace: NAMESPACE,
        count,
        pad: 0,
        index_off: u64::try_from(index_off).map_err(|_| Error::Overflow)?,
        lowest_key: lowest,
        highest_key: highest,
        reserved: [0_u8; 32],
    };
    bytes
        .get_mut(..size_of::<SegHeader>())
        .ok_or(Error::Truncated)?
        .copy_from_slice(bytes_of(&header));
    let index_end = index_off + index_bytes;
    let index_dst = bytes
        .get_mut(index_off..index_end)
        .ok_or(Error::Truncated)?;
    index_dst.copy_from_slice(bytemuck::cast_slice(&index));

    let footer_len_at = footer_off;
    bytes
        .get_mut(footer_len_at..footer_len_at + 4)
        .ok_or(Error::Truncated)?
        .copy_from_slice(b"SMSE");
    bytes
        .get_mut(footer_off + 4..footer_off + 8)
        .ok_or(Error::Truncated)?
        .copy_from_slice(&count.to_le_bytes());
    let index_off_bytes = u64::try_from(index_off)
        .map_err(|_| Error::Overflow)?
        .to_le_bytes();
    bytes
        .get_mut(footer_off + 8..footer_off + 16)
        .ok_or(Error::Truncated)?
        .copy_from_slice(&index_off_bytes);

    let digest = *blake3::hash(bytes.get(..digest_at).ok_or(Error::Truncated)?).as_bytes();
    bytes
        .get_mut(digest_at..digest_at + 32)
        .ok_or(Error::Truncated)?
        .copy_from_slice(&digest);
    let crc = crc32c(&bytes);
    Ok(Built {
        bytes,
        digest,
        crc,
        index,
    })
}

/// CRC32C of the key, the packed tag, and the payload.
#[must_use]
pub fn entry_crc(key: &Key, tag: u16, payload: &[u8]) -> u32 {
    crc32c_parts(&[key.as_bytes(), &tag.to_le_bytes(), payload])
}

/// A structurally validated segment: its self-consistent header, footer,
/// and sorted index, with the total length the header fields imply.
pub struct ParsedStructure<'a> {
    /// Sorted index.
    pub index: &'a [IndexEntry],
    /// The segment's total length (payloads and all, padding included) —
    /// the walk's step.
    pub len: usize,
}

/// Validates the segment at `offset` WITHOUT reading or hashing its
/// payloads (§5 W43's residual fix): the header and footer fields agree,
/// the index is sorted and in bounds, and the length follows from the
/// header. The whole-segment BLAKE3 digest stays the build time's own
/// check plus the head slot's CRC32C claim at open (the claim covers
/// every byte, so a rotted segment fails its slot and rolls back), and
/// every served record re-verifies its own CRC and content address at
/// serve time (§3.6 invariant 5: never wrong bytes). This is what keeps
/// an open O(index bytes) instead of O(store bytes) — the walk touches
/// no payload byte.
///
/// # Errors
///
/// Returns [`Error::Truncated`], [`Error::BadMagic`], [`Error::Integrity`],
/// or [`Error::Align`] when the bytes are not a well-formed segment.
pub fn parse_structure(mapping: &[u8], offset: usize) -> Result<ParsedStructure<'_>, Error> {
    let header_bytes = mapping
        .get(offset..offset + size_of::<SegHeader>())
        .ok_or(Error::Truncated)?;
    let header: SegHeader =
        bytemuck::try_pod_read_unaligned(header_bytes).map_err(|_| Error::Align)?;
    if &header.magic != b"SMCS" || header.format != FORMAT_VERSION || header.namespace != NAMESPACE
    {
        return Err(Error::BadMagic);
    }
    let index_off = usize::try_from(header.index_off).map_err(|_| Error::Overflow)?;
    let count = usize::try_from(header.count).map_err(|_| Error::Overflow)?;
    let index_bytes = count
        .checked_mul(size_of::<IndexEntry>())
        .ok_or(Error::Overflow)?;
    let footer_off = index_off.checked_add(index_bytes).ok_or(Error::Overflow)?;
    let digest_at = footer_off.checked_add(16).ok_or(Error::Overflow)?;
    let total = align_up(digest_at.checked_add(32).ok_or(Error::Overflow)?, 16)?;
    let bytes = mapping
        .get(offset..offset + total)
        .ok_or(Error::Truncated)?;
    if &bytes[footer_off..footer_off + 4] != b"SMSE" {
        return Err(Error::BadMagic);
    }
    if read_u32(&bytes[footer_off + 4..footer_off + 8])? != header.count {
        return Err(Error::Integrity);
    }
    if read_u64(&bytes[footer_off + 8..footer_off + 16])? != header.index_off {
        return Err(Error::Integrity);
    }
    let index_raw = bytes
        .get(index_off..index_off + index_bytes)
        .ok_or(Error::Truncated)?;
    let index: &[IndexEntry] = bytemuck::try_cast_slice(index_raw).map_err(|_| Error::Align)?;
    if !index_sorted(index) {
        return Err(Error::Integrity);
    }
    if count > 0
        && (index[0].key != header.lowest_key || index[count - 1].key != header.highest_key)
    {
        return Err(Error::Integrity);
    }
    Ok(ParsedStructure { index, len: total })
}

/// Payload addressed by an index entry.
///
/// # Errors
///
/// Returns [`Error::Truncated`] or [`Error::Integrity`] when the entry does not
/// describe a payload inside `segment` or the entry checksum fails.
pub fn payload<'a>(segment: &'a [u8], entry: &IndexEntry) -> Result<(u16, &'a [u8]), Error> {
    let (relative, tag) = crate::format::unpack_place(entry.place);
    let start = usize::try_from(relative).map_err(|_| Error::Overflow)?;
    let len = usize::try_from(entry.len).map_err(|_| Error::Overflow)?;
    let end = start.checked_add(len).ok_or(Error::Overflow)?;
    let bytes = segment.get(start..end).ok_or(Error::Truncated)?;
    let key = Key::from_bytes(entry.key);
    if entry.crc != entry_crc(&key, tag, bytes) {
        return Err(Error::Integrity);
    }
    if let Some((kind, _)) = Tag::unpack(tag) {
        if kind.content_addressed() && Key::of(bytes) != key {
            return Err(Error::WrongBytes);
        }
    } else {
        return Err(Error::Integrity);
    }
    Ok((tag, bytes))
}

fn sorted_unique(records: &[Record<'_>]) -> bool {
    records.windows(2).all(|pair| pair[0].key < pair[1].key)
}

fn index_sorted(index: &[IndexEntry]) -> bool {
    index.windows(2).all(|pair| pair[0].key < pair[1].key)
}

#[cfg(test)]
mod tests {
    use super::{Record, build, parse_structure, payload};
    use crate::format::{Key, Tag};

    #[test]
    fn round_trip_one_record() {
        let body = b"smelt";
        let key = Key::of(body);
        let built = build(&[Record {
            key,
            tag: Tag::Blob.pack(false),
            bytes: body,
        }])
        .unwrap();
        let parsed = parse_structure(&built.bytes, 0).unwrap();
        assert_eq!(parsed.len, built.bytes.len());
        let (_tag, got) = payload(&built.bytes, &parsed.index[0]).unwrap();
        assert_eq!(got, body);
    }
}
