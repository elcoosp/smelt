//! The `smelt-driver` binary: `worker` mode runs the persistent compile
//! loop over stdin/stdout; `cc-shim` mode is the §3.3 `CC` wrapper the
//! driver injects into a build-script spawn so the `cc`-crate build
//! dependency routes every native compile through the CAS (W33); every
//! other invocation prints the usage. The loops live in the library
//! ([`smelt_driver::worker`], [`smelt_driver::native`]) so the pool's
//! protocol tests, the native acceptance tests, and this process share one
//! implementation.
//!
//! The `extern crate` block below is load-bearing, not decoration: the
//! sysroot ships the rustc private crates as dynamic libraries, and the
//! dedup at link time only resolves them once the *binary* declares them
//! (a lib-only reference leaves the driver's `std` double-counted and the
//! link fails with "cannot satisfy dependencies so `std` only shows up
//! once"). Every binary that links `smelt_driver` — the worker, the `cc`
//! shim, the `smelt` CLI, each integration test — repeats this block.

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::io::{stdin, stdout};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mode = args.next();
    match mode.as_deref() {
        Some("worker") => {
            let env = match smelt_driver::worker::WorkerEnv::from_process_env() {
                Ok(env) => env,
                Err(message) => {
                    eprintln!("{message}");
                    return ExitCode::from(2);
                }
            };
            // `Stdin` is already buffered; its lock is the `BufRead` the loop
            // drives.
            let code = smelt_driver::worker::run_worker(&mut stdin().lock(), &mut stdout(), &env);
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Some("daemon") => {
            // W108: the per-root worker daemon the pool starts on demand
            // (`<driver> daemon <arena> <incremental> <socket> <pool>`).
            // It holds pre-spawned never-used workers and hands one per
            // connection, so the exec cost of a fresh worker is paid
            // once per daemon rather than once per plugin attempt.
            let driver = args.next();
            let arena = args.next();
            let incremental = args.next();
            let socket = args.next();
            let pool = args.next();
            let (Some(driver), Some(arena), Some(incremental), Some(socket), Some(pool)) =
                (driver, arena, incremental, socket, pool)
            else {
                eprintln!(
                    "smelt-driver daemon: usage: <host> daemon <driver> <arena> <incremental> <socket> <pool>"
                );
                return ExitCode::from(2);
            };
            let spec = smelt_engine::daemon::DaemonSpec {
                driver: PathBuf::from(driver),
                arena: PathBuf::from(arena),
                incremental: PathBuf::from(incremental),
                socket: PathBuf::from(socket),
                pool: pool.parse().unwrap_or(smelt_engine::daemon::DAEMON_POOL),
                idle: smelt_engine::daemon::DAEMON_IDLE,
            };
            match smelt_engine::daemon::serve(&spec) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("smelt-driver daemon: {error}");
                    ExitCode::from(1)
                }
            }
        }
        Some("cc-shim") => {
            // §3.3 W33: the `CC` wrapper the driver injects as
            // `CC=<driver> cc-shim <arena> <records> <compiler>`. The
            // build-script spawn's `cc`-crate calls `$CC <args>`, so argv
            // here is `<arena> <records> <compiler> <cc args…>`. The shim
            // routes the argv (a compile-to-object drives the §3.3 cache;
            // queries and probes reach the real cc verbatim), drives
            // `smelt_driver::native::run_shim`, and exits with the real
            // cc's status on a miss or 0 on a hit.
            let arena = args.next();
            let records = args.next();
            let compiler = args.next();
            let cc_args: Vec<String> = args.collect();
            let (Some(arena), Some(records), Some(compiler)) = (arena, records, compiler) else {
                eprintln!(
                    "smelt-driver cc-shim: usage: smelt-driver cc-shim <arena> <records> <compiler> <cc args…>"
                );
                return ExitCode::from(2);
            };
            let arena_path = PathBuf::from(arena);
            let records_path = PathBuf::from(records);
            let root = PathBuf::from(".");
            let exec = smelt_driver::native::ShimExec {
                arena_path: &arena_path,
                records_path: &records_path,
                compiler: compiler.as_str(),
                root: &root,
            };
            match smelt_driver::native::run_shim(&cc_args, &exec) {
                Ok(smelt_driver::native::ShimRun::Native(_)) => ExitCode::SUCCESS,
                Ok(smelt_driver::native::ShimRun::Passthrough(status)) => {
                    ExitCode::from(u8::try_from(status.code().unwrap_or(1)).unwrap_or(1))
                }
                Err(error) => {
                    eprintln!("smelt-driver cc-shim: {error}");
                    ExitCode::from(1)
                }
            }
        }
        _ => {
            eprintln!(
                "smelt-driver — SMELT-CORE's resident compile driver (docs/ARCHITECTURE.md §2.3)"
            );
            eprintln!(
                "usage: smelt-driver worker     # run the persistent worker loop (spawned by the pool)"
            );
            eprintln!(
                "       smelt-driver cc-shim <arena> <records> <compiler> <cc args…>  # the §3.3 CC wrapper (W33)"
            );
            eprintln!("the coordinator side lives in the `smelt` CLI: `smelt build`");
            ExitCode::from(2)
        }
    }
}
