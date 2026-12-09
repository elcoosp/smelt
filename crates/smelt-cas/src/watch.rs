//! `smelt watch`: filesystem watcher + generation certificate.
//!
//! §2.1 "Watcher + generation certificate" of `docs/ARCHITECTURE.md`:
//!
//! > "macOS: `kqueue` with `EVFILT_VNODE` (delivery ~µs). Linux: `inotify
//! >  IN_CLOSE_WRITE`.
//! >  Each event increments an in-RAM **generation counter**.
//! >  **No-op path:** `smelt build` compares `watcher_generation ==
//! >  last_answer_generation` (one integer compare) + one CAS probe of the
//! >  certificate. No stat sweep, no Cargo resolution. ~0.2 ms, independent of
//! >  workspace size.
//! >  A watcher 'history lost' flag (event overflow/race) forces a one-time
//! >  full stat sweep (git racy-clean rule), then resumes."
//!
//! §1.4 `smelt watch`:
//!
//! > "1. register kqueue EVFILT_VNODE (macOS) / inotify IN_CLOSE_WRITE (Linux)
//! >       on the hot file set = last build's read-list.
//! >  2. loop on events:
//! >       on save of file F:
//! >         a. generation++ ; map F → crate C (cached path→crate table).
//! >  3. debounce/cancel: a newer save cancels in-flight speculation."
//!
//! [`Watcher`] registers `IN_CLOSE_WRITE` on a set of paths and increments an
//! in-RAM generation counter per close-write. [`Certificate`] is a CAS record
//! under [`Tag::Certificate`](crate::Tag::Certificate), keyed by a
//! domain-separated hash of its encoding, recording `(generation, read-list
//! key)`; [`no_op`] is the §2.1 no-op path — one integer compare plus one CAS
//! probe. The speculate-on-save (§1.4 step 2b) and bounds harness need the full
//! nightly engine, so they are out of scope for this stable seam; the watcher
//! and certificate are the fully-testable architectural core.
//!
//! Both platform legs are real: Linux registers `inotify` `IN_CLOSE_WRITE`
//! (W29's Linux deliverable), and — since the W29 macOS leg — macOS
//! registers `kqueue` `EVFILT_VNODE` over `kqueue()`/`kevent()` with
//! `O_EVTONLY` fds. The registration and decode decisions live
//! host-neutrally here ([`KqueueRegistration`], [`decode_kevent`]) so the
//! contract is test-driven on every host (`m6_watch_macos_plan.rs`), and
//! the real `kevent` edge is the macos-14 lane's fixture
//! (`m6_watch_macos.rs`) — the W18 `mach_vm_remap` split.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::engine::Store;
use crate::error::Error;
use crate::format::{Key, Tag};

/// The label prefixed to every certificate key so its domain never aliases a
/// content-addressed blob or a read-list.
const CERTIFICATE_LABEL: &str = "smelt certificate";

/// On-media magic for a certificate record.
const MAGIC: &[u8; 4] = b"SMCT";

/// A generation certificate: the `(generation, read-list key)` pair a no-op
/// rebuild probes. §2.1: "one CAS probe of the certificate".
///
/// It is a CAS record under [`Tag::Certificate`], keyed by a domain-separated
/// hash of its encoding, so two builds that stamped the same generation and
/// read-list reopen under the same [`Certificate::key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Certificate {
    generation: u64,
    read_list: Key,
}

impl Certificate {
    /// Build a certificate stamping `generation` and the build's `read_list`
    /// key.
    #[must_use]
    pub const fn new(generation: u64, read_list: Key) -> Self {
        Self {
            generation,
            read_list,
        }
    }

    /// The generation this certificate was stamped at.
    #[must_use]
    pub const fn generation(self) -> u64 {
        self.generation
    }

    /// The read-list key the build recorded.
    #[must_use]
    pub const fn read_list(self) -> Key {
        self.read_list
    }

