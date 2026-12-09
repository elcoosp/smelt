//! The fork-server: the real process edge of §1.4 `smelt test` step 3
//! (§5 W27).
//!
//! > "3. selected tests: build test image (same peregrine path as run),
//! >        execute via a fork-server (one process per test), parallel, with
//! >        timeouts + retries."
//!
//! The noun is the process edge itself: resident **server processes**
//! (spawned by the coordinator, `smelt fork-server` — the `smelt-driver
//! worker` sibling, dispatched on raw argv before the §2.1 parser because
//! it is machinery, not one of the seven commands) that **fork one fresh
//! child per attempt** (`fork(2)`), exec the crate's real test harness
//! binary pinned to one test (`execv` + `--exact`), observe it with
//! `waitpid`, and kill a child that outlives its deadline (`kill(SIGKILL)`
//! → [`Outcome::Hung`]). One forked child serves exactly one attempt —
//! the isolation contract the cas executor core
//! ([`drive_exec`](smelt_cas::drive_exec)) audits as
//! [`ExecViolation::ProcessReuse`](smelt_cas::ExecViolation::ProcessReuse)
//! — and the coordinator-side [`ForkServerPool`] keeps one attempt in
//! flight per server, so `width` servers run `width` tests in parallel;
//! a retry is a fresh request, and a fresh request is a fresh `fork(2)`,
//! hence a fresh pid.
//!
//! The wire is the D-02 shape — a decimal length line precedes each
//! record — with the fork-server's own record bodies: an
//! [`AttemptRequest`] (binary, exact test name, deadline) in, an
//! [`AttemptReport`] (pid, outcome) out.
//!
//! The `fork`/`execv`/`waitpid`/`kill` syscalls are the module's unsafe
//! surface (§6: unsafe confined to the syscall seam with SAFETY
//! comments); the server process is single-threaded, so the fork never
//! crosses a thread.

use std::ffi::CString;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use smelt_cas::Outcome;

/// The poll cadence the server reaps a live child with: the deadline is
/// the request's, the granularity is this sleep.
const REAP_POLL: Duration = Duration::from_micros(200);

/// One attempt request (coordinator → server): the test harness binary to
/// exec, the exact test name to pin it to, and the attempt's deadline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttemptRequest {
    /// The harness binary the child execs.
    pub binary: PathBuf,
    /// The test's report spelling, passed as `--exact`.
    pub test: String,
    /// How long the child may run before the server kills it.
    pub timeout: Duration,
}

/// One attempt's report (server → coordinator): the forked child's
/// process id and the outcome that process observed. The pid is what the
/// executor core's audit binds — one pid serves one attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttemptReport {
    /// The forked child's process id.
    pub pid: u64,
    /// What the child's exit taught: exit 0 passed, any other exit or a
    /// foreign signal failed, the server's deadline kill hung.
    pub outcome: Outcome,
}

/// The wire code of an [`Outcome`] on the fork-server's record body.
fn outcome_code(outcome: Outcome) -> u8 {
    match outcome {
        Outcome::Pass => 0,
        Outcome::Fail => 1,
        Outcome::Hung => 2,
    }
}

/// Inverse of [`outcome_code`]. Unknown codes are refused.
fn outcome_from_code(code: u8) -> io::Result<Outcome> {
    match code {
        0 => Ok(Outcome::Pass),
        1 => Ok(Outcome::Fail),
        2 => Ok(Outcome::Hung),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown fork-server outcome code {other}"),
        )),
    }
}

/// Write one framed record (D-02's shape: a decimal length line precedes
/// each record body).
fn write_record(stream: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    writeln!(stream, "{}", payload.len())?;
    stream.write_all(payload)
}

/// Read one framed record; `None` at end of stream (the peer closed its
/// side).
fn read_record(stream: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = String::new();
    let read = stream.read_line(&mut line)?;
    if read == 0 {
        return Ok(None);
    }
    let len: usize = line.trim().parse().map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the fork-server frame length is not a decimal number: {error}"),
        )
    })?;
    let mut payload = vec![0_u8; len];
    stream.read_exact(&mut payload)?;
    Ok(Some(payload))
}

