//! `smelt du`: filesystem private-byte accounting.
//!
//! §1.4 `smelt du [dir]` of `docs/ARCHITECTURE.md`:
//!
//! > "walk target dirs; for each artifact query the filesystem's private-byte
//! >  count (APFS: per-file exclusive bytes via clone accounting; Linux: stat
//! >  + reflink extent sharing). Report logical vs on-disk, and dedup savings.
//! >  Counts shared clones ONCE."
//!
//! The walk answers per artifact: logical bytes (`st_size`), and the
//! filesystem's private storage via `stat` plus, on Linux, `FIEMAP` extent
//! sharing. Two kinds of sharing are folded into one count:
//!
//! 1. **Same inode** (hardlinked clones): the second path claims no storage;
//!    its `st_blocks` storage is reported as already shared.
//! 2. **Same physical extent** (reflinked clones): the first artifact to
//!    claim a `(device, physical offset)` keeps it on disk; later artifacts
//!    sharing that offset report their bytes as shared.
//!
//! The savings decompose exactly: `shared == sparse + shared_extents`, and
//! `shared == logical - on_disk`. `sparse` covers logical bytes with no
//! storage behind them (holes); `shared_extents` covers storage another
//! artifact already claimed, counted once. When `FIEMAP` is unavailable
//! (filesystem without extent support) the artifact falls back to `st_blocks`
//! alone, which is the plan's "stat" floor.

use std::fs;
use std::path::Path;

use crate::error::Error;

/// Filesystem usage for a directory tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Usage {
    /// Sum of file sizes in bytes, one per path.
    pub logical: u64,
    /// Physical bytes counted once: the first artifact to claim an extent
    /// keeps it, clones claim nothing.
    pub on_disk: u64,
    /// `logical - on_disk`: bytes saved by dedup, sparse holes, or sharing.
    pub shared: u64,
    /// Number of regular files counted, one per path.
    pub file_count: u64,
    /// Storage bytes another artifact had already claimed, counted once per
    /// sharing artifact. §1.4: "Counts shared clones ONCE."
    pub shared_extents: u64,
    /// Logical bytes with no storage behind them: holes, and any tail the
    /// extents do not cover.
    pub sparse: u64,
}

/// Walk `dir` and sum the usage of every regular file beneath it.
///
/// # Errors
///
/// Returns [`Error::Io`] when a directory cannot be read.
pub fn usage(dir: &Path) -> Result<Usage, Error> {
    let mut acc = Usage::default();
    let mut state = WalkState::default();
    walk(dir, &mut acc, &mut state)?;
    acc.shared = acc.logical.saturating_sub(acc.on_disk);
    Ok(acc)
}

/// Cross-artifact claim sets: one inode may be reached by many hardlinks and
/// one physical extent may be reached by many reflinks.
#[cfg(unix)]
#[derive(Debug, Default)]
struct WalkState {
    /// `(device, inode)` pairs already counted on their first path.
    inodes: std::collections::BTreeSet<(u64, u64)>,
    /// `(device, physical byte offset)` extents already claimed on disk.
    extents: std::collections::BTreeSet<(u64, u64)>,
}

#[cfg(not(unix))]
#[derive(Debug, Default)]
struct WalkState;