    /// Deterministic encoding: magic, version, generation, read-list key.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 4 + 8 + 32);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&self.generation.to_le_bytes());
        out.extend_from_slice(self.read_list.as_bytes());
        out
    }

    /// Inverse of [`encode`](Self::encode).
    ///
    /// # Errors
    ///
    /// Returns [`Error::BadMagic`] when the magic or version is wrong and
    /// [`Error::Truncated`] when the buffer ends mid-record.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut at = 0;
        let magic = bytes.get(..4).ok_or(Error::Truncated)?;
        if magic != MAGIC {
            return Err(Error::BadMagic);
        }
        at += 4;
        let mut version = [0_u8; 4];
        version.copy_from_slice(bytes.get(at..at + 4).ok_or(Error::Truncated)?);
        if u32::from_le_bytes(version) != 1 {
            return Err(Error::BadMagic);
        }
        at += 4;
        let mut gen_bytes = [0_u8; 8];
        gen_bytes.copy_from_slice(bytes.get(at..at + 8).ok_or(Error::Truncated)?);
        let generation = u64::from_le_bytes(gen_bytes);
        at += 8;
        let mut key = [0_u8; 32];
        key.copy_from_slice(bytes.get(at..at + 32).ok_or(Error::Truncated)?);
        Ok(Self {
            generation,
            read_list: Key::from_bytes(key),
        })
    }

    /// The CAS key for this certificate: a domain-separated hash of its
    /// encoding. Two builds that stamped the same generation and read-list
    /// reopen under the same key.
    #[must_use]
    pub fn key(&self) -> Key {
        Key::domain(CERTIFICATE_LABEL, &[&self.encode()])
    }
}

/// A filesystem watcher over the hot file set. §2.1, §1.4 `smelt watch`.
///
/// On Linux it registers `inotify` `IN_CLOSE_WRITE` on each added path; on
/// macOS it registers `kqueue` `EVFILT_VNODE` (the W29 macOS leg: an
/// `O_EVTONLY` fd per path, one `NOTE_WRITE` edge per save under
/// `EV_CLEAR`, `NOTE_DELETE`/`NOTE_RENAME` as the history-lost race). Each
/// close-write increments an in-RAM [`generation`](Self::generation)
/// counter and records the changed path. A "history lost" flag is raised on
/// inotify event-buffer overflow or a vanished kqueue watch so the
/// coordinator can drive a one-time full stat sweep, then resume (§2.1 git
/// racy-clean rule).
pub struct Watcher {
    generation: u64,
    history_lost: bool,
    backend: WatchBackend,
}

impl Watcher {
    /// A fresh watcher with no watched paths and generation zero.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the inotify descriptor cannot be created.
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            generation: 0,
            history_lost: false,
            backend: WatchBackend::new()?,
        })
    }

    /// The degraded watcher: no watch backend, history already lost. A
    /// watcher that cannot watch never panics and never pretends — §2.1's
    /// history-lost flag is exactly for this state, forcing the coordinator
    /// to run the one-time full stat sweep before trusting a no-op answer.
    fn degraded() -> Self {
        Self {
            generation: 0,
            history_lost: true,
            backend: WatchBackend::lost(),
        }
    }

    /// Register `path` for close-write events.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the watch cannot be added.
    pub fn add(&mut self, path: &Path) -> Result<(), Error> {
        self.backend.add(path)
    }

    /// The current generation. Zero before any close-write; one per save.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether event overflow or a race lost history; the coordinator must run
    /// a one-time full stat sweep then call [`resume_after_sweep`].
    ///
    /// [`resume_after_sweep`]: Self::resume_after_sweep
    #[must_use]
    pub fn history_lost(&self) -> bool {
        self.history_lost
    }

    /// Mark history as lost (the inotify `IN_Q_OVERFLOW` lever, or a coordinator
    /// decision). The coordinator then runs the §2.1 stat sweep.
    pub fn mark_history_lost(&mut self) {
        self.history_lost = true;
    }

    /// Clear the history-lost flag after the §2.1 one-time stat sweep.
    pub fn resume_after_sweep(&mut self) {
        self.history_lost = false;
    }

    /// Drain pending close-write events for up to `timeout`, bumping the
    /// generation once per event and recording the changed paths. Returns the
    /// paths that changed in this poll.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when reading events fails.
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<PathBuf>, Error> {
        let events = self.backend.poll(timeout)?;
        let mut changed = Vec::with_capacity(events.len());
        for event in events {
            if event.overflow {
                self.history_lost = true;
            }
            if let Some(path) = event.path {
                self.generation = self.generation.saturating_add(1);
                changed.push(path);
            }
        }
        Ok(changed)
    }
}

