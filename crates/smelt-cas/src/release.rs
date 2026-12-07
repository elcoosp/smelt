//! Release export: the deterministic compact-layout binary + content UUID.
//!
//! §2.5.6 "Release export" of `docs/ARCHITECTURE.md`:
//!
//! > "Release export: compact layout (content-hash order), `pwritev` cold (one
//! > kernel pass) or `clonefile(prev)` + `pwrite` changed pages + rehash only
//! > changed code-signature pages (~µs/page). Incremental link ~1–3 ms; full
//! > link only cold or layout-changing."
//!
//! §4.2 M4 deliverable names the "deterministic content UUID"; the M4 gate and
//! §3.6 invariant 3 state the contract:
//!
//! > "Determinism: build twice → same bytes; cross-host identical." (§3.6 inv 3)
//! > "build-twice byte-identity; cross-host (macOS/Linux) identical bytes." (§4.2 M4 gate)
//!
//! A [`Release`] is the cold-path release image: every ingot the build emitted,
//! sorted by its compile key (content-hash order) and concatenated, stamped with
//! a deterministic content UUID. The image is a pure function of the ingot set —
//! no host, path, or timestamp leaks — so two builds of the same inputs produce
//! byte-identical images on macOS and Linux alike. [`Link::release`] fetches
//! each ingot from the CAS by its compile key and builds the image, so the
//! release path reads recorded outputs and never host-relative state.
//!
//! The `clonefile(prev)` + `pwrite`-changed-pages incremental and the per-page
//! code-signature rehash are §2.5.6 optimizations on top of this deterministic
//! core; the cold `pwritev` path here is what the M4 gate (byte-identity and
//! cross-host determinism) is proven against.

use bytemuck::{Pod, Zeroable, bytes_of, try_pod_read_unaligned};

use crate::engine::Store;
use crate::error::Error;
use crate::format::{Key, Tag};
use crate::ingot::{Ingot, IngotHeader};

/// On-media magic for a release image.
pub const MAGIC: [u8; 4] = *b"SMRX";

/// Current release image version.
pub const VERSION: u32 = 1;

/// The domain label every content UUID is hashed under, so a release UUID can
/// never alias a content-addressed blob or a read-list key.
pub const RELEASE_LABEL: &str = "smelt release";

/// 64-byte release image header.
///
/// `bytemuck::Pod+Zeroable` so the image is cast in place after a one-time
/// layout assert — no deserialize.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct ReleaseHeader {
    /// `"SMRX"`.
    pub magic: [u8; 4],
    /// [`crate::FORMAT_VERSION`].
    pub version: u32,
    /// Number of ingots in the body.
    pub ingot_count: u32,
    /// Reserved. Always zero.
    pub pad: u32,
    /// Deterministic content UUID: [`Key::domain`] over the body.
    pub uuid: [u8; 32],
    /// Body length in bytes.
    pub total_len: u64,
    /// Reserved. Always zero.
    pub reserved: [u8; 8],
}

const _: () = {
    assert!(core::mem::size_of::<ReleaseHeader>() == 64);
    assert!(core::mem::offset_of!(ReleaseHeader, magic) == 0);
    assert!(core::mem::offset_of!(ReleaseHeader, version) == 4);
    assert!(core::mem::offset_of!(ReleaseHeader, ingot_count) == 8);
    assert!(core::mem::offset_of!(ReleaseHeader, uuid) == 16);
    assert!(core::mem::offset_of!(ReleaseHeader, total_len) == 48);
    assert!(core::mem::offset_of!(ReleaseHeader, reserved) == 56);
};

/// The deterministic compact-layout release image.
///
/// Built with [`Release::build`] from a set of `(compile key, ingot)` pairs and
/// reopened with [`Release::from_bytes`]. The body is the concatenation of the
/// ingots' serialized records in increasing compile-key order, so the image is
/// a pure function of the ingot set and reopens byte-identically across hosts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    header: ReleaseHeader,
    body: Vec<u8>,
}

impl Release {
    /// Build the release image from `ingots`.
    ///
    /// Each ingot is verified against the compile key it claims (the CAS key it
    /// is stored under), then the set is sorted by compile key (content-hash
    /// order) and concatenated, and the deterministic content UUID is stamped.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Integrity`] when an ingot's header key disagrees with
    /// the compile key it is paired with, and [`Error::Overflow`] when a count
    /// or length does not fit its field.
    pub fn build(ingots: &[(Key, Ingot)]) -> Result<Self, Error> {
        let mut pairs: Vec<(Key, Ingot)> = Vec::with_capacity(ingots.len());
        for (key, ingot) in ingots {
            if Key::from_bytes(ingot.header().key) != *key {
                return Err(Error::Integrity);
            }
            pairs.push((*key, ingot.clone()));
        }
        // §2.5.6: "compact layout (content-hash order)".
        pairs.sort_by_key(|(key, _)| *key);

        let mut body = Vec::new();
        for (_, ingot) in &pairs {
            body.extend_from_slice(&ingot.to_bytes());
        }
        let uuid = Self::uuid_of(&body);
        let total_len = u64::try_from(body.len()).map_err(|_| Error::Overflow)?;
        let ingot_count = u32::try_from(pairs.len()).map_err(|_| Error::Overflow)?;
        let header = ReleaseHeader {
            magic: MAGIC,
            version: VERSION,
            ingot_count,
            pad: 0,
            uuid: *uuid.as_bytes(),
            total_len,
            reserved: [0; 8],
        };
        Ok(Self { header, body })
    }

    /// The deterministic content UUID: a domain-separated BLAKE3 over the body.
    #[must_use]
    pub fn uuid(&self) -> Key {
        Key::from_bytes(self.header.uuid)
    }

