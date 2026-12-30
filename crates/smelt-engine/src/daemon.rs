//! The resident worker daemon (W108): the pool's workers, kept alive
//! between `smelt` invocations.
//!
//! Every `smelt-driver worker` process pays the sysroot dylib load at
//! exec (~21 ms measured on this host), and §2.3.1's process-global
//! backend registry means every plugin attempt needs a process that has
//! run no session — so a build that streams units through fresh workers
//! pays that load once per unit. The daemon holds a small stack of
//! pre-spawned, never-used workers and hands one to each connection: the
//! client speaks the worker protocol straight over the socket, the
//! daemon relays the bytes to the worker's pipes, and replaces the used
//! worker behind it.
//!
//! Lifecycle: one daemon per root, its socket beside the arena
//! (`<root>/target/smelt/daemon.sock`), started on demand by the pool
//! and never by the user. It exits when its socket is gone (the root was
//! cleaned) or after [`DaemonSpec::idle`] without a connection, so a
//! scratch root that the test suite deletes takes its daemon with it.

use std::io::BufReader;
use std::net::Shutdown;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::pool::spawn_worker_child;
use crate::proto::{read_handshake, write_handshake};
use smelt_cas::Class;

/// The daemon's socket for one root: in the system temp dir, named by the
/// root's arena path, so a copied tree never inherits another root's
/// daemon and no socket file sits inside the project.
#[must_use]
pub fn socket_path(arena: &Path) -> PathBuf {
    let key = smelt_cas::Key::of(arena.as_os_str().as_bytes()).to_string();
    let short: String = key.chars().take(16).collect();
    std::env::temp_dir()
        .join("smelt-daemons")
        .join(format!("{short}.sock"))
}

/// The floor of the daemon's never-used worker stack. One keeps a
/// serial root's idle footprint to a single rustc-loaded process; a
/// parallel build raises the stack to the demand it observes.
pub const DAEMON_POOL: usize = 1;

/// How many never-used workers a daemon keeps ready at most. A worker
/// holds a rustc-loaded process (~27 MB RSS measured here), so the idle
/// stack is capped at a small constant rather than the machine's core
/// count: enough to cover a parallel edit loop without letting an idle
/// root pin a worker per core.
pub const DAEMON_POOL_MAX: usize = 4;

/// The worker stack a daemon should keep for a build that used `slots`:
/// its measured slot demand, clamped to the bounded idle stack.
#[must_use]
pub fn pool_target(slots: usize) -> usize {
    slots.clamp(DAEMON_POOL, DAEMON_POOL_MAX)
}

/// How long a daemon with no connection exits after. Long enough that a
/// human's edit-build-edit loop keeps its warm stack, short enough that
/// an abandoned root leaves nothing running for long.
pub const DAEMON_IDLE: Duration = Duration::from_secs(120);

/// What the daemon serves: the driver binary it spawns workers from, the
/// per-root arena and incremental directory those workers take, the
/// socket it listens on, how many fresh workers it keeps ready and when
/// it gives up.
#[derive(Clone, Debug)]
pub struct DaemonSpec {
    /// The `smelt-driver` binary the workers are spawned from.
    pub driver: PathBuf,
    /// The root's arena (`<root>/target/smelt/arena.cas`).
    pub arena: PathBuf,
    /// The root's incremental directory.
    pub incremental: PathBuf,
    /// The socket the client connects to.
    pub socket: PathBuf,
    /// How many never-used workers stay ready.
    pub pool: usize,
    /// The idle budget: no connection for this long and the daemon exits.
    pub idle: Duration,
}

/// One pre-spawned worker the daemon holds: the process, its request
/// pipe, and the reader already past the §2.3.1 handshake.
struct FreshWorker {
    child: std::process::Child,
    stdin: std::process::ChildStdin,
    outcome: BufReader<std::process::ChildStdout>,
}

/// Spawn one worker for the daemon: the child, the handshake consumed,
/// and the pipes ready.
fn fresh_worker(spec: &DaemonSpec) -> std::io::Result<FreshWorker> {
    let (mut child, stdin, mut outcome) =
        spawn_worker_child(&spec.driver, &spec.arena, &spec.incremental, Class::P)?;
    if let Err(error) = read_handshake(&mut outcome) {
        end_child(&mut child);
        return Err(error);
    }
    Ok(FreshWorker {
        child,
        stdin,
        outcome,
    })
}