impl Default for Watcher {
    /// A watcher that cannot init its backend degrades to the §2.1
    /// history-lost state instead of panicking: `history_lost()` is true,
    /// so the coordinator must run the one-time full stat sweep before any
    /// no-op answer is trusted.
    fn default() -> Self {
        // `unwrap_or_else`, not `unwrap_or_default`: the default IS this
        // function, so falling back to it would recurse forever.
        Self::new().unwrap_or_else(|_| Self::degraded())
    }
}

/// One event drained from the watch backend.
struct WatchEvent {
    /// The path that was closed-write, or `None` for an overflow marker.
    path: Option<PathBuf>,
    /// Whether this is an `IN_Q_OVERFLOW` or vanished-watch marker
    /// (history lost).
    overflow: bool,
}

/// Darwin `sys/event.h` uapi values, carried host-neutrally so the kqueue
/// registration decision is test-driven on every host (the W18 split: the
/// decisions live in this module on all platforms; the `kevent` syscalls
/// are the macos-14 lane's edges).
pub const EVFILT_VNODE: i16 = -1;
/// Attach the filter to the ident.
pub const EV_ADD: u16 = 0x0001;
/// Enable the filter.
pub const EV_ENABLE: u16 = 0x0004;
/// One edge per event: a save is reported once, not level-held — the
/// `IN_CLOSE_WRITE` parity the plan's two-platform contract needs.
pub const EV_CLEAR: u16 = 0x0020;
/// A failed registration, returned in the eventlist; the watch is refused.
pub const EV_ERROR: u16 = 0x4000;
/// The watched vnode was deleted (§2.1's history-lost race).
pub const NOTE_DELETE: u32 = 0x0000_0001;
/// The watched vnode was written — the save event.
pub const NOTE_WRITE: u32 = 0x0000_0002;
/// The watched vnode was renamed (§2.1's history-lost race).
pub const NOTE_RENAME: u32 = 0x0000_0020;
/// Open for events only: no read, no write, nothing the watch could
/// perturb (Darwin `sys/fcntl.h`).
pub const O_EVTONLY: i32 = 0x0000_8000;

/// The kqueue registration decision for one watched path: the ident fd the
/// path was opened under ([`O_EVTONLY`]), the filter, and the flags §2.1
/// assigns. The real `kevent` changelist entry on macOS is built from
/// exactly these fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KqueueRegistration {
    ident: i32,
    filter: i16,
    flags: u16,
    fflags: u32,
    data: isize,
}

impl KqueueRegistration {
    /// The registration for the vnode already opened at fd `ident`.
    #[must_use]
    pub fn for_fd(ident: i32) -> Self {
        Self {
            ident,
            filter: EVFILT_VNODE,
            flags: EV_ADD | EV_ENABLE | EV_CLEAR,
            fflags: NOTE_WRITE | NOTE_DELETE | NOTE_RENAME,
            data: 0,
        }
    }

    /// The ident the events will carry back: the `O_EVTONLY` fd.
    #[must_use]
    pub const fn ident(&self) -> i32 {
        self.ident
    }

    /// The filter: [`EVFILT_VNODE`].
    #[must_use]
    pub const fn filter(&self) -> i16 {
        self.filter
    }

