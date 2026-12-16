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
//! [`incremental_export`] is the incremental half of §2.5.6's export sentence:
//! `clonefile(prev)` — the §2.2.4 ladder's zero-copy clone rung, `FICLONERANGE`
//! on Linux and `clonefile` on macOS — plus `pwrite` changed pages, with the
//! cold image as the ground truth the result is verified against before it is
//! served (§3.6 invariants 3 and 5; [`planted_incremental_page_skip`] is the
//! §3.7 control that proves the verification has teeth). The per-page
//! code-signature rehash counts zero pages on this format: the §2.5.6 release
//! carries no code-signature section — the ad-hoc signature is macOS's, whose
//! side of the §2.5.2 dual map is deferred — so the rehash term has nothing to
//! rehash, and the report says so.

use std::fs;
use std::path::{Path, PathBuf};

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
/// fields. The record is `IngotHeader + code + relocs + rodata + unwind +
/// stackmap`, tiled in that order (§2.5.6), so its length is
/// `stackmap_off + stackmap_len` — the last section's end. The D-08 unwind
/// registration (§5 W21) fills the unwind section on real emitted records,
/// so the pre-W21 `rodata_off + rodata_len` spelling cut real records short;
/// this is the section the record actually ends at.
fn record_len(header: &IngotHeader) -> Result<usize, Error> {
    let stackmap_off = usize::try_from(header.stackmap_off).map_err(|_| Error::Overflow)?;
    let stackmap_len = usize::try_from(header.stackmap_len).map_err(|_| Error::Overflow)?;
    stackmap_off
        .checked_add(stackmap_len)
        .ok_or(Error::Overflow)
}

/// The ingots the release body carries, each paired with the compile key it
/// is stored under. The same §2.5.6 record walk [`Release::ingot_keys`] makes,
/// parsing each record into an [`Ingot`] — the reader the artifact's
/// execution edge loads the image's code from. The keys the pairs carry are
/// the compile keys the body was built under: [`Release::build`] vouched each
/// ingot against its key at build time, and [`Release::from_bytes`]'s UUID
/// check vouches the reopened body against the image that was built.
///
/// # Errors
///
/// Returns [`Error::Truncated`] when the body is not a sequence of complete
/// ingot records, [`Error::Align`] when a record header cannot be cast, and
/// the record parse's own error otherwise.
pub fn ingots_of(release: &Release) -> Result<Vec<(Key, Ingot)>, Error> {
    let body = release.body();
    let mut ingots = Vec::with_capacity(usize::try_from(release.ingot_count()).unwrap_or(0));
    let mut at = 0;
    while at < body.len() {
        let header_end = at.checked_add(128).ok_or(Error::Overflow)?;
        let header_bytes = body.get(at..header_end).ok_or(Error::Truncated)?;
        let header: IngotHeader = try_pod_read_unaligned(header_bytes).map_err(|_| Error::Align)?;
        // The header's offsets are record-relative (§2.5.6: `code_off` is
        // 128 for the first section), so `record_len` is the whole record
        // including its header — the next record starts at `at + len`.
        let len = record_len(&header)?;
        let end = at.checked_add(len).ok_or(Error::Overflow)?;
        let record = body.get(at..end).ok_or(Error::Truncated)?;
        let ingot = Ingot::from_bytes(record)?;
        ingots.push((Key::from_bytes(ingot.header().key), ingot));
        at = end;
    }
    Ok(ingots)
}

/// The one-kernel-pass cold export report: the file the image was written
/// to, the bytes on disk, and how many `pwritev` syscalls the batch took —
/// one on every filesystem that takes the whole iovec chain in a single
/// call (§2.5.6: "`pwritev` cold (one kernel pass)").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColdExport {
    /// The file the cold export wrote.
    pub path: PathBuf,
    /// Bytes on disk: header + body.
    pub bytes: usize,
    /// `pwritev` syscalls the batch took (1 on a filesystem that accepts
    /// the whole chain; a short write continues the same batch and counts).
    pub kernel_passes: u32,
}

