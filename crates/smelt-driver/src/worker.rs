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
//! shared CAS mapping, run the entrypoint once, report, repeat. The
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

use std::io::{BufRead, Write};
use std::path::PathBuf;

use rustc_driver_impl::catch_fatal_errors;
use smelt_cas::{FileStore, Store};

use crate::proto::{Job, Outcome, Report, Request, read_request, write_handshake, write_outcome};
use crate::vfs::{RamVfs, materialize};

/// Where the worker finds the shared CAS mapping and builds its
/// incremental store. The coordinator sets these per spawned process.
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
        Ok(Self {
            arena: PathBuf::from(arena),
            fallbacks: std::env::var_os("SMELT_FALLBACKS").map(PathBuf::from),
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

/// The RAM directory one session's incremental store lives in. §2.3.5:
/// "rustc's red-green dep-graph lives on a memfd (RAM), not disk." A memfd
/// cannot back the *directory* interface rustc's incremental store writes
/// through, so the Linux honest equivalent is a directory on tmpfs — the
/// same RAM residency, no disk byte — created per session and removed on
/// drop; where tmpfs is unavailable (no `/dev/shm`) the session degrades
/// to a plain temp directory.
struct IncrementalRamDir {
    path: PathBuf,
}

impl IncrementalRamDir {
    /// Create this session's incremental directory.
    fn create() -> Self {
        // tmpfs (RAM) where the kernel provides it; a temp dir otherwise.
        let base = if PathBuf::from("/dev/shm").is_dir() {
            PathBuf::from("/dev/shm")
        } else {
            std::env::temp_dir()
        };
        let path = base.join(format!("smelt-incr-{}-{}", std::process::id(), nanos()));
        let _ = std::fs::create_dir_all(&path);
        Self { path }
    }

    /// The `-C incremental=<dir>` argument this session appends (the plan's
    /// `-Zincremental` seam; the flag moved under `-C` on the pinned
    /// nightly).
    fn argument(&self) -> String {
        format!("-Cincremental={}", self.path.display())
    }
}

impl Drop for IncrementalRamDir {
    fn drop(&mut self) {
        // The session's dep-graph never touches disk twice: when the
        // session ends, its RAM directory is gone.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

/// Run the worker loop to EOF: one job per iteration, one session per job.
/// Returns the process exit code (0 drained cleanly; a failed compile
/// reported its [`Outcome::Err`] first, then exits nonzero so the
/// coordinator respawns the process — §2.3.2).
pub fn run_worker(input: &mut impl BufRead, output: &mut impl Write, env: &WorkerEnv) -> i32 {
    // The protocol-version handshake (§2.3.1): one line before the first
    // request, so a version mismatch fails loudly instead of mis-framing.
    if write_handshake(output).is_err() {
        return 1;
    }
    loop {
        // EOF or corrupt framing: the coordinator closed or restarted us.
        // Drain successfully.
        let Ok(request) = read_request(input) else {
            return 0;
        };
        match request {
            Request::Quit => return 0,
            Request::Run(job) => match run_session(env, &job) {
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
                    if matches!(outcome, Outcome::Fallback(_)) {
                        return 1;
                    }
                }
                Err(message) => {
                    let _ = write_outcome(output, &Outcome::Err(message.clone()));
                    let _ = output.flush();
                    eprintln!("smelt-driver worker: session failed: {message}");
                    return 1;
                }
            },
        }
    }
}

/// One compile session: materialize the VFS, drive `compiler_entrypoint`
/// once, collect the declared outputs. When the job carries a plugin path
/// (§2.4.1), the session loads the backend under `-Zcodegen-backend`; a
/// failed attempt is a fallback only when the plugin recorded its reason
/// (§2.4.5, INV-01), otherwise it is a plain failure.
fn run_session(env: &WorkerEnv, job: &Job) -> Result<Outcome, String> {
    let vfs = {
        let store = smelt_cas::MappedStore::open(&env.arena)
            .map_err(|error| format!("the shared CAS arena failed to open: {error}"))?;
        materialize(&store, &job.sources)
            .map_err(|error| format!("the session VFS failed to materialize: {error}"))?
        // The store drops here: the mapping's write side belongs to the
        // coordinator alone, and the session holds only its own RAM arena.
    };

    let incremental = IncrementalRamDir::create();
    let mut args = Vec::with_capacity(job.args.len() + 2);
    args.push("rustc".to_owned());
    args.extend(job.args.iter().cloned());
    // The plugin attempt (§2.4.1): the backend dlopens, runs the front-end
    // through it, and records its verdict.
    if let Some(plugin) = &job.plugin {
        args.push(format!("-Zcodegen-backend={plugin}"));
    }
    // SLICE-1 ISOLATION: incremental disabled while the hang is diagnosed.
    if std::env::var_os("SMELT_DRIVER_INCREMENTAL").is_some() {
        args.push(incremental.argument());
    }

    let mut callbacks = SessionCallbacks { vfs: vfs.clone() };
    let ran = catch_fatal_errors(|| {
        rustc_driver_impl::compiler_entrypoint(&args, &mut callbacks);
    });
    let fatal = ran
        .as_ref()
        .err()
        .map(|fatal| format!("the compile session ended in a fatal error: {fatal}"));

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
        }));
    }

    // The attempt failed. §2.4.5: it is a fallback only when the plugin
    // recorded its reason; an unrecorded failure is never honored (INV-01).
    if job.plugin.is_some()
        && let Some(crate_name) = crate_name(&job.args)
        && fallback_recorded(env, crate_name)
    {
        return Ok(Outcome::Fallback(format!(
            "`{crate_name}` falls back to stock LLVM: the plugin recorded its reason (§2.4.5)"
        )));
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
/// is refused, never served). A missing store reads as *not recorded*.
fn fallback_recorded(env: &WorkerEnv, crate_name: &str) -> bool {
    let Some(path) = &env.fallbacks else {
        return false;
    };
    if !path.exists() {
        return false;
    }
    let Ok(store) = FileStore::open(path) else {
        return false;
    };
    store
        .get(&smelt_cas::plugin_fallback_key(crate_name))
        .is_ok_and(|hit| hit.is_some())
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