    /// The flags: [`EV_ADD`] | [`EV_ENABLE`] | [`EV_CLEAR`].
    #[must_use]
    pub const fn flags(&self) -> u16 {
        self.flags
    }

    /// The vnode fflags: [`NOTE_WRITE`] (the save), plus
    /// [`NOTE_DELETE`]/[`NOTE_RENAME`] (the vanish pair that races history
    /// away and forces the §2.1 sweep).
    #[must_use]
    pub const fn fflags(&self) -> u32 {
        self.fflags
    }

    /// The filter data: none.
    #[must_use]
    pub const fn data(&self) -> isize {
        self.data
    }
}

/// What one drained kqueue event means for the watcher.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KqueueDecision {
    /// A save on the watched path (§1.4 2a: "generation++; map F → crate C").
    Save {
        /// The watched path the save landed on.
        path: PathBuf,
    },
    /// The watched path vanished (deleted or renamed): the events between
    /// the names are gone — §2.1's history-lost race, the coordinator must
    /// run the one-time full stat sweep.
    HistoryLost {
        /// The path that vanished.
        path: PathBuf,
    },
}

/// Decode one drained kqueue event into the watcher's decisions.
/// `event_flags` and `filter_flags` are the kevent's `flags` and `fflags`
/// fields; `watched` is the backend's ident-fd → path table. A save decodes
/// before its vanish, so one event carrying both counts the generation and
/// still forces the sweep.
///
/// # Errors
///
/// Returns [`Error::Io`] when the event reports [`EV_ERROR`] — a failed
/// registration, refused rather than a silently unwatched path.
pub fn decode_kevent<S: std::hash::BuildHasher>(
    ident: i32,
    event_flags: u16,
    filter_flags: u32,
    watched: &HashMap<i32, PathBuf, S>,
) -> Result<Vec<KqueueDecision>, Error> {
    if event_flags & EV_ERROR != 0 {
        return Err(Error::Io(format!(
            "kqueue registration failed for fd {ident}"
        )));
    }
    let Some(path) = watched.get(&ident) else {
        // An ident the table does not hold cannot name a path; it carries
        // no decision rather than a guessed one.
        return Ok(Vec::new());
    };
    let mut decisions = Vec::new();
    if filter_flags & NOTE_WRITE != 0 {
        decisions.push(KqueueDecision::Save { path: path.clone() });
    }
    if filter_flags & (NOTE_DELETE | NOTE_RENAME) != 0 {
        decisions.push(KqueueDecision::HistoryLost { path: path.clone() });
    }
    Ok(decisions)
}