/// The §2.5.6 cold release export: write [`Release::to_bytes`] to `path` in
/// **one kernel pass** — a single `pwritev` of the two-section iovec chain
/// (header, body), no per-section syscalls. Before the caller ever sees
/// `Ok`, the file is read back and compared to the image: a torn export is
/// an integrity failure, never a served release (§3.6 invariant 5, the
/// same discipline [`incremental_export`] closes with). The bytes are
/// [`Release::to_bytes`]'s, so two exports of one image are byte-identical
/// (§3.6 invariant 3).
///
/// # Errors
///
/// Returns [`Error::Io`] when the file cannot be created, the write fails,
/// or the host has no `pwritev` (non-unix: the export is deferred, the
/// same honesty [`incremental_export`] reports), and [`Error::Integrity`]
/// when the read-back disagrees with the image.
pub fn export_cold(release: &Release, path: &Path) -> Result<ColdExport, Error> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd as _;

        let image = release.to_bytes();
        let body = release.body();
        let header_len = image.len() - body.len();
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        let mut written = 0_usize;
        let mut passes = 0_u32;
        while written < image.len() {
            // The remaining chain, cut down to what the batch has not moved
            // yet: a short write resumes the same batch at its own offset
            // rather than re-issuing from scratch.
            let in_header = written < header_len;
            let (first_base, first_len) = if in_header {
                (image.as_ptr().wrapping_add(written), header_len - written)
            } else {
                (
                    body.as_ptr().wrapping_add(written - header_len),
                    body.len() - (written - header_len),
                )
            };
            let (second_base, second_len) = if in_header && !body.is_empty() {
                (body.as_ptr(), body.len())
            } else {
                (image.as_ptr(), 0)
            };
            let mut chain = [
                libc::iovec {
                    iov_base: first_base.cast::<core::ffi::c_void>().cast_mut(),
                    iov_len: first_len,
                },
                libc::iovec {
                    iov_base: second_base.cast::<core::ffi::c_void>().cast_mut(),
                    iov_len: second_len,
                },
            ];
            let iovcnt = if in_header && !body.is_empty() { 2 } else { 1 };
            let moved = unsafe {
                libc::pwritev(
                    file.as_raw_fd(),
                    chain.as_mut_ptr(),
                    iovcnt,
                    libc::off_t::try_from(written).unwrap_or(libc::off_t::MAX),
                )
            };
            if moved < 0 {
                return Err(Error::Io("the cold pwritev failed".to_owned()));
            }
            passes += 1;
            written = written.saturating_add(usize::try_from(moved).unwrap_or(usize::MAX));
        }
        // The verify-before-serve discipline: read the file back; a torn or
        // reordered export is an integrity failure, never a release.
        drop(file);
        let read_back = fs::read(path)?;
        if read_back != image {
            return Err(Error::Integrity);
        }
        Ok(ColdExport {
            path: path.to_path_buf(),
            bytes: image.len(),
            kernel_passes: passes,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (release, path);
        Err(Error::Io(
            "the cold release export needs a unix filesystem; other hosts are deferred".to_string(),
        ))
    }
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

/// The page granule the incremental export writes at. §2.5.6's rehash term
/// pairs with macOS's 4096-byte code-signature pages; the image runtime's
/// page granule matches.
#[cfg(unix)]
const EXPORT_PAGE: usize = 4096;

/// The §2.5.6 incremental release export result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncrementalLink {
    /// The previous image the export cloned.
    pub prev: PathBuf,
    /// The image the export produced, verified against the cold image.
    pub out: PathBuf,
    /// Pages `pwrite`d because they differ from `prev` — the cold image's
    /// page count when the filesystem refused the clone rung.
    pub pages_patched: usize,
    /// Code-signature pages rehashed. The §2.5.6 release format carries no
    /// code-signature section — the ad-hoc signature is macOS's, and this
    /// crate defers the macOS side at the image runtime — so this is 0 on
    /// every host: the rehash term has nothing to rehash, and the report
    /// says so.
    pub signature_pages_rehashed: usize,
    /// Bytes the patch pass moved (changed pages only).
    pub bytes_patched: usize,
}