fn walk(dir: &Path, acc: &mut Usage, state: &mut WalkState) -> Result<(), Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            walk(&path, acc, state)?;
        } else if metadata.is_file() {
            acc.logical = acc.logical.saturating_add(metadata.len());
            acc.file_count = acc.file_count.saturating_add(1);
            account_path(&path, &metadata, acc, state);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn account_path(path: &Path, metadata: &fs::Metadata, acc: &mut Usage, state: &mut WalkState) {
    use std::os::unix::fs::MetadataExt;

    let size = metadata.size();
    let storage = metadata.blocks().saturating_mul(512);
    let extents = if cfg!(target_os = "linux") {
        file_extents(path, size)
    } else {
        // macOS reports per-file exclusive bytes through `st_blocks` clone
        // accounting; FIEMAP is a Linux interface.
        None
    };
    let (on_disk, shared_extents, sparse) = account_file(
        metadata.dev(),
        metadata.ino(),
        size,
        storage,
        extents.as_deref(),
        &mut state.inodes,
        &mut state.extents,
    );
    acc.on_disk = acc.on_disk.saturating_add(on_disk);
    acc.shared_extents = acc.shared_extents.saturating_add(shared_extents);
    acc.sparse = acc.sparse.saturating_add(sparse);
}

#[cfg(not(unix))]
fn account_path(_path: &Path, metadata: &fs::Metadata, acc: &mut Usage, _state: &mut WalkState) {
    // No device/inode identity and no extent interface: logical equals
    // on-disk, so no savings are claimed.
    acc.on_disk = acc.on_disk.saturating_add(metadata.len());
}

/// One extent as the kernel reports it: a logical range backed by physical
/// storage at `physical`. Unwritten extents are storage too; holes are simply
/// absent.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RawExtent {
    /// File offset of the extent.
    pub logical: u64,
    /// Device byte offset of the backing storage.
    pub physical: u64,
    /// Length in bytes.
    pub len: u64,
}

/// Fold one artifact into the claim sets and return its
/// `(on_disk, shared_extents, sparse)` contribution.
///
/// A path whose `(device, inode)` was seen before claims nothing: its storage
/// is the `blocks` fallback, reported as shared. Otherwise the extent list (or
/// the fallback when the filesystem refuses extents) is folded: the first
/// claimant of a `(device, physical)` pair keeps the bytes on disk, later
/// claimants report them as shared. Savings decompose exactly:
/// `sparse + shared_extents == logical contribution - on_disk`.
#[cfg(unix)]
pub(crate) fn account_file(
    dev: u64,
    ino: u64,
    size: u64,
    storage: u64,
    extents: Option<&[RawExtent]>,
    inodes: &mut std::collections::BTreeSet<(u64, u64)>,
    claimed: &mut std::collections::BTreeSet<(u64, u64)>,
) -> (u64, u64, u64) {
    if !inodes.insert((dev, ino)) {
        // Hardlinked clone: the first path already claimed every block.
        return (0, storage, size.saturating_sub(storage));
    }
    let Some(extents) = extents else {
        // No extent interface: stat is the plan's floor.
        return (storage, 0, size.saturating_sub(storage));
    };
    let mut on_disk = 0_u64;
    let mut shared = 0_u64;
    let mut covered = 0_u64;
    for extent in extents {
        // Clamp to the file's logical bounds: a tail extent may round past
        // the size, and those bytes are not the artifact's.
        let len = extent.len.min(size.saturating_sub(extent.logical));
        if len == 0 {
            continue;
        }
        covered = covered.saturating_add(len);
        if claimed.insert((dev, extent.physical)) {
            on_disk = on_disk.saturating_add(len);
        } else {
            shared = shared.saturating_add(len);
        }
    }
    (on_disk, shared, size.saturating_sub(covered))
}