/// Platform watch backend. Linux uses `inotify`; macOS uses `kqueue`
/// (`EVFILT_VNODE` over `kevent`, the W29 macOS leg); platforms with
/// neither are stubs that report no events (the watcher still increments
/// generation via [`mark_history_lost`](Watcher::mark_history_lost) for
/// tests).
enum WatchBackend {
    #[cfg(target_os = "linux")]
    Linux {
        fd: i32,
        watched: Vec<(i32, PathBuf)>,
    },
    /// The backend could not start. It watches nothing and serves no
    /// events; the watcher carries the §2.1 history-lost flag instead of
    /// pretending the generation counter is complete.
    #[cfg(target_os = "linux")]
    Lost,
    /// The macOS kqueue descriptor and its ident-fd → path table.
    #[cfg(target_os = "macos")]
    Macos {
        kq: i32,
        watched: HashMap<i32, PathBuf>,
    },
    #[cfg(target_os = "macos")]
    Lost,
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Other,
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Error, Path, PathBuf, WatchBackend, WatchEvent};

    use std::collections::HashMap;
    use std::io;
    use std::time::Duration;

    use libc::{
        IN_CLOEXEC, IN_CLOSE_WRITE, IN_NONBLOCK, IN_Q_OVERFLOW, c_void, close, inotify_add_watch,
        inotify_init1, read,
    };

    /// `inotify_event` header length: the kernel-laid-out 16-byte prefix
    /// (`wd:u32, mask:u32, cookie:u32, len:u32`) before the variable name.
    const HEADER_LEN: usize = 16;

    impl WatchBackend {
        /// Create an `inotify` file descriptor in non-blocking, close-on-exec
        /// mode.
        pub(super) fn new() -> Result<Self, Error> {
            // SAFETY: inotify_init1 takes flags and returns an fd or -1; both
            // flags are well-defined and the fd is checked below.
            let fd = unsafe { inotify_init1(IN_NONBLOCK | IN_CLOEXEC) };
            if fd < 0 {
                return Err(Error::Io(io::Error::last_os_error().to_string()));
            }
            Ok(Self::Linux {
                fd,
                watched: Vec::new(),
            })
        }

        /// The backend for a watcher whose `inotify` could not start.
        pub(super) const fn lost() -> Self {
            Self::Lost
        }

        pub(super) fn add(&mut self, path: &Path) -> Result<(), Error> {
            let Self::Linux { fd, watched } = self else {
                return Err(Error::Io(
                    "the watch backend never started; history is lost".to_string(),
                ));
            };
            let c_path = path_to_c(path)?;
            // SAFETY: inotify_add_watch takes a valid fd, a nul-terminated path,
            // and a mask; the wd is checked below.
            let wd = unsafe { inotify_add_watch(*fd, c_path.as_ptr(), IN_CLOSE_WRITE) };
            if wd < 0 {
                return Err(Error::Io(io::Error::last_os_error().to_string()));
            }
            watched.push((wd, path.to_path_buf()));
            Ok(())
        }

        /// Poll the inotify fd for up to `timeout`, draining every readable
        /// event. A short `poll` (or an immediate read on a ready fd) bounds
        /// the wait; `IN_NONBLOCK` makes the `read` return when drained.
        pub(super) fn poll(&mut self, timeout: Duration) -> Result<Vec<WatchEvent>, Error> {
            let Self::Linux { fd, watched } = self else {
                // A lost backend serves no events; the history-lost flag, not a
                // fake generation, carries that fact to the coordinator.
                return Ok(Vec::new());
            };
            let wd_to_path: HashMap<i32, PathBuf> = watched.iter().cloned().collect();
            // Wait up to `timeout` for the fd to become readable.
            let ready = poll_readable(*fd, timeout)?;
            if !ready {
                return Ok(Vec::new());
            }
            let mut buf = [0_u8; 4096];
            let mut events = Vec::new();
            loop {
                // SAFETY: read writes into a u8 buffer of known length from a
                // valid fd; the return is the byte count (0 = EOF, -1 = error).
                let n = unsafe { read(*fd, buf.as_mut_ptr().cast::<c_void>(), buf.len()) };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::WouldBlock {
                        break;
                    }
                    return Err(Error::Io(err.to_string()));
                }
                if n == 0 {
                    break;
                }
                let mut at = 0;
                let n = usize::try_from(n).unwrap_or(0);
                while at + HEADER_LEN <= n {
                    let header_bytes = &buf[at..at + HEADER_LEN];
                    let mut wd = [0_u8; 4];
                    wd.copy_from_slice(&header_bytes[0..4]);
                    let mut mask = [0_u8; 4];
                    mask.copy_from_slice(&header_bytes[4..8]);
                    let mut name_len = [0_u8; 4];
                    name_len.copy_from_slice(&header_bytes[12..16]);
                    let wd = i32::from_le_bytes(wd);
                    let mask = u32::from_le_bytes(mask);
                    let name_len = u32::from_le_bytes(name_len) as usize;
                    at += HEADER_LEN;
                    // The event name is relative to the watched directory; for
                    // a file watch the name is empty and the path is the wd's
                    // directory. We record the watched path itself (the plan
                    // maps F → crate C; the full path is the watched one).
                    if name_len > 0 && at + name_len <= n {
                        at += name_len;
                    }
                    if mask & IN_Q_OVERFLOW != 0 {
                        events.push(WatchEvent {
                            path: None,
                            overflow: true,
                        });
                    } else {
                        let path = wd_to_path.get(&wd).cloned();
                        events.push(WatchEvent {
                            path,
                            overflow: false,
                        });
                    }
                }
                if n < buf.len() {
                    break;
                }
            }
            Ok(events)
        }
    }

    impl Drop for WatchBackend {
        fn drop(&mut self) {
            let Self::Linux { fd, .. } = self else {
                return; // nothing was opened
            };
            // SAFETY: close takes a valid fd; double-close is benign here.
            unsafe {
                close(*fd);
            }
        }
    }

    /// Wait up to `timeout` for `fd` to be readable. Returns `false` on
    /// timeout.
    fn poll_readable(fd: i32, timeout: Duration) -> Result<bool, Error> {
        let mut fds = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let secs = i32::try_from(timeout.as_secs()).unwrap_or(i32::MAX);
        let nsecs = i32::try_from(timeout.subsec_nanos()).unwrap_or(0);
        // poll uses a millisecond int timeout; `secs` is already capped at
        // `i32::MAX`, so the saturated sum cannot overflow it.
        let ms = secs.saturating_mul(1000).saturating_add(nsecs / 1_000_000);
        // SAFETY: poll takes a pollfd array pointer and a count; both valid.
        let rc = unsafe { libc::poll(std::ptr::addr_of_mut!(fds), 1, ms) };
        if rc < 0 {
            return Err(Error::Io(io::Error::last_os_error().to_string()));
        }
        Ok(rc > 0 && (fds.revents & libc::POLLIN) != 0)
    }

    /// Convert a path to a `CString` for the inotify syscalls.
    fn path_to_c(path: &Path) -> Result<std::ffi::CString, Error> {
        std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| Error::Io("path contains a NUL byte".to_string()))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl WatchBackend {
    pub(super) fn new() -> Result<Self, Error> {
        Ok(Self::Other)
    }
    /// The backend for a watcher whose native backend could not start; the
    /// stub already serves no events, so it doubles as the degraded one.
    pub(super) const fn lost() -> Self {
        Self::Other
    }
    pub(super) fn add(&mut self, _path: &Path) -> Result<(), Error> {
        Ok(())
    }
    pub(super) fn poll(&mut self, _timeout: Duration) -> Result<Vec<WatchEvent>, Error> {
        Ok(Vec::new())
    }
}

