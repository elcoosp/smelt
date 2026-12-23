//! Mapped store: the §1.3 one-mapping arena behind a durable file.
//!
//! §1.3 "Shared address-space topology" of `docs/ARCHITECTURE.md`:
//!
//! > "One `memfd_create("smelt-cas", MFD_CLOEXEC)` is `ftruncate`'d to the CAS
//! >  size and `mmap(MAP_SHARED)`'d into the coordinator and every worker at
//! >  spawn (fd inheritance — no `SCM_RIGHTS` chatter). The CAS index,
//! >  segments, chunk store, and the incremental dir all live in this one
//! >  mapping."
//!
//! and §2.3.6 "Two-phase FE/CG DAG scheduler":
//!
//! > "Page-fault storms killed: `madvise(MADV_WILLNEED)` + `MAP_POPULATE` on
//! >  CAS segments at open; `MADV_HUGEPAGE` on image/arena reservations;
//! >  pre-touch hot index pages."
//!
//! `filemap.rs` deferred exactly this seam until the M6 bounds harness
//! existed to measure it: "an `mmap`-backed file is the §1.3 optimization,
//! deferred until the bounds harness of M6 measures it." [`MappedStore`] is
//! the landed seam for the durable backend: the engine's arena is one
//! `MAP_SHARED` file mapping — head, index, and segments in the same window —
//! so a commit appends through the mapping, `flush` is one `msync`, and open
//! maps the file in place instead of reading it into RAM. Open applies the
//! §2.3.6 levers: `MAP_POPULATE` at `mmap` time and `madvise(MADV_WILLNEED)`
//! over the segment region, and `MADV_HUGEPAGE` over the arena reservation
//! as best-effort advice (the kernel may refuse it for a file-backed
//! mapping; refusing advice is not an error). The tip parse itself touches
//! the index pages, so the hot index is pre-touched by the reopen, as §2.3.6
//! asks.
//!
//! The durable seam maps a file rather than a `memfd`: the plan's `memfd`
//! mapping serves the RAM-resident CAS shared across workers, and
//! [`crate::image`] already carries that shape for the image reservation.
//! The mapped bytes are byte-identical to what the RAM and file backends
//! write — one format, three backends.

use std::collections::BTreeSet;
use std::ffi::c_void;
use std::fmt;
use std::fs;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::slice;

use crate::engine::{Backing, Engine, Store};
use crate::error::Error;
use crate::format::{ARENA_OFF, Key};

/// A content-addressed store whose arena is one `MAP_SHARED` file mapping.
#[derive(Debug)]
pub struct MappedStore {
    engine: Engine,
    path: PathBuf,
}

impl MappedStore {
    /// Start a fresh store at `path`: the file is created (an existing file
    /// is truncated), sized to the head, and mapped with the §2.3.6
    /// open-path advice.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot be opened, sized, mapped,
    /// or advised, and [`Error::Overflow`] when the head size exceeds an
    /// `off_t`.
    pub fn create(path: &Path) -> Result<Self, Error> {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)?;
        let backing = MappedBacking::new(file)?;
        Ok(Self {
            engine: Engine::from_backing(Box::new(backing), true)?,
            path: path.to_path_buf(),
        })
    }

    /// Open an existing store by mapping its file in place — no read into
    /// RAM. A file shorter than the head is grown to the CAS size first, the
    /// §1.3 "`ftruncate`'d to the CAS size" lever.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file cannot be opened, sized, mapped,
    /// or advised, [`Error::Overflow`] when the sizes exceed an `off_t`, and
    /// [`Error::Torn`] when a head slot decodes but no segment matches it.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let file = fs::OpenOptions::new().read(true).write(true).open(path)?;
        let backing = MappedBacking::new(file)?;
        Ok(Self {
            engine: Engine::from_backing(Box::new(backing), true)?,
            path: path.to_path_buf(),
        })
    }

    /// Persist the mapping to the file: one `msync(MS_SYNC)`. The mapped
    /// pages reach the file through the kernel's writeback otherwise; this
    /// is the durability barrier a caller can wait on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the sync fails.
    pub fn flush(&self) -> Result<(), Error> {
        self.engine.sync()
    }

    /// A copy of the mapping's bytes: the head plus every segment. For
    /// byte-identity checks against the RAM and file backends.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.engine.arena_bytes()
    }

    /// The file the mapping covers.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Corrupt the active slot's CRC byte through the mapping. The
    /// planted-bug lever for §3.7: recovery must roll back to the prior
    /// generation — committed values or absence, never wrong bytes (§3.6
    /// invariant 5).
    pub fn tear_active_slot_crc(&mut self) {
        self.engine.tear_active_slot_crc();
    }

    /// Flip one payload byte of the key's committed record, inside the
    /// segment (§5 W43's planted control): the serve-time record CRC must
    /// refuse the bytes even with the tip cache warm (§3.6 invariant 5).
    pub fn tear_record_payload(&mut self, key: &Key) {
        self.engine.tear_record_payload(key);
    }
}