/// The `FIEMAP` extent list of the file at `path`, or `None` when the
/// filesystem does not serve extents or the extents have no committed
/// physical location yet (delayed allocation).
///
/// `FS_IOC_FIEMAP` is `_IOWR('f', 11, struct fiemap)`; `struct fiemap` is 32
/// bytes, so the request number is `0xC020660B`. The first call with an
/// extent count of zero reports the total mapped extent count, the second
/// call reads them all.
#[cfg(target_os = "linux")]
fn file_extents(path: &Path, size: u64) -> Option<Vec<RawExtent>> {
    use std::os::unix::io::AsRawFd;

    /// `FS_IOC_FIEMAP`: `_IOWR('f', 11, struct fiemap)`.
    const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
    /// `FIEMAP_EXTENT_LAST`.
    const FIEMAP_EXTENT_LAST: u32 = 0x1;
    /// `FIEMAP_EXTENT_UNKNOWN | FIEMAP_EXTENT_DELALLOC`: the extent has no
    /// committed physical location yet (delayed allocation). `st_blocks`
    /// already counts such blocks, so the stat floor is the consistent view.
    const FIEMAP_EXTENT_UNCOMMITTED: u32 = 0x2 | 0x4;
    /// 32-byte `struct fiemap` request header.
    const HEADER_LEN: usize = 32;
    /// 56-byte `struct fiemap_extent`.
    const EXTENT_LEN: usize = 56;
    /// Upper bound on one file's extents; a real artifact stays far below.
    const EXTENT_CAP: u32 = 100_000;

    let file = fs::File::open(path).ok()?;
    let mut request = vec![0_u8; HEADER_LEN];
    // fm_start = 0; fm_length = size: extents are reported only within the
    // file; fm_flags, fm_extent_count = 0: the probe pass.
    request[8..16].copy_from_slice(&size.to_le_bytes());
    let fd = file.as_raw_fd();
    // SAFETY: FS_IOC_FIEMAP reads the 32-byte request and writes back
    // fm_mapped_extents; the buffer is a valid header of exactly that size.
    if unsafe { libc::ioctl(fd, FS_IOC_FIEMAP, request.as_mut_ptr()) } != 0 {
        // ENOTTY/EOPNOTSUPP and friends: the filesystem has no extent map.
        return None;
    }
    let mut mapped = u32::from_le_bytes(four(&request[20..24]));
    if mapped == 0 || mapped > EXTENT_CAP {
        return Some(Vec::new());
    }
    request.resize(HEADER_LEN + usize::try_from(mapped).ok()? * EXTENT_LEN, 0);
    request[24..28].copy_from_slice(&mapped.to_le_bytes()); // fm_extent_count
    // SAFETY: the buffer now holds the full request plus room for `mapped`
    // extents, exactly what the kernel writes back.
    if unsafe { libc::ioctl(fd, FS_IOC_FIEMAP, request.as_mut_ptr()) } != 0 {
        return None;
    }
    mapped = u32::from_le_bytes(four(&request[20..24]));
    let count = usize::try_from(mapped).ok()?;
    let mut extents = Vec::with_capacity(count);
    for i in 0..count {
        let at = HEADER_LEN + i * EXTENT_LEN;
        let logical = u64::from_le_bytes(eight(&request[at..at + 8]));
        let physical = u64::from_le_bytes(eight(&request[at + 8..at + 16]));
        let len = u64::from_le_bytes(eight(&request[at + 16..at + 24]));
        let flags = u32::from_le_bytes(four(&request[at + 40..at + 44]));
        extents.push(RawExtent {
            logical,
            physical,
            len,
        });
        if flags & FIEMAP_EXTENT_UNCOMMITTED != 0 {
            // No physical offset to dedup against; stat already counts the
            // blocks, so fall back for the whole file.
            return None;
        }
        if flags & FIEMAP_EXTENT_LAST != 0 {
            break;
        }
    }
    Some(extents)
}

#[cfg(target_os = "linux")]
fn four(bytes: &[u8]) -> [u8; 4] {
    let mut out = [0_u8; 4];
    out.copy_from_slice(bytes);
    out
}

#[cfg(target_os = "linux")]
fn eight(bytes: &[u8]) -> [u8; 8] {
    let mut out = [0_u8; 8];
    out.copy_from_slice(bytes);
    out
}