#[cfg(target_os = "macos")]
mod macos {
    //! The W29 macOS leg: the real `kqueue`/`kevent` `EVFILT_VNODE` backend.
    //! Each watched path is opened `O_EVTONLY` (the fd is the kqueue ident
    //! and the owned resource `Drop` closes), registered once with the
    //! host-neutral [`KqueueRegistration`] fields, and drained with a
    //! bounded timeout; every drained event decodes through the same
    //! [`decode_kevent`] the plan tests drive on every host.

    use std::io;
    use std::time::Duration;

    use libc::{c_void, close, kevent, kqueue, open, timespec};

    use super::{
        EV_ERROR, Error, KqueueDecision, KqueueRegistration, O_EVTONLY, Path, WatchBackend,
        WatchEvent, decode_kevent,
    };

    /// Eventlist depth per poll: the coordinator's edit loop drains at
    /// generation granularity; 64 events is far past one save burst.
    const EVENTLIST: usize = 64;

    impl WatchBackend {
        /// Create a kqueue descriptor.
        pub(super) fn new() -> Result<Self, Error> {
            // SAFETY: kqueue() takes no arguments and returns an fd or -1.
            let kq = unsafe { kqueue() };
            if kq < 0 {
                return Err(Error::Io(io::Error::last_os_error().to_string()));
            }
            Ok(Self::Macos {
                kq: kq,
                watched: std::collections::HashMap::new(),
            })
        }

