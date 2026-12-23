//! `CoW` restore ladder.
//!
//! §2.2.4: restore a record to the filesystem by the cheapest copy-on-write
//! path available — `clonefile` (macOS) or `FICLONERANGE` (Linux) first, a
//! hardlink for immutable whole-file records, and a byte copy as the final
//! fallback. The executable bit is restored from the record at restore time,
//! never inferred from the filename.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::Error;

/// The restore method actually used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `clonefile` (macOS) or `FICLONERANGE` (Linux): zero-copy extent clone.
    Clone,
    /// A hardlink, valid only for whole-file immutable records.
    Hardlink,
    /// A plain byte copy.
    Copy,
}

/// Restore `bytes` to `dest`, preferring `method`, and set the executable bit
/// when `executable` is set. Returns the method used, which may differ from
/// the preference when the filesystem refuses the `CoW` path (then
/// [`Copy`]).
///
/// [`Copy`]: Method::Copy
///
/// # Errors
///
/// Returns [`Error::Io`] when a filesystem call fails.
pub fn restore_record(
    bytes: &[u8],
    executable: bool,
    dest: &Path,
    method: Method,
) -> Result<Method, Error> {
    let attempted = match method {
        Method::Clone => try_clone(bytes, dest)?,
        Method::Hardlink => try_hardlink(bytes, dest)?,
        Method::Copy => None,
    };
    if let Some(used) = attempted {
        set_exec_bit(dest, executable)?;
        return Ok(used);
    }
    copy_bytes(bytes, dest)?;
    set_exec_bit(dest, executable)?;
    Ok(Method::Copy)
}

fn temp_source(bytes: &[u8], dest: &Path) -> Result<PathBuf, Error> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let mut name = if let Some(file_name) = dest.file_name() {
        file_name.to_os_string()
    } else {
        std::ffi::OsString::from("record")
    };
    name.push(".smelt-restore-src");
    let path = parent.join(name);
    let mut file = fs::File::create(&path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    Ok(path)
}

fn copy_bytes(bytes: &[u8], dest: &Path) -> Result<(), Error> {
    let mut file = fs::File::create(dest)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn try_clone(bytes: &[u8], dest: &Path) -> Result<Option<Method>, Error> {
    let src = temp_source(bytes, dest)?;
    let outcome = clone_file(&src, dest, bytes.len());
    let _ = fs::remove_file(&src);
    Ok(outcome.map(|()| Method::Clone))
}

fn try_hardlink(bytes: &[u8], dest: &Path) -> Result<Option<Method>, Error> {
    let src = temp_source(bytes, dest)?;
    let outcome = match fs::hard_link(&src, dest) {
        Ok(()) => Some(Method::Hardlink),
        Err(_) => None,
    };
    let _ = fs::remove_file(&src);
    Ok(outcome)
}

fn set_exec_bit(dest: &Path, executable: bool) -> Result<(), Error> {
    set_exec_bit_unix(dest, executable)
}

#[cfg(unix)]
fn set_exec_bit_unix(dest: &Path, executable: bool) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;
    // §2.2.4: "Executable bit is restored from the record at insert time" —
    // the flag decides the exec bits only; the restore's other mode bits
    // (read/write/setid) are preserved instead of forced to an absolute
    // 0o755/0o644 that would clobber them.
    let mode = fs::metadata(dest)?.permissions().mode();
    let mode = if executable {
        mode | 0o111
    } else {
        mode & !0o111
    };
    fs::set_permissions(dest, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_exec_bit_unix(_dest: &Path, _executable: bool) -> Result<(), Error> {
    Ok(())
}

/// The §2.2.4 ladder's zero-copy clone rung: `FICLONERANGE` on Linux,
/// `clonefile` on macOS, `None` where neither is available (the caller falls
/// back to the copy rung). Shared with the §2.5.6 incremental release
/// export's `clonefile(prev)` rung.
#[cfg(unix)]
pub(crate) fn clone_file(src: &Path, dest: &Path, len: usize) -> Option<()> {
    clone_file_platform(src, dest, len)
}

#[cfg(all(unix, target_os = "linux"))]
fn clone_file_platform(src: &Path, dest: &Path, len: usize) -> Option<()> {
    use std::os::unix::io::AsRawFd;
    // Create an empty destination so the ioctl has a file to clone into.
    let _ = fs::File::create(dest);
    let target = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dest)
        .ok()?;
    let origin = fs::File::open(src).ok()?;
    let range = FileCloneRange {
        src_fd: i64::from(origin.as_raw_fd()),
        src_offset: 0,
        src_length: u64::try_from(len).unwrap_or(0),
        dest_offset: 0,
    };
    // SAFETY: FICLONERANGE reads a file_clone_range struct and clones extents
    // from the source file into the destination. Both descriptors are valid
    // for the call's lifetime.
    let rc = unsafe { libc::ioctl(target.as_raw_fd(), FICLONERANGE, core::ptr::addr_of!(range)) };
    (rc == 0).then_some(())
}

#[cfg(all(unix, target_os = "macos"))]
fn clone_file_platform(src: &Path, dest: &Path, _len: usize) -> Option<()> {
    use std::ffi::CString;
    // `<sys/clonefile.h>`'s flag bit: never follow a symlink at the source.
    // libc does not expose it for apple targets, so the header's own value
    // is named here.
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let src_c = CString::new(src.as_os_str().as_encoded_bytes()).ok()?;
    let dst_c = CString::new(dest.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: clonefile clones an existing file to a non-existing path.
    let rc = unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), CLONE_NOFOLLOW) };
    (rc == 0).then_some(())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn clone_file_platform(_src: &Path, _dest: &Path, _len: usize) -> Option<()> {
    None
}

#[cfg(all(unix, target_os = "linux"))]
#[repr(C)]
struct FileCloneRange {
    src_fd: i64,
    src_offset: u64,
    src_length: u64,
    dest_offset: u64,
}

#[cfg(all(unix, target_os = "linux"))]
const FICLONERANGE: libc::c_ulong = 0x4020_940D;
