//! The persistent worker: one process, one loop, one compile at a time.
//!
//! §2.3.1 of `docs/ARCHITECTURE.md`:
//!
//! > "**Fix: `Command::spawn` × N once at startup; each worker loops
//! >  `run_compiler(args, &mut callbacks)`, one session at a time.** A crash
//! >  in one worker never touches the others."
//!
//! `run_compiler`'s driving form on the pinned nightly is
//! `rustc_driver_impl::compiler_entrypoint(args, callbacks)` — the driver
//! loop's own entry, the shape §2.3.1 names (`run_compiler(args, &mut
//! callbacks)`, one session at a time) — so this module is that loop
//! verbatim: read one [`Job`], materialize the session's VFS out of the
//! shared CAS mapping, run the entrypoint once, report, repeat. Since W09
//! every session compiles with `-Cincremental` over the coordinator's
//! per-root RAM directory (§2.3.5, D-07): the dep-graph a session saves
//! is the one its successor loads, so the loop's second session of a unit
//! answers over real recorded inputs. The
//! §2.3.1 session-recycling invariant is structural here: each job's
//! arenas and `GlobalCtxt` live inside one `compiler_entrypoint` call,
//! and the process-global CAS handle is the shared mapping's path,
//! reopened per session.
//!
//! Failure semantics (§2.3.2): a fatal compile error is reported as an
//! [`Outcome::Err`] and the process exits nonzero; the coordinator's pool
//! respawns the worker exactly as it would a crashed one, so a session
//! that ended in an error can never poison the next one. Real crashes
//! (the ICE hook aborts) reach the coordinator as a closed pipe — same
//! recovery.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use rustc_driver_impl::catch_fatal_errors;
use smelt_cas::{FileStore, Key, Store};

/// The `QoS` class the pool's spawn env pins this worker to (§2.3.6): the
/// E-class slots run codegen, link, and IO, and their processes announce
/// themselves with `SMELT_DRIVER_QOS=utility` so the worker loop drops its
/// own priority before the first session. The P-class slots (FE) spawn
/// without the variable and keep the default priority.
const QOS_ENV: &str = "SMELT_DRIVER_QOS";