        /// The backend for a watcher whose kqueue could not start.
        pub(super) const fn lost() -> Self {
            Self::Lost
        }

        pub(super) fn add(&mut self, path: &Path) -> Result<(), Error> {
            let Self::Macos { kq, watched } = self else {
                return Err(Error::Io(
                    "the watch backend never started; history is lost".to_string(),
                ));
            };
            let c_path = path_to_c(path)?;
            // SAFETY: open takes a nul-terminated path and flags; the fd is
            // checked below and owned by the backend until Drop.
            let fd = unsafe { open(c_path.as_ptr(), O_EVTONLY) };
            if fd < 0 {
                return Err(Error::Io(io::Error::last_os_error().to_string()));
            }
            let reg = KqueueRegistration::for_fd(fd);
            let change = kevent {
                ident: usize::try_from(fd).unwrap_or(0),
                filter: reg.filter(),
                flags: reg.flags(),
                fflags: reg.fflags(),
                data: reg.data(),
                udata: std::ptr::null_mut::<c_void>(),
            };
            let mut out: [kevent; 1] = unsafe { std::mem::zeroed() };
            // SAFETY: one valid changelist entry and one valid eventlist
            // slot; a null timeout registers synchronously without waiting.
            let n = unsafe {
                kevent(
                    *kq,
                    std::ptr::addr_of!(change),
                    1,
                    out.as_mut_ptr(),
                    1,
                    std::ptr::null(),
                )
            };
            if n < 0 || (n > 0 && out[0].flags & EV_ERROR != 0) {
                // SAFETY: fd is a valid open descriptor; the failed watch
                // must not leak it.
                unsafe {
                    close(fd);
                }
                return Err(Error::Io(io::Error::last_os_error().to_string()));
            }
            watched.insert(fd, path.to_path_buf());
            Ok(())
        }

        /// Poll the kqueue for up to `timeout`, draining every event, each
        /// decoded through the host-neutral decision.
        pub(super) fn poll(&mut self, timeout: Duration) -> Result<Vec<WatchEvent>, Error> {
            let Self::Macos { kq, watched } = self else {
                // A lost backend serves no events; the history-lost flag,
                // not a fake generation, carries that fact to the
                // coordinator.
                return Ok(Vec::new());
            };
            let mut list: [kevent; EVENTLIST] = unsafe { std::mem::zeroed() };
            let ts = timespec {
                tv_sec: i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX),
                tv_nsec: i64::from(timeout.subsec_nanos()),
            };
            // SAFETY: a valid descriptor, a null changelist (drain only),
            // and a valid eventlist with its count; the timeout is a valid
            // timespec pointer.
            let n = unsafe {
                kevent(
                    *kq,
                    std::ptr::null(),
                    0,
                    list.as_mut_ptr(),
                    i32::try_from(list.len()).unwrap_or(i32::MAX),
                    std::ptr::addr_of!(ts),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    return Ok(Vec::new());
                }
                return Err(Error::Io(err.to_string()));
            }
            let n = usize::try_from(n).unwrap_or(0);
            let mut events = Vec::new();
            for drained in &list[..n] {
                let fd = i32::try_from(drained.ident).unwrap_or(-1);
                for decision in decode_kevent(fd, drained.flags, drained.fflags, watched)? {
                    events.push(match decision {
                        KqueueDecision::Save { path } => WatchEvent {
                            path: Some(path),
                            overflow: false,
                        },
                        // A vanished watch reports lost history without a
                        // generation bump: the §2.1 sweep owns the truth.
                        KqueueDecision::HistoryLost { .. } => WatchEvent {
                            path: None,
                            overflow: true,
                        },
                    });
                }
            }
            Ok(events)
        }
    }

    impl Drop for WatchBackend {
        fn drop(&mut self) {
            let Self::Macos { kq, watched } = self else {
                return; // nothing was opened
            };
            // SAFETY: every fd in the table is an open O_EVTONLY descriptor
            // the backend owns; closing each before the kqueue itself.
            for fd in watched.keys() {
                unsafe {
                    close(*fd);
                }
            }
            unsafe {
                close(*kq);
            }
        }
    }

    /// Convert a path to a `CString` for the kqueue syscalls.
    fn path_to_c(path: &Path) -> Result<std::ffi::CString, Error> {
        std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| Error::Io("path contains a NUL byte".to_string()))
    }
}

