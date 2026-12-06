//! Content-defined chunk tier (`FastCDC`).
//!
//! §2.2.3: whole-file blobs for identical artifacts, and content-defined
//! chunks (avg 8 KiB, min 2 KiB, max 64 KiB) for near-duplicate artifacts so
//! identical chunks are stored once. [`cut`] splits a buffer at boundaries
//! determined by the bytes themselves, so a one-byte edit moves only the
//! boundary at and after it — every prior chunk is shared verbatim.

use crate::format::Key;

/// Average chunk size.
pub const CHUNK_AVG: usize = 8 * 1024;
/// Minimum chunk size. No cut is taken before this many bytes.
pub const CHUNK_MIN: usize = 2 * 1024;
/// Maximum chunk size. A chunk never exceeds this.
pub const CHUNK_MAX: usize = 64 * 1024;

/// `log2(CHUNK_AVG)`. The mask widths ride on this.
const BITS: u32 = 13;
const _: () = assert!(CHUNK_AVG == 1 << BITS);

/// Small-phase mask (fewer bits → easier cut → smaller chunks below average).
const MASK_S: u64 = (1_u64 << (BITS - 2)) - 1;
/// Large-phase mask (more bits → harder cut → larger chunks above average).
const MASK_L: u64 = (1_u64 << (BITS + 2)) - 1;

/// A content-defined chunk: its BLAKE3 digest, byte offset, and length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chunk {
    /// BLAKE3 of the chunk's bytes.
    pub digest: Key,
    /// Byte offset of the chunk within the original buffer.
    pub offset: u64,
    /// Chunk length in bytes.
    pub len: u32,
}

/// Deterministic gear table for the rolling hash. Generated at compile time
/// from a splitmix64-style LCG so the cut points are stable across builds and
/// hosts.
static GEAR: [u64; 256] = gear_table();

const fn gear_table() -> [u64; 256] {
    let mut table = [0_u64; 256];
    let mut state: u64 = 0x3CB6_DF12_F57B_9E1A;
    let mut i = 0_usize;
    while i < 256 {
        // splitmix64: every output bit is well-mixed, so the rolling hash's
        // low bits vary byte to byte instead of being pinned by early bytes.
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z = z ^ (z >> 31);
        table[i] = z;
        i += 1;
    }
    table
}

/// Length of the first chunk in `data`, honoring [`CHUNK_MIN`], [`CHUNK_AVG`],
/// and [`CHUNK_MAX`].
fn cut_point(data: &[u8]) -> usize {
    let n = data.len();
    let cap = n.min(CHUNK_MAX);
    if cap <= CHUNK_MIN {
        return n;
    }
    let mut hash: u64 = 0;
    for (i, &byte) in data.iter().take(cap).enumerate() {
        hash = (hash << 1).wrapping_add(GEAR[usize::from(byte)]);
        if i < CHUNK_MIN {
            continue;
        }
        let mask = if i < CHUNK_AVG { MASK_S } else { MASK_L };
        if hash & mask == 0 {
            return i + 1;
        }
    }
    cap
}

/// Split `data` into content-defined chunks.
///
/// The chunks tile `data` exactly: their offsets and lengths sum to
/// `data.len()`, each length lies in `[CHUNK_MIN, CHUNK_MAX]`, and a one-byte
/// edit can only change the boundary at and after the edit.
#[must_use]
pub fn cut(data: &[u8]) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    let mut offset = 0_usize;
    while offset < data.len() {
        let len = cut_point(&data[offset..]);
        let bytes = &data[offset..offset + len];
        chunks.push(Chunk {
            digest: Key::of(bytes),
            offset: u64::try_from(offset).unwrap_or(u64::MAX),
            len: u32::try_from(len).unwrap_or(u32::MAX),
        });
        offset += len;
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::{CHUNK_MAX, CHUNK_MIN, cut};

    #[test]
    fn empty_input_yields_no_chunks() {
        assert_eq!(cut(&[]).len(), 0);
    }

    #[test]
    fn small_input_is_one_chunk() {
        let chunks = cut(&[0_u8; CHUNK_MIN]);
        assert_eq!(chunks.len(), 1);
        assert_eq!(usize::try_from(chunks[0].len).unwrap(), CHUNK_MIN);
    }

    #[test]
    fn chunks_tile_the_buffer_and_respect_bounds() {
        let mut body = vec![0_u8; CHUNK_MAX * 3];
        let mut s: u64 = 0xDEAD_BEEF_CAFE_BABE;
        for (i, byte) in body.iter_mut().enumerate() {
            s = s
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            *byte = u8::try_from((s ^ u64::try_from(i).unwrap_or(0)) >> 56).unwrap_or(0);
        }
        let chunks = cut(&body);
        assert!(
            chunks
                .iter()
                .all(|c| c.len <= u32::try_from(CHUNK_MAX).unwrap_or_default())
        );
        assert!(
            chunks
                .iter()
                .rev()
                .skip(1)
                .all(|c| c.len >= u32::try_from(CHUNK_MIN).unwrap_or_default()),
            "every non-final chunk must respect CHUNK_MIN"
        );
        assert_eq!(
            chunks.iter().map(|c| u64::from(c.len)).sum::<u64>(),
            u64::try_from(body.len()).unwrap()
        );
    }
}
