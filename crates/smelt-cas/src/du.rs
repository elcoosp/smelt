//! `smelt du`: filesystem private-byte accounting.
//!
//! §1.4 `smelt du [dir]`: walk target dirs, report logical versus on-disk
//! bytes and the dedup savings from shared extents, counting shared clones
//! once. On Linux, on-disk is `st_blocks * 512`; a reflinked or sparse file
//! reports fewer blocks than its size, so `shared = logical - on_disk`.

use std::fs;
use std::path::Path;

use crate::error::Error;

/// Filesystem usage for a directory tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Usage {
    /// Sum of file sizes in bytes.
    pub logical: u64,
    /// Sum of allocated blocks (`st_blocks * 512` on Linux) in bytes.
    pub on_disk: u64,
    /// `logical - on_disk`: bytes saved by dedup, sparse holes, or sharing.
    pub shared: u64,
    /// Number of regular files counted.
    pub file_count: u64,
}

/// Walk `dir` and sum the usage of every regular file beneath it.
///
/// # Errors
///
/// Returns [`Error::Io`] when a directory cannot be read.
pub fn usage(dir: &Path) -> Result<Usage, Error> {
    let mut acc = Usage::default();
    walk(dir, &mut acc)?;
    acc.shared = acc.logical.saturating_sub(acc.on_disk);
    Ok(acc)
}

fn walk(dir: &Path, acc: &mut Usage) -> Result<(), Error> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            walk(&path, acc)?;
        } else if metadata.is_file() {
            acc.logical = acc.logical.saturating_add(file_logical(&metadata));
            acc.on_disk = acc.on_disk.saturating_add(file_on_disk(&metadata));
            acc.file_count = acc.file_count.saturating_add(1);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn file_logical(metadata: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.size()
}

#[cfg(unix)]
fn file_on_disk(metadata: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    metadata.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn file_logical(metadata: &fs::Metadata) -> u64 {
    metadata.len()
}

#[cfg(not(unix))]
fn file_on_disk(metadata: &fs::Metadata) -> u64 {
    metadata.len()
}