impl Store for MappedStore {
    fn generation(&self) -> u64 {
        self.engine.generation
    }
    fn insert(&mut self, key: Key, tag: u16, bytes: &[u8]) -> Result<(), Error> {
        self.engine.insert(key, tag, bytes)
    }
    fn commit(&mut self) -> Result<u64, Error> {
        self.engine.commit()
    }
    fn seal(&mut self) -> Result<(), Error> {
        self.engine.seal()
    }
    fn contains(&self, key: &Key) -> Result<bool, Error> {
        self.engine.contains(key)
    }
    fn get(&self, key: &Key) -> Result<Option<(u16, Vec<u8>)>, Error> {
        self.engine.get(key)
    }
    fn compact(&mut self) -> Result<usize, Error> {
        self.engine.compact()
    }
    fn collect(&mut self, keep: &BTreeSet<Key>) -> Result<usize, Error> {
        self.engine.collect(keep)
    }
    fn len(&self) -> usize {
        self.engine.len()
    }
}

/// The §1.3 backing: one file, one `MAP_SHARED` window over it, grown by
/// `ftruncate` + remap on append.
pub(crate) struct MappedBacking {
    file: fs::File,
    addr: *mut u8,
    len: usize,
}

impl fmt::Debug for MappedBacking {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MappedBacking")
            .field("fd", &self.file.as_raw_fd())
            .field("addr", &(self.addr as usize))
            .field("len", &self.len)
            .finish()
    }
}

impl MappedBacking {
    /// Map `file` at its current size — at least the head — and apply the
    /// §2.3.6 open-path advice.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when sizing, mapping, or advising fails beyond
    /// the documented advice tolerances, and [`Error::Overflow`] when a size
    /// exceeds an `off_t`.
    pub(crate) fn new(file: fs::File) -> Result<Self, Error> {
        let len = usize::try_from(file.metadata()?.len()).map_err(|_| Error::Overflow)?;
        let len = if len < ARENA_OFF {
            // §1.3: the mapping is "ftruncate'd to the CAS size" — grow a
            // short file to cover the head before mapping.
            let head = libc::off_t::try_from(ARENA_OFF).map_err(|_| Error::Overflow)?;
            // SAFETY: ftruncate sizes the file the fd refers to; failure is
            // checked before mapping.
            if unsafe { libc::ftruncate(file.as_raw_fd(), head) } != 0 {
                return Err(Error::Io(std::io::Error::last_os_error().to_string()));
            }
            ARENA_OFF
        } else {
            len
        };
        let (addr, len) = map_window(&file, len)?;
        advise(addr, len)?;
        Ok(Self { file, addr, len })
    }
}

impl Backing for MappedBacking {
    fn as_slice(&self) -> &[u8] {
        // SAFETY: `addr` covers `len` bytes of a live MAP_SHARED mapping
        // (PROT_READ|PROT_WRITE) that outlives the borrow; no other alias
        // mutates through the pointer outside `as_mut_slice`.
        unsafe { slice::from_raw_parts(self.addr, self.len) }
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `addr` covers `len` bytes of a live MAP_SHARED mapping
        // (PROT_READ|PROT_WRITE); the exclusive `&mut self` borrow makes the
        // view exclusive.
        unsafe { slice::from_raw_parts_mut(self.addr, self.len) }
    }

    fn extend(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let old_len = self.len;
        let new_len = old_len.checked_add(bytes.len()).ok_or(Error::Overflow)?;
        self.resize(new_len)?;
        let tail = old_len..new_len;
        self.as_mut_slice()[tail].copy_from_slice(bytes);
        Ok(())
    }

    fn replace(&mut self, arena: Vec<u8>) -> Result<(), Error> {
        let new_len = arena.len();
        self.resize(new_len)?;
        self.as_mut_slice().copy_from_slice(&arena);
        Ok(())
    }

    fn sync(&self) -> Result<(), Error> {
        let started = std::time::Instant::now();
        // SAFETY: msync flushes the live mapping's range; the pointer and
        // length are the window this backing owns.
        let synced = unsafe {
            libc::msync(
                self.addr.cast::<std::ffi::c_void>(),
                self.len,
                libc::MS_SYNC,
            )
        };
        crate::stats::add_us(
            crate::stats::ARENA_MSYNC,
            crate::stats::elapsed_us(started.elapsed()),
        );
        crate::stats::add_bytes(crate::stats::ARENA_MSYNC, self.len as u64);
        crate::stats::bump(crate::stats::ARENA_MSYNC);
        if synced != 0 {
            return Err(Error::Io(std::io::Error::last_os_error().to_string()));
        }
        Ok(())
    }