fn encode_request(request: &AttemptRequest) -> Vec<u8> {
    let mut payload = Vec::new();
    let path = request.binary.as_os_str().as_bytes();
    payload.extend_from_slice(&u64::try_from(path.len()).unwrap_or(u64::MAX).to_le_bytes());
    payload.extend_from_slice(path);
    let name = request.test.as_bytes();
    payload.extend_from_slice(&u64::try_from(name.len()).unwrap_or(u64::MAX).to_le_bytes());
    payload.extend_from_slice(name);
    payload.extend_from_slice(
        &u64::try_from(request.timeout.as_millis())
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    payload
}

fn decode_request(payload: &[u8]) -> io::Result<AttemptRequest> {
    fn take_field(payload: &mut &[u8]) -> io::Result<Vec<u8>> {
        let len = payload
            .get(..8)
            .and_then(|field| <[u8; 8]>::try_from(field).ok())
            .map(u64::from_le_bytes)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "the request field is truncated")
            })?;
        *payload = payload.get(8..).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "the request is truncated")
        })?;
        let bytes = payload
            .get(..usize::try_from(len).unwrap_or(usize::MAX))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "the request field overruns")
            })?
            .to_vec();
        *payload = payload
            .get(usize::try_from(len).unwrap_or(usize::MAX)..)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "the request is truncated")
            })?;
        Ok(bytes)
    }
    let mut cursor = payload;
    let path = take_field(&mut cursor)?;
    let test = take_field(&mut cursor)?;
    let millis = cursor
        .get(..8)
        .and_then(|field| <[u8; 8]>::try_from(field).ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the request is truncated"))?;
    Ok(AttemptRequest {
        binary: PathBuf::from(std::ffi::OsString::from_vec(path)),
        test: String::from_utf8(test)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?,
        timeout: Duration::from_millis(millis),
    })
}

fn encode_report(report: &AttemptReport) -> Vec<u8> {
    let mut payload = Vec::with_capacity(9);
    payload.extend_from_slice(&report.pid.to_le_bytes());
    payload.push(outcome_code(report.outcome));
    payload
}

fn decode_report(payload: &[u8]) -> io::Result<AttemptReport> {
    let pid = payload
        .get(..8)
        .and_then(|field| <[u8; 8]>::try_from(field).ok())
        .map(u64::from_le_bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the report is truncated"))?;
    let outcome =
        outcome_from_code(*payload.get(8).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "the report is truncated")
        })?)?;
    Ok(AttemptReport { pid, outcome })
}

/// Serve the fork-server loop over the process's own stdin/stdout: one
/// request per attempt, one forked child per attempt, one report per
/// attempt, until the request stream ends. The exit code follows the
/// loop's fate (0 clean, 1 on a broken edge).
///
/// # Errors
///
/// Propagates the wire's and the process edge's IO failures to the
/// caller (the binary maps them to a nonzero exit).
pub fn serve<R: BufRead, W: Write>(reader: &mut R, writer: &mut W) -> io::Result<i32> {
    while let Some(payload) = read_record(reader)? {
        let request = decode_request(&payload)?;
        if !request.binary.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "the test binary {} is missing: the coordinator compiled it this session",
                    request.binary.display()
                ),
            ));
        }
        // Flush before forking: the child inherits the buffered stream,
        // and a buffered reply that crossed the fork would land twice.
        writer.flush()?;
        let report = attempt(&request)?;
        write_record(writer, &encode_report(&report))?;
        writer.flush()?;
    }
    Ok(0)
}

/// The binary's own entry into [`serve`]: lock the process's stdin/stdout
/// and run the loop to completion.
#[must_use]
pub fn serve_process() -> i32 {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    match serve(&mut reader, &mut writer) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("smelt fork-server: {error}");
            1
        }
    }
}

