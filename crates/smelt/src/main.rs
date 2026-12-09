//! The `smelt` binary: parse argv, dispatch, exit code. All logic lives in
//! the `smelt` library (`cli`, `du`, `build`, `why`) so the binary stays a
//! thin edge and the acceptance tests can drive the same surface both ways.
//!
//! The `extern crate` block below is load-bearing: every binary that links
//! `smelt_driver` (whose worker drives the rustc private crates) must
//! declare those sysroot dylibs itself, or the link fails with "cannot
//! satisfy dependencies so `std` only shows up once". See
//! `crates/smelt-driver/src/main.rs` for the full note.

#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::ffi::OsString;
use std::fmt::Write as _;

use smelt::build;
use smelt::cli::{self, Command, ParseError};
use smelt::du::DuReport;
use smelt::gc;
use smelt::release;
use smelt::run;
use smelt::test;
use smelt::why;

fn main() {
    // The §1.4 fork-server mode (`smelt fork-server`): the resident
    // server process the `test` command's pool spawns — the `smelt-driver
    // worker` sibling. It is machinery, not one of §2.1's seven commands,
    // so it dispatches on raw argv before the parser sees it.
    if std::env::args().nth(1).as_deref() == Some("fork-server") {
        std::process::exit(smelt::fork_server::serve_process());
    }
    let argv: Vec<OsString> = std::env::args_os().collect();
    std::process::exit(dispatch(&argv));
}

/// The whole coordinator edge: parse → dispatch → exit code. Usage mistakes
/// exit 2, command failures exit 1, success exits 0.
fn dispatch(argv: &[OsString]) -> i32 {
    let command = match cli::parse(argv) {
        Ok(command) => command,
        Err(error) => {
            refuse(&error);
            return 2;
        }
    };
    match &command {
        Command::Help => {
            print!("{}", help());
            0
        }
        Command::Du { dir } => match DuReport::new(dir.clone()) {
            Ok(report) => {
                print!("{}", report.to_text());
                0
            }
            Err(error) => {
                eprintln!("error: {}: {error}", dir.display());
                1
            }
        },
        Command::Build { release: false } => match build::run() {
            Ok(report) => {
                print!("{report}");
                0
            }
            Err(error) => {
                eprintln!("error: {error}");
                1
            }
        },
        Command::Build { release: true } => match release::run() {
            Ok(report) => {
                print!("{report}");
                0
            }
            Err(error) => {
                eprintln!("error: {error}");
                1
            }
        },
        Command::Why { package } => match why::run(package.as_deref()) {
            Ok(report) => {
                print!("{report}");
                0
            }
            Err(error) => {
                eprintln!("error: {error}");
                1
            }
        },
        Command::Run => match run::run() {
            Ok(report) => {
                print!("{report}");
                0
            }
            Err(error) => {
                eprintln!("error: {error}");
                1
            }
        },
        Command::Gc => match gc::run() {
            Ok(report) => {
                print!("{report}");
                0
            }
            // §2.1's exit contract: store corruption is exit 3 — "store
            // corruption detected (never serve wrong bytes, INV-05)".
            Err(error) if error.is_corruption() => {
                eprintln!("error: {error}");
                3
            }
            Err(error) => {
                eprintln!("error: {error}");
                1
            }
        },
        Command::Test => match test::run() {
            Ok(report) => {
                print!("{report}");
                0
            }
            // The same exit contract: a store whose bytes cannot be
            // served honestly is exit 3, any other failure is exit 1.
            Err(error) if error.is_corruption() => {
                eprintln!("error: {error}");
                3
            }
            Err(error) => {
                eprintln!("error: {error}");
                1
            }
        },
        pending => {
            let row = pending.roadmap_row().unwrap_or("a later roadmap row");
            eprintln!(
                "error: `smelt {}` is not implemented yet: it ships with roadmap row {row} (docs/ARCHITECTURE.md §4.2).",
                pending.name()
            );
            1
        }
    }
}

/// Refusals that are usage mistakes also print the command list.
fn refuse(error: &ParseError) {
    eprintln!("error: {error}");
    eprint!("{}", help());
}

/// The command list: the plan's seven §1.1 commands, with the roadmap row
/// that owns each one not yet real.
fn help() -> String {
    let mut text = String::new();
    let _ = writeln!(text, "smelt — SMELT-CORE CLI (docs/ARCHITECTURE.md §1.1)");
    let _ = writeln!(text, "commands: build run test watch why du gc");
    let _ = writeln!(
        text,
        "  du [dir]     walk a directory tree; report logical vs on-disk bytes and dedup savings (real, M1)"
    );
    let _ = writeln!(
        text,
        "  build        build the crate graph through the driver pool (real, M2 slice 1)"
    );
    let _ = writeln!(
        text,
        "  build --release  the release lifecycle: build, export the §2.5.6 release image (real, M4 — §5 W22)"
    );
    let _ = writeln!(
        text,
        "  why [crate]  explain a rerun from recorded reads (real, M2 slice 1)"
    );
    let _ = writeln!(
        text,
        "  run          the §1.4 run lifecycle: build, link the image, execute; hot-reload per save (real, M3 — §5 W20)"
    );
    let _ = writeln!(
        text,
        "  gc           collect the records store from live leases and the answer of record (real, M4 — §5 W24)"
    );
    let _ = writeln!(
        text,
        "  test         select and run tests from CodeId postings through the fork-server (real, M5 — §5 W27)"
    );
    let _ = writeln!(text, "  watch        watcher + speculate-on-save (row M6)");
    text
}