    fn to_vec(&self) -> Vec<u8> {
        self.as_slice().to_vec()
    }

    fn into_vec(self: Box<Self>) -> Vec<u8> {
        self.to_vec()
    }
}

impl Drop for MappedBacking {
    fn drop(&mut self) {
        // SAFETY: unmap exactly the window this backing created; the file
        // handle drops right after and closes the fd.
        unsafe {
            libc::munmap(self.addr.cast::<std::ffi::c_void>(), self.len);
        }
    }
}

impl MappedBacking {
    /// Grow or shrink the mapping to `new_len` bytes: `ftruncate` the file
    /// first (a shared mapping may not cover bytes past EOF), then move the
    /// window. Advice is not re-applied on growth; §2.3.6 names the levers
    /// "at open".
    fn resize(&mut self, new_len: usize) -> Result<(), Error> {
        if new_len == self.len {
            return Ok(());
        }
        let size = libc::off_t::try_from(new_len).map_err(|_| Error::Overflow)?;
        // SAFETY: ftruncate sizes the file this backing's fd refers to;
        // failure is checked before the window moves.
        if unsafe { libc::ftruncate(self.file.as_raw_fd(), size) } != 0 {
            return Err(Error::Io(std::io::Error::last_os_error().to_string()));
        }
        // SAFETY: the old window is unmapped and a fresh one is mapped over
        // the resized file; MAP_FAILED is checked and leaves nothing aliased.
        if unsafe { libc::munmap(self.addr.cast::<c_void>(), self.len) } != 0 {
            return Err(Error::Io(std::io::Error::last_os_error().to_string()));
        }
        let (addr, len) = map_window(&self.file, new_len)?;
        self.addr = addr;
        self.len = len;
        Ok(())
    }
}

/// Map `len` bytes of `file` at offset zero: `MAP_SHARED`, read-write, with
/// the §2.3.6 `MAP_POPULATE` prefault requested. A kernel that refuses
/// populate for this mapping still gets a valid window — the `MADV_WILLNEED`
/// advice covers the readahead.
fn map_window(file: &fs::File, len: usize) -> Result<(*mut u8, usize), Error> {
    // `MAP_POPULATE` is Linux's prefault hint; elsewhere a single plain
    // attempt is enough, the `MADV_WILLNEED` advice covers the readahead.
    #[cfg(target_os = "linux")]
    let attempts: [libc::c_int; 2] = [libc::MAP_POPULATE, 0];
    #[cfg(not(target_os = "linux"))]
    let attempts: [libc::c_int; 1] = [0];
    for extra in attempts {
        let flags = libc::MAP_SHARED | extra;
        // SAFETY: mmap maps `len` bytes of the file's fd at offset 0 with
        // MAP_SHARED; MAP_FAILED is checked and the fd outlives the mapping.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                flags,
                file.as_raw_fd(),
                0,
            )
        };
        if addr != libc::MAP_FAILED {
            return Ok((addr.cast::<u8>(), len));
        }
    }
    Err(Error::Io(std::io::Error::last_os_error().to_string()))
}

/// The §2.3.6 open-path advice over the mapped window: `MADV_WILLNEED` on the
/// segment region (hard failure — universally supported), `MADV_HUGEPAGE` on
/// the arena reservation (best-effort — the kernel refuses it for file-backed
/// mappings, and refusing advice is not an error).
fn advise(addr: *mut u8, len: usize) -> Result<(), Error> {
    let segment_len = len.saturating_sub(ARENA_OFF);
    if segment_len > 0 {
        // SAFETY: madvise covers the mapped segment region; WILLNEED only
        // hints readahead.
        if unsafe {
            libc::madvise(
                addr.add(ARENA_OFF).cast::<c_void>(),
                segment_len,
                libc::MADV_WILLNEED,
            )
        } != 0
        {
            return Err(Error::Io(std::io::Error::last_os_error().to_string()));
        }
    }
    // MADV_HUGEPAGE is Linux-only; no other supported kernel has the
    // advice, and refusing advice is not an error anyway.
    #[cfg(target_os = "linux")]
    // SAFETY: madvise covers the whole mapped window; HUGEPAGE refusal is
    // tolerated as advice the kernel does not apply to this mapping.
    unsafe {
        libc::madvise(addr.cast::<c_void>(), len, libc::MADV_HUGEPAGE);
    }
    Ok(())
}
