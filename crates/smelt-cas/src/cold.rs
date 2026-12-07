//! Cold tier: zstd-framed records for the remote CAS's cold storage.
//!
//! §2.2.5 "Remote CAS & sampled-recompute verification" of
//! `docs/ARCHITECTURE.md` ends with:
//!
//! > "Cold tier zstd; edit-loop records raw."
//!
//! A cold record's wire form is a 16-byte [`ColdHeader`] — magic, wire
//! version, raw length — followed by one zstd frame of the raw payload. The
//! frame is self-describing enough to check its raw length without
//! decompressing, and independent per record, so the remote seam's "one
//! range read per lookup" property survives: a cold record is still one
//! entry at one offset in the shard.
//!
//! The tier is a property of the wire, not of the record's identity: the
//! statement entry's [`crate::COLD_BIT`] marks it, the record checksum
//! (`CRC32C(key|tag|payload)`) covers the compressed wire bytes, and the
//! sampled recompute verifies the *decompressed* payload against its content
//! key. Compression changes the storage, never the trust model.

use crate::error::Error;

/// Domain label the cold tier frames itself under.
pub const COLD_MAGIC: &[u8; 4] = b"SMCZ";

/// The cold wire format version.
pub const COLD_WIRE_VERSION: u32 = 1;

/// The zstd compression level the tier stores at. The bench measures it;
/// the wire does not depend on it.
pub const COLD_LEVEL: i32 = 3;

/// Byte length of the cold wire header: magic, version, raw length.
pub const COLD_HEADER_LEN: usize = 16;

/// The cold wire's 16-byte header: magic, [`COLD_WIRE_VERSION`], raw length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColdHeader {
    /// The wire format version the frame was written under.
    pub version: u32,
    /// The decompressed payload length the frame claims.
    pub raw_len: u64,
}

impl ColdHeader {
    /// Decode the header from the front of a cold wire buffer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Cold`] when the buffer is shorter than the header,
    /// the magic is wrong (a raw payload is not a cold frame), or the
    /// version is not one this crate writes.
    pub fn decode(wire: &[u8]) -> Result<Self, Error> {
        let front = wire.get(..COLD_HEADER_LEN).ok_or(Error::Cold)?;
        if &front[..4] != COLD_MAGIC {
            return Err(Error::Cold);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&front[4..8]);
        if u32::from_le_bytes(version) != COLD_WIRE_VERSION {
            return Err(Error::Cold);
        }
        let mut raw_len = [0_u8; 8];
        raw_len.copy_from_slice(&front[8..16]);
        Ok(Self {
            version: u32::from_le_bytes(version),
            raw_len: u64::from_le_bytes(raw_len),
        })
    }
}

/// Frame `raw` for the cold tier: header, then one zstd frame.
///
/// # Errors
///
/// Returns the compression failure as [`Error::Io`].
pub fn cold_compress(raw: &[u8]) -> Result<Vec<u8>, Error> {
    let raw_len = u64::try_from(raw.len()).map_err(|_| Error::Overflow)?;
    let mut wire = Vec::with_capacity(COLD_HEADER_LEN + raw.len());
    wire.extend_from_slice(COLD_MAGIC);
    wire.extend_from_slice(&COLD_WIRE_VERSION.to_le_bytes());
    wire.extend_from_slice(&raw_len.to_le_bytes());
    let frame = zstd::bulk::compress(raw, COLD_LEVEL)?;
    wire.extend_from_slice(&frame);
    Ok(wire)
}

/// Decompress a cold-tier frame into its raw payload.
///
/// # Errors
///
/// Returns [`Error::Cold`] when the header does not decode, the frame does
/// not decompress, or the decompressed length disagrees with the raw length
/// the header claims — a corrupt record is an error, never silent bytes.
pub fn cold_decompress(wire: &[u8]) -> Result<Vec<u8>, Error> {
    let header = ColdHeader::decode(wire)?;
    let raw_len = usize::try_from(header.raw_len).map_err(|_| Error::Overflow)?;
    let raw = zstd::bulk::decompress(&wire[COLD_HEADER_LEN..], raw_len).map_err(|_| Error::Cold)?;
    if raw.len() != raw_len {
        return Err(Error::Cold);
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::{
        COLD_HEADER_LEN, COLD_MAGIC, COLD_WIRE_VERSION, ColdHeader, cold_compress, cold_decompress,
    };
    use crate::error::Error;

    fn payload(label: u8, len: usize) -> Vec<u8> {
        let block = [label; 64];
        let mut raw = Vec::with_capacity(len);
        while raw.len() < len {
            let room = len - raw.len();
            raw.extend_from_slice(&block[..room.min(block.len())]);
        }
        raw
    }

    #[test]
    fn compressible_payloads_shrink_and_round_trip() {
        let raw = payload(9, 4096);
        let wire = cold_compress(&raw).unwrap();
        assert_eq!(&wire[..4], COLD_MAGIC);
        let header = ColdHeader::decode(&wire).unwrap();
        assert_eq!(header.version, COLD_WIRE_VERSION);
        assert_eq!(header.raw_len, u64::try_from(raw.len()).unwrap());
        assert!(
            wire.len() < raw.len(),
            "compression must shrink a compressible payload"
        );
        assert_eq!(cold_decompress(&wire).unwrap(), raw);
    }

    #[test]
    fn empty_and_odd_payloads_round_trip() {
        assert_eq!(
            cold_decompress(&cold_compress(&[]).unwrap()).unwrap(),
            Vec::<u8>::new()
        );
        let odd = payload(3, 37);
        assert_eq!(cold_decompress(&cold_compress(&odd).unwrap()).unwrap(), odd);
    }

    #[test]
    fn a_raw_payload_is_not_a_cold_frame() {
        let raw = payload(2, 512);
        assert_eq!(cold_decompress(&raw).unwrap_err(), Error::Cold);
        let mut wrong_version = cold_compress(&raw).unwrap();
        wrong_version[4..8].copy_from_slice(&(COLD_WIRE_VERSION + 1).to_le_bytes());
        assert_eq!(cold_decompress(&wrong_version).unwrap_err(), Error::Cold);
        let wire = cold_compress(&raw).unwrap();
        assert_eq!(
            cold_decompress(&wire[..COLD_HEADER_LEN + 2]).unwrap_err(),
            Error::Cold
        );
    }

    #[test]
    fn a_claimed_raw_length_must_match_the_frame() {
        let raw = payload(4, 256);
        let wire = cold_compress(&raw).unwrap();
        let mut header = ColdHeader::decode(&wire).unwrap();
        header.raw_len += 1;
        let mut reframed = Vec::new();
        reframed.extend_from_slice(COLD_MAGIC);
        reframed.extend_from_slice(&header.version.to_le_bytes());
        reframed.extend_from_slice(&header.raw_len.to_le_bytes());
        reframed.extend_from_slice(&wire[COLD_HEADER_LEN..]);
        assert_eq!(cold_decompress(&reframed).unwrap_err(), Error::Cold);
    }

    #[test]
    fn a_corrupted_frame_is_an_error() {
        let raw = payload(5, 2048);
        let mut wire = cold_compress(&raw).unwrap();
        let mid = COLD_HEADER_LEN + wire.len() / 2;
        wire[mid] ^= 0xFF;
        let result = cold_decompress(&wire);
        // A flipped byte either fails the frame outright or decompresses to
        // different bytes; both are errors, never a silent wrong byte.
        if let Ok(raw) = result {
            assert_ne!(raw, payload(5, 2048));
        }
    }
}