/// Take the per-socket lock for the stale-check-and-bind window. Two
/// daemons racing on one root serialize here: the loser sees a reachable
/// socket and leaves instead of unlinking the winner's file.
fn lock_socket(socket: &Path) -> std::io::Result<std::fs::File> {
    let lock = socket.with_extension("lock");
    if let Some(parent) = lock.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)?;
    // SAFETY: the descriptor is valid for the lifetime of `file` and
    // `flock` only operates on this open file description.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

/// The daemon's ready stack and the capacity its refills must respect.
/// `filling` counts refills that reserved a slot before spawning outside
/// the lock, so a burst of closing connections cannot spawn redundant
/// workers past the target and retire them.
struct ReadyPool {
    workers: Vec<FreshWorker>,
    target: usize,
    filling: usize,
}

impl ReadyPool {
    fn new(target: usize) -> Self {
        Self {
            workers: Vec::new(),
            target,
            filling: 0,
        }
    }

    fn take(&mut self) -> Option<FreshWorker> {
        self.workers.pop()
    }

    fn reserve_refill(&mut self) -> bool {
        if self.workers.len() + self.filling < self.target {
            self.filling += 1;
            true
        } else {
            false
        }
    }

    fn finish_refill(&mut self, worker: Option<FreshWorker>) {
        self.filling = self.filling.saturating_sub(1);
        if let Some(worker) = worker {
            if self.workers.len() < self.target {
                self.workers.push(worker);
            } else {
                retire(worker);
            }
        }
    }

    fn raise_target(&mut self, demand: usize) {
        self.target = pool_target(self.target.max(demand));
    }
}

/// Fill the ready stack: every worker pays the sysroot dylib load, so
/// the initial workers spawn on their own threads and the first client
/// waits for its hand-over.
fn spawn_pool(spec: &DaemonSpec) -> Arc<Mutex<ReadyPool>> {
    let pool = Arc::new(Mutex::new(ReadyPool::new(pool_target(spec.pool))));
    let ready: Vec<FreshWorker> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..pool_target(spec.pool))
            .map(|_| scope.spawn(|| fresh_worker(spec).ok()))
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok().flatten())
            .collect()
    });
    if let Ok(mut guard) = pool.lock() {
        guard.workers.extend(ready);
    }
    pool
}

/// The idle watchdog: a daemon whose root was cleaned (its socket file
/// is gone) or that nobody has talked to for the idle budget leaves —
/// the workers it holds are ended in [`serve`] and the listener wakes
/// through `wake`. A live connection is never idle, however long its
/// session runs.
fn watch_for_stop(
    spec: &DaemonSpec,
    last: &Arc<Mutex<Instant>>,
    active: &Arc<AtomicUsize>,
    stop: &Arc<AtomicBool>,
    wake: UnixStream,
) {
    let last = Arc::clone(last);
    let active = Arc::clone(active);
    let stop = Arc::clone(stop);
    let spec = spec.clone();
    std::thread::spawn(move || {
        use std::io::Write as _;
        loop {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
            let idle = last.lock().map_or(Duration::ZERO, |at| at.elapsed());
            let root_gone = spec.arena.parent().is_none_or(|dir| !dir.exists());
            let serving = active.load(Ordering::Relaxed) > 0;
            if root_gone || (!serving && (idle >= spec.idle || !spec.socket.exists())) {
                stop.store(true, Ordering::Relaxed);
                let mut wake = &wake;
                let _ = wake.write_all(&[0]);
                return;
            }
        }
    });
}

/// Accept connections until the wake pipe signals shutdown. `poll`
/// blocks on the listener with no sleep on the handshake path, and also
/// watches the wake pipe so the watchdog can end an idle daemon without
/// `process::exit` skipping worker cleanup.
fn accept_connections(
    listener: &UnixListener,
    wake_reader: &UnixStream,
    spec: &DaemonSpec,
    pool: &Arc<Mutex<ReadyPool>>,
    last: &Arc<Mutex<Instant>>,
    active: &Arc<AtomicUsize>,
) {
    loop {
        let mut fds = [
            libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `poll` only reads and writes the two initialized
        // pollfd entries for the duration of the call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if fds[1].revents != 0 {
            return;
        }
        if fds[0].revents & libc::POLLIN == 0 {
            if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return;
            }
            continue;
        }
        let Ok((stream, _)) = listener.accept() else {
            continue;
        };
        if let Ok(mut at) = last.lock() {
            *at = Instant::now();
        }
        let pool = Arc::clone(pool);
        let spec = spec.clone();
        let active = Arc::clone(active);
        let now = active.fetch_add(1, Ordering::Relaxed) + 1;
        if let Ok(mut guard) = pool.lock() {
            guard.raise_target(now);
        }
        std::thread::spawn(move || {
            serve_connection(stream, &pool, &spec);
            active.fetch_sub(1, Ordering::Relaxed);
        });
    }
}