#[cfg(all(unix, not(target_os = "linux")))]
fn file_extents(_path: &Path, _size: u64) -> Option<Vec<RawExtent>> {
    None
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::{RawExtent, account_file};

    use std::collections::BTreeSet;

    fn extent(logical: u64, physical: u64, len: u64) -> RawExtent {
        RawExtent {
            logical,
            physical,
            len,
        }
    }

    #[test]
    fn unique_files_claim_their_extents_on_disk() {
        let mut inodes = BTreeSet::new();
        let mut claimed = BTreeSet::new();
        let extents = [extent(0, 100, 4096), extent(4096, 200, 4096)];
        let (on_disk, shared, sparse) =
            account_file(1, 1, 8192, 8192, Some(&extents), &mut inodes, &mut claimed);
        assert_eq!((on_disk, shared, sparse), (8192, 0, 0));
    }

    #[test]
    fn a_reflinked_extent_is_counted_once() {
        // Two different inodes, same physical storage: the second file's
        // extent is shared, not re-counted on disk.
        let mut inodes = BTreeSet::new();
        let mut claimed = BTreeSet::new();
        let extents = [extent(0, 100, 4096)];
        let (on_disk_a, shared_a, _) =
            account_file(1, 1, 4096, 4096, Some(&extents), &mut inodes, &mut claimed);
        assert_eq!((on_disk_a, shared_a), (4096, 0));
        let (on_disk_b, shared_b, sparse_b) =
            account_file(1, 2, 4096, 4096, Some(&extents), &mut inodes, &mut claimed);
        assert_eq!((on_disk_b, shared_b, sparse_b), (0, 4096, 0));
    }

    #[test]
    fn a_hardlinked_clone_claims_nothing() {
        let mut inodes = BTreeSet::new();
        let mut claimed = BTreeSet::new();
        let extents = [extent(0, 100, 4096)];
        let _ = account_file(1, 1, 4096, 4096, Some(&extents), &mut inodes, &mut claimed);
        // Same inode reached by a second path, no extents are even queried.
        let (on_disk, shared, sparse) =
            account_file(1, 1, 4096, 4096, None, &mut inodes, &mut claimed);
        assert_eq!((on_disk, shared, sparse), (0, 4096, 0));
    }

    #[test]
    fn holes_and_tail_beyond_the_size_are_sparse() {
        let mut inodes = BTreeSet::new();
        let mut claimed = BTreeSet::new();
        // One extent at offset 1 MiB whose length rounds a block past the
        // size: the tail is not the artifact's, and the hole before it is
        // not storage.
        let extents = [extent(1024 * 1024, 100, 8192)];
        let size = 1024 * 1024 + 4096;
        let (on_disk, shared, sparse) =
            account_file(1, 1, size, 8192, Some(&extents), &mut inodes, &mut claimed);
        assert_eq!(
            (on_disk, shared),
            (4096, 0),
            "the tail is clamped to the file's bounds"
        );
        assert_eq!(
            sparse,
            1024 * 1024,
            "the hole before the extent is not storage"
        );
    }

    #[test]
    fn the_savings_decompose_exactly() {
        // logical - on_disk == sparse + shared_extents across a mixed tree.
        let mut inodes = BTreeSet::new();
        let mut claimed = BTreeSet::new();
        let solid = [extent(0, 100, 4096)];
        let (od1, sh1, sp1) =
            account_file(1, 1, 4096, 4096, Some(&solid), &mut inodes, &mut claimed);
        let reflinked = [extent(0, 100, 4096), extent(4096, 300, 4096)];
        let (od2, sh2, sp2) = account_file(
            1,
            2,
            8192,
            8192,
            Some(&reflinked),
            &mut inodes,
            &mut claimed,
        );
        let (od3, sh3, sp3) = account_file(1, 1, 4096, 4096, None, &mut inodes, &mut claimed);
        let logical = 4096 + 8192 + 4096;
        let on_disk = od1 + od2 + od3;
        let shared_extents = sh1 + sh2 + sh3;
        let sparse = sp1 + sp2 + sp3;
        let shared = logical - on_disk;
        assert_eq!(shared, sparse + shared_extents, "exact decomposition");
        assert_eq!(shared, 8192, "two files' storage holds three paths");
        assert_eq!(shared_extents, 8192, "the clone and the reflink share");
        assert_eq!(sparse, 0, "every logical byte here is covered");
    }

    #[test]
    fn the_stat_floor_falls_back_cleanly() {
        let mut inodes = BTreeSet::new();
        let mut claimed = BTreeSet::new();
        let (on_disk, shared, sparse) =
            account_file(1, 1, 10_000, 8192, None, &mut inodes, &mut claimed);
        assert_eq!((on_disk, shared, sparse), (8192, 0, 1808));
    }
}
