//! The `smelt-driver` binary: `worker` mode runs the persistent compile
//! loop over stdin/stdout; every other invocation prints the usage. The
//! loop lives in the library ([`smelt_driver::worker`]) so the pool's
//! protocol tests and this process share one implementation.
//!
//! The `extern crate` block below is load-bearing, not decoration: the
//! sysroot ships the rustc private crates as dynamic libraries, and the
//! dedup at link time only resolves them once the *binary* declares them
//! (a lib-only reference leaves the driver's `std` double-counted and the
//! link fails with "cannot satisfy dependencies so `std` only shows up
//! once"). Every binary that links `smelt_driver` — the worker, the `smelt`
//! CLI, each integration test — repeats this block.

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::io::{BufReader, stdin, stdout};

fn main() {
    let mode = std::env::args().nth(1);
    match mode.as_deref() {
        Some("worker") => {
            let env = match smelt_driver::worker::WorkerEnv::from_process_env() {
                Ok(env) => env,
                Err(message) => {
                    eprintln!("{message}");
                    std::process::exit(2);
                }
            };
            let code =
                smelt_driver::worker::run_worker(&mut BufReader::new(stdin()), &mut stdout(), &env);
            std::process::exit(code);
        }
        _ => {
            eprintln!(
                "smelt-driver — SMELT-CORE's resident compile driver (docs/ARCHITECTURE.md §2.3)"
            );
            eprintln!(
                "usage: smelt-driver worker    # run the persistent worker loop (spawned by the pool)"
            );
            eprintln!("the coordinator side lives in the `smelt` CLI: `smelt build`");
            std::process::exit(2);
        }
    }
}