/// The §2.1 no-op path: the rebuild is a no-op iff the watcher's generation
/// matches the generation stamped on the certificate stored under `cert_key`.
///
/// One integer compare plus one CAS probe — no stat sweep, no Cargo
/// resolution. Returns `Ok(true)` when the generation matches, `Ok(false)`
/// when it does not, and an error when the certificate is absent or malformed.
///
/// # Errors
///
/// Returns [`Error::NotFound`] when the certificate is absent, and
/// [`Error::Integrity`] when the stored record is not a certificate.
pub fn no_op<S>(watcher: &Watcher, store: &S, cert_key: &Key) -> Result<bool, Error>
where
    S: Store + ?Sized,
{
    let Some((tag, bytes)) = store.get(cert_key)? else {
        return Err(Error::NotFound);
    };
    let (kind, _) = Tag::unpack(tag).ok_or(Error::Integrity)?;
    if kind != Tag::Certificate {
        return Err(Error::Integrity);
    }
    let cert = Certificate::decode(&bytes)?;
    Ok(cert.generation() == watcher.generation())
}

#[cfg(test)]
mod tests {
    use super::{Certificate, Key, WatchBackend, Watcher};
    use std::path::Path;
    use std::time::Duration;

    fn rl(seed: u8) -> Key {
        Key::domain("smelt cert test", &[&[seed]])
    }

    #[test]
    fn a_watcher_that_cannot_watch_admits_history_is_lost() {
        // §2.1: "A watcher 'history lost' flag ... forces a one-time full
        // stat sweep". The degraded watcher — no backend — reports lost
        // history and serves no events, instead of panicking or faking a
        // generation the coordinator would trust.
        let mut degraded = Watcher {
            generation: 0,
            history_lost: true,
            backend: WatchBackend::lost(),
        };
        assert!(degraded.history_lost());
        assert_eq!(degraded.generation(), 0);
        assert_eq!(
            degraded.poll(Duration::ZERO).unwrap().len(),
            0,
            "a lost backend serves no events, not even a fake one"
        );
        #[cfg(target_os = "linux")]
        {
            assert!(
                degraded.add(Path::new("src/lib.rs")).is_err(),
                "a lost backend must refuse new watches, not fake them"
            );
        }
    }

    #[test]
    fn certificate_round_trips() {
        let cert = Certificate::new(3, rl(1));
        let bytes = cert.encode();
        let reopened = Certificate::decode(&bytes).unwrap();
        assert_eq!(reopened, cert);
        assert_eq!(reopened.key(), cert.key());
    }

    #[test]
    fn certificate_decode_rejects_bad_magic() {
        let mut bytes = Certificate::new(1, rl(2)).encode();
        bytes[0] = 0;
        assert!(Certificate::decode(&bytes).is_err());
    }

    #[test]
    fn certificate_decode_rejects_truncated() {
        let bytes = Certificate::new(1, rl(3)).encode();
        assert!(Certificate::decode(&bytes[..10]).is_err());
    }

    #[test]
    fn certificate_key_is_stable_and_distinct() {
        let a = Certificate::new(1, rl(1));
        let b = Certificate::new(2, rl(1));
        let c = Certificate::new(1, rl(2));
        assert_eq!(a.key(), a.key());
        assert_ne!(a.key(), b.key(), "generation must discriminate");
        assert_ne!(a.key(), c.key(), "read-list must discriminate");
    }
}