/// The §2.5.6 incremental release export: `clonefile(prev)` + `pwrite`
/// changed pages + rehash changed code-signature pages.
///
/// The clone rung is the §2.2.4 ladder's zero-copy clone, shared with
/// [`crate::restore_record`]; when the filesystem refuses it, the ladder's
/// final rung byte-copies `prev` and the diff counts every page as changed.
/// The changed-page set is `prev`'s bytes against [`Release::to_bytes`],
/// page by page; each changed page is written at its offset, and the cloned
/// file is sized to the cold length so a grown or shrunk next still lands
/// byte-identical. Before the caller ever sees `Ok`, the produced image is
/// read back and compared to the cold image: a wrong page set is
/// [`Error::Integrity`], never a served release (§3.6 invariants 3 and 5).
/// [`planted_incremental_page_skip`] is the §3.7 control that proves the
/// verification has teeth.
///
/// # Errors
///
/// Returns [`Error::Io`] when `prev` cannot be read or `out` cannot be
/// created or written, and [`Error::Integrity`] when the produced image
/// disagrees with the cold image.
pub fn incremental_export(
    prev: &Path,
    next: &Release,
    out: &Path,
) -> Result<IncrementalLink, Error> {
    export_incremental(prev, next, out, None)
}

/// The §3.7 planted control for the incremental export: the export runs
/// with the first changed page deliberately left unwritten. The
/// byte-identity verification must reject the image with
/// [`Error::Integrity`] — a wrong page set is never served as a release
/// (§3.6 invariant 5).
///
/// # Errors
///
/// Returns [`Error::Integrity`] when — as on every honest filesystem — the
/// skipped page leaves the image short of the cold bytes, and the
/// [`incremental_export`] errors otherwise.
pub fn planted_incremental_page_skip(
    prev: &Path,
    next: &Release,
    out: &Path,
) -> Result<IncrementalLink, Error> {
    export_incremental(prev, next, out, Some(0))
}

/// The export's core: `skip` names a changed page the patch pass must
/// deliberately leave unwritten (the planted lever; `None` is honest).
fn export_incremental(
    prev: &Path,
    next: &Release,
    out: &Path,
    skip: Option<usize>,
) -> Result<IncrementalLink, Error> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::FileExt as _;

        let cold = next.to_bytes();
        let prev_bytes = fs::read(prev)?;
        // The §2.2.4 clone rung, zero-copy; the copy rung below covers a
        // filesystem that refuses it.
        let cloned = crate::restore::clone_file(prev, out, prev_bytes.len());
        if cloned.is_none() {
            let mut copied = fs::File::create(out)?;
            copied.write_all(&prev_bytes)?;
        }
        let patched = fs::OpenOptions::new().write(true).open(out)?;
        patched.set_len(u64::try_from(cold.len()).map_err(|_| Error::Overflow)?)?;

        // The changed-page set: cold against prev, page by page. Pages past
        // prev's length are changed by definition — the clone never wrote
        // them.
        let pages = cold.len().div_ceil(EXPORT_PAGE);
        let mut pages_patched = 0_usize;
        let mut bytes_patched = 0_usize;
        let mut changed_seen = 0_usize;
        for page in 0..pages {
            let start = page.saturating_mul(EXPORT_PAGE);
            let end = start.saturating_add(EXPORT_PAGE).min(cold.len());
            let cold_page = &cold[start..end];
            let prev_page = prev_bytes.get(start..end).unwrap_or(&[]);
            if prev_page.len() == cold_page.len() && prev_page == cold_page {
                continue;
            }
            if skip == Some(changed_seen) {
                changed_seen += 1;
                continue;
            }
            changed_seen += 1;
            let at = u64::try_from(start).map_err(|_| Error::Overflow)?;
            patched.write_all_at(cold_page, at)?;
            pages_patched += 1;
            bytes_patched = bytes_patched.saturating_add(cold_page.len());
        }
        drop(patched);
        // The rehash term: zero pages on this format — see
        // `IncrementalLink::signature_pages_rehashed`.
        let signature_pages_rehashed = 0_usize;
        // Verification before `Ok`: read the image back; a wrong page set —
        // the planted skip, a partial write — is an integrity failure,
        // never a release.
        let written = fs::read(out)?;
        if written != cold {
            return Err(Error::Integrity);
        }
        Ok(IncrementalLink {
            prev: prev.to_path_buf(),
            out: out.to_path_buf(),
            pages_patched,
            signature_pages_rehashed,
            bytes_patched,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (prev, next, out, skip);
        Err(Error::Io(
            "the incremental release export needs a unix filesystem; other hosts are deferred"
                .to_string(),
        ))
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