    /// The serialized image: header followed by the body. Re-feeding it to
    /// [`Release::from_bytes`] is byte-identical to the release that produced it.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.body.len());
        out.extend_from_slice(bytes_of(&self.header));
        out.extend_from_slice(&self.body);
        out
    }

    /// Parse a release image.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the buffer is too short, [`Error::Align`]
    /// when the header cannot be cast, [`Error::BadMagic`] when the magic or
    /// version is wrong, and [`Error::Integrity`] when the stored length or UUID
    /// disagrees with the body.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        let header_bytes = bytes.get(..64).ok_or(Error::Truncated)?;
        let header: ReleaseHeader =
            try_pod_read_unaligned(header_bytes).map_err(|_| Error::Align)?;
        if header.magic != MAGIC {
            return Err(Error::BadMagic);
        }
        if header.version != VERSION {
            return Err(Error::BadMagic);
        }
        let total_len = usize::try_from(header.total_len).map_err(|_| Error::Overflow)?;
        let body = bytes
            .get(64..64 + total_len)
            .ok_or(Error::Truncated)?
            .to_vec();
        // The UUID must agree with the body: a torn or edited image is rejected.
        if Self::uuid_of(&body) != Key::from_bytes(header.uuid) {
            return Err(Error::Integrity);
        }
        Ok(Self { header, body })
    }

    /// Number of ingots in the body.
    #[must_use]
    pub const fn ingot_count(&self) -> u32 {
        self.header.ingot_count
    }

    /// The image body: concatenated ingot records in content-hash order.
    #[must_use]
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The compile keys of the ingots in the body, in content-hash order.
    ///
    /// Walks the body record by record, reading each 128-byte [`IngotHeader`] to
    /// find the next record boundary. The order is the §2.5.6 compact-layout
    /// order the release was built in.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] or [`Error::Integrity`] when the body is not
    /// a sequence of valid ingot records.
    pub fn ingot_keys(&self) -> Result<Vec<Key>, Error> {
        let mut keys = Vec::with_capacity(usize::try_from(self.header.ingot_count).unwrap_or(0));
        let mut at = 0;
        while at < self.body.len() {
            let header_bytes = self.body.get(at..at + 128).ok_or(Error::Truncated)?;
            let header: IngotHeader =
                try_pod_read_unaligned(header_bytes).map_err(|_| Error::Align)?;
            keys.push(Key::from_bytes(header.key));
            let record_len = record_len(&header)?;
            at = at.checked_add(record_len).ok_or(Error::Overflow)?;
        }
        Ok(keys)
    }

    /// The deterministic content UUID of `body`.
    fn uuid_of(body: &[u8]) -> Key {
        Key::domain(RELEASE_LABEL, &[body])
    }
}

/// Byte length of one serialized ingot record, from its header's offset/length
/// fields. The record is `IngotHeader + code + relocs + rodata`, so its length
/// is `rodata_off + rodata_len`.
fn record_len(header: &IngotHeader) -> Result<usize, Error> {
    let rodata_off = usize::try_from(header.rodata_off).map_err(|_| Error::Overflow)?;
    let rodata_len = usize::try_from(header.rodata_len).map_err(|_| Error::Overflow)?;
    rodata_off.checked_add(rodata_len).ok_or(Error::Overflow)
}

/// The release link: fetch every ingot from the CAS by its compile key and build
/// the deterministic image.
///
/// [`Link::release`] reads recorded outputs from the store, so the release path
/// never depends on host-relative state.
pub trait Link {
    /// Fetch each ingot stored under `keys` and build the [`Release`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when a key is absent from the committed
    /// generation, [`Error::Integrity`] when a fetched record is not an ingot or
    /// fails to parse, and the store's own errors otherwise.
    fn release(&self, keys: &[Key]) -> Result<Release, Error>;
}

impl<S: Store + ?Sized> Link for S {
    fn release(&self, keys: &[Key]) -> Result<Release, Error> {
        let mut ingots: Vec<(Key, Ingot)> = Vec::with_capacity(keys.len());
        for key in keys {
            let Some((tag, bytes)) = self.get(key)? else {
                return Err(Error::NotFound);
            };
            let (kind, _) = Tag::unpack(tag).ok_or(Error::Integrity)?;
            if kind != Tag::Ingot {
                return Err(Error::Integrity);
            }
            let ingot = Ingot::from_bytes(&bytes)?;
            ingots.push((*key, ingot));
        }
        Release::build(&ingots)
    }
}

#[cfg(test)]
mod tests {
    use super::{MAGIC, Release, ReleaseHeader};
    use crate::format::Key;

    #[test]
    fn header_is_sixty_four_bytes_with_pinned_offsets() {
        assert_eq!(core::mem::size_of::<ReleaseHeader>(), 64);
    }

    #[test]
    fn uuid_of_is_stable_and_domain_separated() {
        let body = b"release body";
        let a = Release::uuid_of(body);
        let b = Release::uuid_of(body);
        assert_eq!(a, b);
        // The label keeps a release UUID out of the blob key space and out of
        // the read-list key space.
        assert_ne!(a, Key::of(body));
        assert_ne!(a, Key::domain("smelt readlist", &[body]));
        let header = ReleaseHeader {
            magic: MAGIC,
            version: 1,
            ingot_count: 0,
            pad: 0,
            uuid: *a.as_bytes(),
            total_len: 0,
            reserved: [0; 8],
        };
        assert_eq!(header.magic, *b"SMRX", "the on-media magic is pinned");
        assert_eq!(header.uuid, *a.as_bytes());
    }
}