/// The server's side of one attempt: fork, exec the harness pinned to the
/// one test, wait with the deadline, kill on overrun.
fn attempt(request: &AttemptRequest) -> io::Result<AttemptReport> {
    let path = CString::new(request.binary.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let exact = CString::new("--exact")
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let name = CString::new(request.test.as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let argv: [*const libc::c_char; 4] = [
        path.as_ptr(),
        exact.as_ptr(),
        name.as_ptr(),
        std::ptr::null(),
    ];

    // SAFETY: `fork` takes no arguments. The server is single-threaded,
    // so the child inherits no locks; between fork and exec the child
    // performs only async-signal-safe calls (close, execv, _exit).
    let pid = unsafe { libc::fork() };
    match pid {
        -1 => Err(io::Error::last_os_error()),
        0 => {
            // The child: sever the server's pipes first — the exec'd
            // harness must never write into the reply stream or read the
            // request stream — then exec the one pinned test.
            unsafe {
                libc::close(0);
                libc::close(1);
                libc::execv(path.as_ptr(), argv.as_ptr());
                // execv returns only on failure; no stdio runs past here.
                libc::_exit(127);
            }
        }
        process => wait_with_deadline(process, request.timeout),
    }
}

/// Reap `process` (the forked child), killing it at the deadline. The
/// exit classification: exit 0 is a pass, any other exit or a foreign
/// signal is a fail (a crash is a deterministic observation, not a hang —
/// only this server's deadline kill yields [`Outcome::Hung`]).
fn wait_with_deadline(process: libc::pid_t, timeout: Duration) -> io::Result<AttemptReport> {
    let pid = u64::try_from(process).unwrap_or(0);
    let deadline = Instant::now() + timeout;
    loop {
        let mut status: libc::c_int = 0;
        // SAFETY: `waitpid` on our own forked child; `WNOHANG` keeps the
        // server responsive to the deadline.
        let waited = unsafe { libc::waitpid(process, &raw mut status, libc::WNOHANG) };
        if waited == process {
            return Ok(AttemptReport {
                pid,
                outcome: classify_exit(status),
            });
        }
        if waited < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if Instant::now() >= deadline {
            // SAFETY: `kill(SIGKILL)` on our own child; the blocking reap
            // below leaves no zombie behind the server.
            unsafe { libc::kill(process, libc::SIGKILL) };
            loop {
                let mut status: libc::c_int = 0;
                // SAFETY: blocking `waitpid` on the child this server just
                // killed; `EINTR` retries.
                let reaped = unsafe { libc::waitpid(process, &raw mut status, 0) };
                if reaped == process {
                    break;
                }
                if reaped < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
            }
            return Ok(AttemptReport {
                pid,
                outcome: Outcome::Hung,
            });
        }
        std::thread::sleep(REAP_POLL);
    }
}

/// The child's exit status → the attempt's outcome.
fn classify_exit(status: libc::c_int) -> Outcome {
    if libc::WIFEXITED(status) {
        if libc::WEXITSTATUS(status) == 0 {
            Outcome::Pass
        } else {
            Outcome::Fail
        }
    } else {
        // Signaled without our deadline kill: a crash is a failure.
        Outcome::Fail
    }
}

/// One resident server process: a spawned `smelt fork-server` with its
/// pipe ends. At most one attempt is in flight per server.
struct ServerHandle {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

/// The coordinator-side pool of resident fork-server processes. `width`
/// servers run `width` attempts in parallel; each [`Self::dispatch`] /
/// [`Self::collect`] pair is one attempt served by one fresh forked child.
pub struct ForkServerPool {
    servers: Vec<ServerHandle>,
    next: usize,
}

impl ForkServerPool {
    /// Spawn `width` resident fork-servers running `binary` (the `smelt`
    /// binary in its fork-server mode). At least one server is spawned.
    ///
    /// # Errors
    ///
    /// Returns the spawn's IO failure (a missing binary, a broken pipe).
    pub fn spawn(binary: &Path, width: usize) -> io::Result<Self> {
        let mut servers = Vec::with_capacity(width.max(1));
        for _ in 0..width.max(1) {
            let mut child = Command::new(binary)
                .arg("fork-server")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let stdin = child.stdin.take().ok_or_else(broken_pipe)?;
            let stdout = child.stdout.take().ok_or_else(broken_pipe)?;
            servers.push(ServerHandle {
                child,
                stdin: Some(stdin),
                stdout: BufReader::new(stdout),
            });
        }
        Ok(Self { servers, next: 0 })
    }

    /// How many servers (and thus parallel attempts) the pool carries.
    #[must_use]
    pub fn width(&self) -> usize {
        self.servers.len()
    }

    /// Send one attempt to the next server (round-robin) and return the
    /// slot it flies on. The reply arrives through [`Self::collect`].
    ///
    /// # Errors
    ///
    /// Returns the write's IO failure.
    pub fn dispatch(&mut self, request: &AttemptRequest) -> io::Result<usize> {
        let slot = self.next;
        self.next = (self.next + 1) % self.servers.len();
        let server = &mut self.servers[slot];
        let stdin = server.stdin.as_mut().ok_or_else(broken_pipe)?;
        write_record(stdin, &encode_request(request))?;
        stdin.flush()?;
        Ok(slot)
    }

    /// Read one attempt's report from `slot` (blocking until the forked
    /// child lands or the deadline kill fires).
    ///
    /// # Errors
    ///
    /// Returns the read's IO failure, and an unexpected end of stream
    /// when the server closed its pipe before reporting.
    pub fn collect(&mut self, slot: usize) -> io::Result<AttemptReport> {
        let Some(payload) = read_record(&mut self.servers[slot].stdout)? else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the fork-server closed its pipe before the attempt's report",
            ));
        };
        decode_report(&payload)
    }
}

/// The pipe-shaped IO error every lost server end maps to.
fn broken_pipe() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the fork-server's pipe is gone")
}

impl Drop for ForkServerPool {
    fn drop(&mut self) {
        // Closing the request pipes ends the servers' loops; each drains
        // its live child (the deadline already killed the hung ones) and
        // exits, and the wait reaps the process.
        for server in &mut self.servers {
            drop(server.stdin.take());
            let _ = server.child.wait();
        }
    }
}