/// Apply the announced `QoS` class to this process (§2.3.6: "`QoS`: macOS
/// `pthread_set_qos_class_self_np(USER_INTERACTIVE)` FE / `UTILITY` CG;
/// Linux `nice`/`SCHED_BATCH`"). A failure is honest and silent-never: the
/// class is an optimization, not a correctness edge, so an OS that refuses
/// the call only costs scheduling fairness — but the refusal is reported
/// to stderr, never swallowed.
fn apply_qos() {
    let Ok(class) = std::env::var(QOS_ENV) else {
        return;
    };
    if class != "utility" {
        eprintln!("smelt-driver worker: unknown QOS class `{class}`; running at default priority");
        return;
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `nice(2)` and `sched_setScheduler(2)` touch only this
        // process's scheduling parameters; no pointers, no invariants.
        unsafe {
            if libc::nice(10) == -1 {
                eprintln!("smelt-driver worker: nice(10) refused; running at default priority");
            }
            let param = libc::sched_param { sched_priority: 0 };
            if libc::sched_setscheduler(0, libc::SCHED_BATCH, &raw const param) != 0 {
                eprintln!("smelt-driver worker: SCHED_BATCH refused; running at default priority");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `pthread_set_qos_class_self_np` sets this thread's `QoS`
        // class; it touches only this thread's scheduling parameters and
        // no invariants are involved. The class enum lives under
        // `libc::qos_class_t` (libc exposes no flat constant for it).
        unsafe {
            let status =
                libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
            if status != 0 {
                eprintln!(
                    "smelt-driver worker: pthread_set_qos_class_self_np refused; running at default priority"
                );
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        eprintln!(
            "smelt-driver worker: no QOS mapping for this platform; running at default priority"
        );
    }
}

use crate::vfs::{RamVfs, materialize};
use smelt_engine::proto::{
    Job, Outcome, Report, Request, read_request, write_handshake, write_outcome,
};

/// Apply the per-job environment (§3.2 W32) the coordinator sent for this
/// session: set every name in `job.env`, and remove every name a previous
/// job applied that the current one does not, so one session's `OUT_DIR`
/// never leaks into the next session's `env!`/`include!` resolution. The
/// worker loop is single-threaded and the sole writer of these names, so
/// the edition-2024 `set_var`/`remove_var` calls are confined to it.
fn apply_job_env(job: &Job, applied: &mut Vec<String>) {
    let current: std::collections::BTreeSet<&str> = job.env.keys().map(String::as_str).collect();
    applied.retain(|name| {
        if current.contains(name.as_str()) {
            true
        } else {
            // SAFETY: the worker loop is the single thread and the sole
            // writer of the job-applied env names; no concurrent reader.
            unsafe {
                std::env::remove_var(name);
            }
            false
        }
    });
    for (name, value) in &job.env {
        // SAFETY: as above — single-threaded, sole writer of these names.
        unsafe {
            std::env::set_var(name, value);
        }
        if !applied.iter().any(|existing| existing == name) {
            applied.push(name.clone());
        }
    }
}

/// Where the worker finds the shared CAS mapping and its incremental
/// store. The coordinator sets these per spawned process (§2.3.1's
/// canonized wire contract: `WorkerEnv { cas_arena_path, incremental_dir }`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerEnv {
    /// The shared CAS arena file both sides map (§1.3: one storage
    /// primitive; the worker's view is read-only).
    pub arena: PathBuf,
    /// The records store the plugin writes its per-crate fallback reasons
    /// into and this worker verifies them from (§2.4.5, INV-01). `None`
    /// when the coordinator did not name one: a plugin failure then has
    /// nothing to check and the unit fails.
    pub fallbacks: Option<PathBuf>,
    /// The per-build-root RAM incremental directory (§2.3.5, D-07): the
    /// directory every session of the root's units re-opens, so a warm
    /// session loads the dep-graph its predecessor saved. The worker
    /// creates it when missing and never deletes it — the directory
    /// outlives sessions by design, and its lifecycle is the coordinator
    /// root's (M4's `smelt gc` reaps superseded stores).
    pub incremental: PathBuf,
}

impl WorkerEnv {
    /// Read the environment the coordinator spawned this process with.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic naming the missing variable when the process
    /// was not spawned by the pool.
    pub fn from_process_env() -> Result<Self, String> {
        let arena = std::env::var_os("SMELT_DRIVER_ARENA")
            .ok_or_else(|| "smelt-driver worker: SMELT_DRIVER_ARENA is not set".to_owned())?;
        let incremental = std::env::var_os("SMELT_DRIVER_INCREMENTAL_DIR").ok_or_else(|| {
            "smelt-driver worker: SMELT_DRIVER_INCREMENTAL_DIR is not set".to_owned()
        })?;
        Ok(Self {
            arena: PathBuf::from(arena),
            fallbacks: std::env::var_os("SMELT_FALLBACKS").map(PathBuf::from),
            incremental: PathBuf::from(incremental),
        })
    }
}

/// The callbacks one session drives `compiler_entrypoint` with: the only
/// seam it touches is `Config.file_loader`, boxed from the session's
/// materialized VFS (§2.3.3).
struct SessionCallbacks {
    vfs: RamVfs,
}

impl rustc_driver_impl::Callbacks for SessionCallbacks {
    fn config(&mut self, config: &mut rustc_interface::Config) {
        // The plan's boxed loader: `Some(Box<CasFileLoader>)` over the CAS
        // arena, so no source file is read from disk on the hot path.
        config.file_loader = Some(Box::new(self.vfs.clone()));
    }
}

/// Run the worker loop to EOF: one job per iteration, one session per job.
/// Returns the process exit code (0 drained cleanly; a failed compile
/// reported its [`Outcome::Err`] first, then exits nonzero so the
/// coordinator respawns the process — §2.3.2).
pub fn run_worker(input: &mut impl BufRead, output: &mut impl Write, env: &WorkerEnv) -> i32 {
    // §2.3.6: an E-class slot's process drops its priority before its
    // first session, so its CG work never starves a P-class front-end.
    apply_qos();
    // The protocol-version handshake (§2.3.1): one line before the first
    // request, so a version mismatch fails loudly instead of mis-framing.
    if write_handshake(output).is_err() {
        return 1;
    }
    // §3.2 W32: the per-job environment (OUT_DIR, …) a reader crate's
    // build script left for it. Applied per session and cleared before the
    // next, so one job's OUT_DIR never leaks into another's compile.
    let mut applied_env: Vec<String> = Vec::new();
    loop {
        // EOF or corrupt framing: the coordinator closed or restarted us.
        // Drain successfully.
        let Ok(request) = read_request(input) else {
            return 0;
        };
        match request {
            Request::Quit => return 0,
            Request::Run(job) => {
                apply_job_env(&job, &mut applied_env);
                match run_session(env, &job) {
                    Ok(outcome) => {
                        write_outcome(output, &outcome).unwrap_or_else(|error| {
                            eprintln!("smelt-driver worker: report write failed: {error}");
                        });
                        // The report's binary tail (encoded read-list bytes) has
                        // no trailing newline: stdout's line buffering would
                        // hold it forever. The framing requires the flush.
                        let _ = output.flush();
                        // A reported fallback ends this worker (§2.3.2: the
                        // failed attempt recovers like any dead session); the
                        // coordinator retires the slot and re-invokes.
                        if matches!(outcome, Outcome::Fallback(..)) {
                            return 1;
                        }
                    }
                    Err(message) => {
                        let _ = write_outcome(output, &Outcome::Err(message.clone()));
                        let _ = output.flush();
                        eprintln!("smelt-driver worker: session failed: {message}");
                        return 1;
                    }
                }
            }
        }
    }
}

/// Open the shared CAS arena and materialize the job's source table into
/// the session's VFS. The coordinator grows the shared mapping while
/// sessions run — every metadata commit appends a segment and flips the
/// two-slot head — and a fixed-length mapping whose head already points
/// past it reads torn: the head's bytes are page-cache coherent, so two
/// flips after the map leave both slots naming segments beyond the
/// window, at open or at the table's first gets. One bounded retry remaps
/// the grown file and re-runs the table; a store that stays torn past the
/// retries is reported honestly — recovery returns committed values or
/// absence, never wrong bytes (§3.6 invariant 5).
///
/// # Errors
///
/// Returns a diagnostic when the store stays torn past the retries, the
/// arena fails to open otherwise, or the session VFS fails to materialize.
fn materialize_session_vfs(
    arena: &std::path::Path,
    table: &BTreeMap<PathBuf, Key>,
) -> Result<RamVfs, String> {
    const RETRIES: usize = 4;
    let mut torn = 0;
    loop {
        let store = match smelt_cas::MappedStore::open(arena) {
            Ok(store) => store,
            Err(smelt_cas::Error::Torn) if torn < RETRIES => {
                torn += 1;
                std::thread::sleep(std::time::Duration::from_millis(
                    20 * u64::try_from(torn).unwrap_or(1),
                ));
                continue;
            }
            Err(error) => {
                return Err(format!("the shared CAS arena failed to open: {error}"));
            }
        };
        match materialize(&store, table) {
            Ok(vfs) => return Ok(vfs),
            Err(smelt_cas::Error::Torn) if torn < RETRIES => {
                torn += 1;
                std::thread::sleep(std::time::Duration::from_millis(
                    20 * u64::try_from(torn).unwrap_or(1),
                ));
            }
            Err(error) => {
                return Err(format!("the session VFS failed to materialize: {error}"));
            }
        }
    }
}

/// One compile session: materialize the VFS, drive `compiler_entrypoint`
/// once, collect the declared outputs. When the job carries a plugin path
/// (§2.4.1), the session loads the backend under `-Zcodegen-backend`; a
/// failed attempt is a fallback only when the plugin recorded its reason
/// (§2.4.5, INV-01), otherwise it is a plain failure.
///
/// Incremental is on by default (§2.3.5, W09): the session compiles with
/// `-Cincremental=<the coordinator's per-root RAM directory>` (D-07), so
/// a warm session re-opens the dep-graph its predecessor saved and the
/// red-green decision runs over real inputs. The directory is created
/// when missing and outlives the session — "dropped after the session"
/// would leave the next session nothing to load.
///
/// The store is subdivided per config kind (`stock/`, `plugin/`): rustc's
/// session directory holds ONE dep-graph per crate, and a session with a
/// different compile config (the `-Zcodegen-backend` attempt against the
/// stock re-invocation) refuses to load its predecessor's graph and
/// overwrites it — measured: a stock warm session after a foreign-config
/// session recomputes codegen (the cached object's mtime moves). Same-kind
/// sessions sharing one store re-open it cleanly, so the subdivision is
/// what makes the engine's warm path warm while the §2.4.5 probe thrashes
/// only its own corner.
fn run_session(env: &WorkerEnv, job: &Job) -> Result<Outcome, String> {
    // The session's RAM arena: materialized out of the shared mapping, the
    // only CAS edge this compile reads. The store drops after
    // materialization — the mapping's write side belongs to the
    // coordinator alone, and the session holds only its own RAM arena.
    // The cost is one of the per-cycle breakdown's worker-side rows
    // (§5 W45): the phase rides the wire in the session's report, and the
    // probe's per-cycle row renders it.
    let materialize_started = std::time::Instant::now();
    let vfs = materialize_session_vfs(&env.arena, &job.sources)?;
    let vfs_materialize_us = smelt_cas::stats::elapsed_us(materialize_started.elapsed());

    // §2.3.5 (W09): the session's incremental store — the coordinator's
    // per-root RAM directory, subdivided per config kind so the stock
    // engine's dep-graph never thrashes against a backend attempt's.
    let incremental = if job.plugin.is_some() {
        env.incremental.join("plugin")
    } else {
        env.incremental.join("stock")
    };
    if let Err(error) = std::fs::create_dir_all(&incremental) {
        return Err(format!(
            "the incremental directory {} failed to create: {error}",
            incremental.display()
        ));
    }
    let mut args = Vec::with_capacity(job.args.len() + 2);
    args.push("rustc".to_owned());
    args.extend(job.args.iter().cloned());
    // The plugin attempt (§2.4.1): the backend dlopens, runs the front-end
    // through it, and records its verdict.
    if let Some(plugin) = &job.plugin {
        args.push(format!("-Zcodegen-backend={plugin}"));
    }
    // W47: a job that declines the incremental store compiles one-shot —
    // the session path would embed into rlib metadata bytes (a dep-closure
    // rlib must stay checkout-free; a dylib never embeds it).
    if job.incremental {
        args.push(format!("-Cincremental={}", incremental.display()));
    }

    let mut callbacks = SessionCallbacks { vfs: vfs.clone() };
    // The session wall (§5 W45's second worker-side row): the whole
    // `compiler_entrypoint` call — the front-end, the incremental
    // dep-graph load, and the backend work the session drove — timed
    // exactly as the session spans it.
    let session_started = std::time::Instant::now();
    // W50 NOUN A: the session clock opens here, so every backend-side
    // row (the front-end span the backend observed, the save, the
    // publish) measures against this session's start. The rows drain
    // into the report's timings below — the per-cycle breakdown renders
    // them beside the W49 BEFORE row.
    smelt_cas::session_clock::session_start();
    // The compiler writes its diagnostics to the process's stderr, and a
    // daemon-served worker's stderr (W108) is the daemon's, not the
    // caller's: capture the session's stderr so the diagnostics ride the
    // outcome message and reach whoever asked for the build.
    let (ran, diagnostics) = capture_stderr(|| {
        catch_fatal_errors(|| {
            rustc_driver_impl::compiler_entrypoint(&args, &mut callbacks);
        })
    });
    let session_wall_us = smelt_cas::stats::elapsed_us(session_started.elapsed());
    let mut timings = vec![
        ("vfs_materialize".to_owned(), vfs_materialize_us),
        ("session_wall".to_owned(), session_wall_us),
    ];
    for (name, us) in smelt_cas::session_clock::drain() {
        timings.push((name, us));
    }
    if !diagnostics.trim().is_empty() {
        eprint!("{diagnostics}");
    }
    let fatal = ran.as_ref().err().map(|fatal| {
        if diagnostics.trim().is_empty() {
            format!("the compile session ended in a fatal error: {fatal}")
        } else {
            format!(
                "the compile session ended in a fatal error: {fatal}\n{}",
                diagnostics.trim_end()
            )
        }
    });

    let outputs: Vec<PathBuf> = job
        .outputs
        .iter()
        .filter(|path| path.is_file())
        .cloned()
        .collect();
    if fatal.is_none() && outputs.len() == job.outputs.len() {
        // The session's VFS read-list rides back to the coordinator, which
        // folds it into the unit's recorded reads (§1.4 build step 6).
        return Ok(Outcome::Ok(Report {
            outputs,
            reads: vfs.read_list(),
            timings,
        }));
    }

    // The attempt failed. §2.4.5: it is a fallback only when the plugin
    // recorded its reason; an unrecorded failure is never honored (INV-01).
    if job.plugin.is_some()
        && let Some(crate_name) = crate_name(&job.args)
        && fallback_recorded(env, crate_name)
    {
        // v5: the fallback frame carries the session's own timings — the
        // attempt did the work (the incremental load, the typeck, the
        // boundary save) and its wall is evidence like an Ok session's.
        return Ok(Outcome::Fallback(
            format!(
                "`{crate_name}` falls back to stock LLVM: the plugin recorded its reason \
                 (§2.4.5)"
            ),
            timings,
        ));
    }
    if let Some(message) = fatal {
        return Err(message);
    }
    let missing: Vec<String> = job
        .outputs
        .iter()
        .filter(|path| !path.is_file())
        .map(|path| path.display().to_string())
        .collect();
    Err(format!(
        "the compile reported success but did not produce: {}",
        missing.join(", ")
    ))
}

/// The crate name a job compiles, from its `--crate-name` argument.
fn crate_name(args: &[String]) -> Option<&str> {
    args.windows(2)
        .find(|pair| pair[0] == "--crate-name")
        .map(|pair| pair[1].as_str())
}

/// Whether the plugin recorded a fallback reason for `crate_name` in the
/// coordinator-named records store (§2.4.5, INV-01: an unrecorded fallback
/// is refused, never served). A missing store reads as *not recorded*. The
/// store grows while the pool runs — a sibling session's commit appends a
/// segment and flips the two-slot head — so a fixed-length mapping whose
/// head already points past it reads torn exactly like the session arena
/// ([`materialize_session_vfs`]); one bounded retry remaps the grown file
/// before the check reports *not recorded*.
fn fallback_recorded(env: &WorkerEnv, crate_name: &str) -> bool {
    let Some(path) = &env.fallbacks else {
        return false;
    };
    if !path.exists() {
        return false;
    }
    let key = smelt_cas::plugin_fallback_key(crate_name);
    for attempt in 0..=2 {
        match FileStore::open(path).and_then(|store| store.get(&key)) {
            Ok(hit) => return hit.is_some(),
            Err(smelt_cas::Error::Torn) if attempt < 2 => {
                std::thread::sleep(std::time::Duration::from_millis(
                    20 * u64::try_from(attempt + 1).unwrap_or(1),
                ));
            }
            Err(_) => return false,
        }
    }
    false
}

/// Run `session` with the process's stderr redirecting into a pipe: the
/// compiler's diagnostics are written there, and they must come back with
/// the session's answer rather than only reaching this process's terminal.
/// Returns the session's value and the text it wrote.
fn capture_stderr<T>(session: impl FnOnce() -> T) -> (T, String) {
    use std::io::Read as _;
    use std::os::fd::FromRawFd as _;

    let mut fds = [0_i32; 2];
    // SAFETY: `pipe` fills the two descriptors of a fresh pipe.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return (session(), String::new());
    }
    let (read_end, write_end) = (fds[0], fds[1]);
    // Close-on-exec: a process the session forks (the linker, cc, a build
    // script) must never inherit the pipe's write end — it would hold the
    // reader open past the session and the outcome would never come back.
    // SAFETY: `fcntl` on a descriptor this function owns.
    unsafe {
        for fd in [read_end, write_end] {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }
    // SAFETY: `dup` returns a fresh descriptor for stderr, or -1.
    let saved = unsafe { libc::dup(libc::STDERR_FILENO) };
    // SAFETY: `dup2` makes the pipe's write end this process's stderr; the
    // original stays reachable through `saved`.
    if saved < 0 || unsafe { libc::dup2(write_end, libc::STDERR_FILENO) } < 0 {
        // SAFETY: both descriptors belong to the pipe opened above.
        unsafe {
            libc::close(read_end);
            libc::close(write_end);
            if saved >= 0 {
                libc::close(saved);
            }
        }
        return (session(), String::new());
    }
    let reader = std::thread::spawn(move || {
        // SAFETY: `read_end` is the pipe's read half and is owned here.
        let mut pipe = unsafe { std::fs::File::from_raw_fd(read_end) };
        let mut text = String::new();
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        text.push_str(&String::from_utf8_lossy(&bytes));
        text
    });
    let value = session();
    // SAFETY: stderr goes back to its original descriptor; closing the
    // write end lets the reader see EOF.
    unsafe {
        libc::dup2(saved, libc::STDERR_FILENO);
        libc::close(saved);
        libc::close(write_end);
    }
    let text = reader.join().unwrap_or_default();
    (value, text)
}

/// The module's contract self-check: a session environment missing the
/// arena variable is refused, naming the variable.
#[cfg(test)]
mod tests {
    use super::WorkerEnv;

    #[test]
    fn an_unspawned_worker_refuses_to_start() {
        // In a test process the coordinator's env vars are absent unless a
        // test set them; unset them for the duration and expect the named
        // refusal.
        let previous = std::env::var_os("SMELT_DRIVER_ARENA");
        // SAFETY: this test is the only reader of the variable and runs on
        // one thread (edition 2024 marks the env calls unsafe).
        unsafe {
            std::env::remove_var("SMELT_DRIVER_ARENA");
        }
        let outcome = WorkerEnv::from_process_env();
        if let Some(value) = previous {
            // SAFETY: as above; the test thread is the only reader.
            unsafe {
                std::env::set_var("SMELT_DRIVER_ARENA", value);
            }
        }
        let message = outcome.expect_err("an unspawned worker refuses");
        assert!(message.contains("SMELT_DRIVER_ARENA"));
    }
}