/// Serve the daemon loop until the socket is gone or the idle budget
/// runs out.
///
/// # Errors
///
/// Returns the listener's IO failure (the socket cannot be bound, or the
/// listener died underneath the loop).
pub fn serve(spec: &DaemonSpec) -> std::io::Result<()> {
    if let Some(parent) = spec.socket.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let listener = {
        let _lock = lock_socket(&spec.socket)?;
        if spec.socket.exists() {
            // A live daemon already owns this root: never steal its
            // socket. Only a socket nobody answers on is stale and safe
            // to clear.
            if reachable(&spec.socket) {
                return Ok(());
            }
            let _ = std::fs::remove_file(&spec.socket);
        }
        UnixListener::bind(&spec.socket)?
    };
    let pool = spawn_pool(spec);
    let last = Arc::new(Mutex::new(Instant::now()));
    let active = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (wake_reader, wake_writer) = UnixStream::pair()?;
    watch_for_stop(spec, &last, &active, &stop, wake_writer);
    accept_connections(&listener, &wake_reader, spec, &pool, &last, &active);
    stop.store(true, Ordering::Relaxed);
    let _ = std::fs::remove_file(&spec.socket);
    let held: Vec<FreshWorker> = pool.lock().map_or_else(
        |_| Vec::new(),
        |mut guard| std::mem::take(&mut guard.workers),
    );
    for worker in held {
        retire(worker);
    }
    Ok(())
}

/// Hand one worker to one connection: write the client's handshake,
/// relay both directions until either side closes, then retire the used
/// worker (it has run a session — §2.3.1 retires it either way) and
/// refill the stack behind it.
fn serve_connection(stream: UnixStream, pool: &Arc<Mutex<ReadyPool>>, spec: &DaemonSpec) {
    let taken = pool.lock().ok().and_then(|mut guard| guard.take());
    let Some(worker) = taken.or_else(|| fresh_worker(spec).ok()) else {
        return;
    };
    let FreshWorker {
        mut child,
        stdin,
        outcome,
    } = worker;
    let Ok(mut answer) = stream.try_clone() else {
        end_child(&mut child);
        return;
    };
    if write_handshake(&mut answer).is_err() {
        end_child(&mut child);
        return;
    }
    // The client's requests flow into the worker's stdin, its outcomes
    // back out: the daemon only moves bytes, so the framing stays the
    // protocol the worker and the pool already speak.
    let mut request = stream;
    let mut worker_in = stdin;
    let pump = std::thread::spawn(move || {
        relay(&mut request, &mut worker_in);
    });
    let mut outcomes = outcome;
    relay(&mut outcomes, &mut answer);
    // The client reads outcomes until EOF: the write side closes here,
    // the same EOF the worker's own pipe would give it. Shutting both
    // directions also releases the request pump if the client still has
    // its write side open when the worker dies.
    let _ = answer.shutdown(Shutdown::Both);
    let _ = pump.join();
    end_child(&mut child);
    // Refill only what the stack is missing: a build that retires several
    // slots closes several connections at once. The reservation counts
    // refills already spawning outside the lock, so each closing
    // connection spawns at most one worker and never more than the target.
    let reserved = pool.lock().is_ok_and(|mut guard| guard.reserve_refill());
    if reserved {
        let fresh = fresh_worker(spec).ok();
        if let Ok(mut guard) = pool.lock() {
            guard.finish_refill(fresh);
        } else if let Some(fresh) = fresh {
            retire(fresh);
        }
    }
}

/// Relay bytes from one stream to another until EOF or a write failure.
///
/// The relay is an explicit loop rather than [`std::io::copy`]: on Linux
/// `io::copy` lowers a socket-to-pipe copy to `splice`, and a relayed
/// request could stall in the kernel with the bytes already written. The
/// daemon only moves the protocol's small messages, so the loop costs
/// nothing and behaves the same on every platform.
fn relay(from: &mut impl std::io::Read, to: &mut impl std::io::Write) {
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if to.write_all(&buf[..n]).is_err() {
            break;
        }
        let _ = to.flush();
    }
}

/// End a worker process and reap it.
fn end_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// End a worker the daemon no longer hands out.
fn retire(mut worker: FreshWorker) {
    end_child(&mut worker.child);
}

/// Whether a daemon is listening on `socket` right now.
#[must_use]
pub fn reachable(socket: &std::path::Path) -> bool {
    UnixStream::connect(socket).is_ok()
}
