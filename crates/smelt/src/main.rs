//! The `smelt` binary: parse argv, dispatch, exit code. All logic lives in
//! the `smelt` library (`cli`, `du`, `build`, `why`) so the binary stays a
//! thin edge and the acceptance tests can drive the same surface both ways.
//!
//! The binary links no rustc private crate (W105): the coordinator engine
//! (`smelt-engine`) speaks to the worker processes over a pipe, so a
//! `smelt` invocation loads no sysroot dylib at start-up.

use std::ffi::OsString;
use std::fmt;
use std::fmt::Write as _;
use std::path::PathBuf;

use smelt::build;
use smelt::clean;
use smelt::cli::{self, Command, ParseError};
use smelt::doctor;
use smelt::du::DuReport;
use smelt::gc;
use smelt::release;
use smelt::repair;
use smelt::replay;
use smelt::run;
use smelt::stats;
use smelt::test;
use smelt::verify;
use smelt::watch;
use smelt::why;
use smelt::wrap;
use smelt_engine::DriverError;

fn main() {
    // The §1.4 fork-server mode (`smelt fork-server`): the resident
    // server process the `test` command's pool spawns — the `smelt-driver
    // worker` sibling. It is machinery, not one of §2.1's seven commands,
    // so it dispatches on raw argv before the parser sees it.
    if std::env::args().nth(1).as_deref() == Some("fork-server") {
        std::process::exit(smelt::fork_server::serve_process());
    }
    // The W108 worker daemon (`smelt daemon <driver> <arena> <incremental>
    // <socket> <pool>`): the pool starts it on demand. It hosts the
    // pre-spawned worker stack and links no rustc dylib itself, so its own
    // exec is the CLI's ~6 ms rather than the driver's ~21 ms.
    if std::env::args().nth(1).as_deref() == Some("daemon") {
        std::process::exit(serve_daemon());
    }
    // The pool may start the daemon host from inside a build; naming this
    // binary is what keeps that host rustc-free.
    if let Ok(exe) = std::env::current_exe() {
        // SAFETY: this runs first in `main`, before any thread exists, so
        // no other thread can race the environment read.
        unsafe {
            std::env::set_var("SMELT_DAEMON_BINARY", exe);
        }
    }
    let argv: Vec<OsString> = std::env::args_os().collect();
    std::process::exit(dispatch(&argv));
}

/// The `smelt daemon` mode's argv: the driver the workers come from, the
/// arena and incremental directory they take, the socket, the stack size.
fn serve_daemon() -> i32 {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let [driver, arena, incremental, socket, pool] = args.as_slice() else {
        eprintln!(
            "smelt daemon: usage: smelt daemon <driver> <arena> <incremental> <socket> <pool>"
        );
        return 2;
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
        Ok(()) => 0,
        Err(error) => {
            eprintln!("smelt daemon: {error}");
            1
        }
    }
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
        Command::Du { dir, json } => match DuReport::new(dir.clone()) {
            Ok(report) => {
                // §2.1: "--json on du/why/build emits one JSON object";
                // the text answer is the same numbers otherwise.
                print!(
                    "{}",
                    if *json {
                        format!("{}\n", report.to_json())
                    } else {
                        report.to_text()
                    }
                );
                0
            }
            Err(error) => {
                eprintln!("error: {}: {error}", dir.display());
                1
            }
        },
        command @ Command::Build { .. } => dispatch_build(command),
        Command::Why {
            package,
            json: false,
        } => {
            let report = why::run(package.as_deref());
            let corruption = report.as_ref().is_err_and(DriverError::is_corruption);
            exit_for(report, corruption)
        }
        Command::Why {
            package,
            json: true,
        } => {
            let report = why::run_json(package.as_deref());
            let corruption = report.as_ref().is_err_and(DriverError::is_corruption);
            exit_for(report, corruption)
        }
        Command::Stats { json } => {
            print!("{}", stats::run(*json));
            0
        }
        Command::Verify { json } => match verify::run(*json) {
            Ok(answer) => {
                print!("{}", answer.output);
                answer.code
            }
            Err(error) => {
                eprintln!("error: {error}");
                1
            }
        },
        Command::Repair { json } => dispatch_repair(*json),
        Command::Doctor { json } => {
            let answer = doctor::run(*json);
            print!("{}", answer.output);
            answer.code
        }
        Command::Replay { json } => match replay::run(*json) {
            Ok(answer) => {
                print!("{}", answer.output);
                i32::from(answer.diverged)
            }
            Err(error) if error.is_corruption() => {
                eprintln!("error: {error}");
                3
            }
            Err(error) => {
                eprintln!("error: {error}");
                1
            }
        },
        Command::Run => exit_for(run::run(), false),
        Command::Gc { dry_run, json } => dispatch_gc(*dry_run, *json),
        Command::Clean { dry_run, json } => dispatch_clean(*dry_run, *json),
        Command::Version => {
            println!("smelt {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Command::Test { json } => dispatch_test(*json),
        Command::Watch => {
            let report = watch::run();
            let corruption = report.as_ref().is_err_and(smelt::WatchError::is_corruption);
            exit_for(report, corruption)
        }
        Command::Wrap { rustc, args } => wrap::run(rustc, args),
    }
}

/// The `clean` dispatch: the artifact report's rendered answer and exit
/// code (0 when clean, 1 on an I/O failure).
fn dispatch_clean(dry_run: bool, json: bool) -> i32 {
    match clean::run(dry_run, json) {
        Ok(answer) => {
            print!("{}", answer.output);
            answer.code
        }
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

/// The `gc` dispatch: the real collection or its `--dry-run` report,
/// text or one schema'd JSON object; corruption still exits 3.
fn dispatch_gc(dry_run: bool, json: bool) -> i32 {
    let root = match std::env::current_dir() {
        Ok(root) => root,
        Err(error) => {
            eprintln!("error: the working directory is unreadable: {error}");
            return 1;
        }
    };
    let limits = gc::GcLimits::default();
    let report = if dry_run {
        gc::dry_run_with(&root, limits)
    } else {
        gc::run_with(&root, limits)
    };
    match report {
        Ok(report) => {
            if json {
                println!("{}", smelt::json::gc_object(&root, &report, dry_run));
            } else {
                print!("{}", report.render(&root));
            }
            0
        }
        Err(error) => {
            eprintln!("error: {error}");
            if error.is_corruption() { 3 } else { 1 }
        }
    }
}

/// The `repair` dispatch: the store repair's rendered answer and exit code.
fn dispatch_repair(json: bool) -> i32 {
    match repair::run(json) {
        Ok(answer) => {
            print!("{}", answer.output);
            answer.code
        }
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

/// The `build` dispatch: the dev lifecycle in its four flag shapes (the
/// plugin default and the W37 `--no-plugin` escape, text and JSON) and the
/// release lifecycle (whose §2.5.6 export requires the plugin's ingot
/// emit — the parser refuses the `--release --no-plugin` combination).
/// `smelt test` (text) and `smelt test --json` (one schema'd object): the
/// same lifecycle, the answer's exit contract shared.
fn dispatch_test(json: bool) -> i32 {
    let report = if json { test::run_json() } else { test::run() };
    let corruption = report.as_ref().is_err_and(smelt::TestError::is_corruption);
    exit_for(report, corruption)
}

fn dispatch_build(command: &Command) -> i32 {
    let Command::Build {
        release,
        json,
        no_plugin,
        timings,
    } = command
    else {
        return 1;
    };
    if let Some(target) = timings {
        let timings = target.path();
        let report = build::run_timings(*no_plugin, *json, &timings);
        let corruption = report.as_ref().is_err_and(DriverError::is_corruption);
        return exit_for(report, corruption);
    }
    let report = match (release, json, no_plugin) {
        (false, false, false) => build::run(),
        (false, false, true) => build::run_no_plugin(),
        (false, true, false) => build::run_json(),
        (false, true, true) => build::run_json_no_plugin(),
        (true, false, _) => return exit_for(release::run(), false),
        (true, true, _) => return exit_for(release::run_json(), false),
    };
    let corruption = report.as_ref().is_err_and(DriverError::is_corruption);
    exit_for(report, corruption)
}

/// The §2.1 exit contract every report-printing command answers under:
/// success prints the report and exits 0; store corruption ("never serve
/// wrong bytes", INV-05) exits 3; any other failure exits 1.
fn exit_for<E: fmt::Display>(report: Result<String, E>, corruption: bool) -> i32 {
    match report {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err(error) if corruption => {
            eprintln!("error: {error}");
            3
        }
        Err(error) => {
            eprintln!("error: {error}");
            1
        }
    }
}

/// Refusals that are usage mistakes also print the command list.
fn refuse(error: &ParseError) {
    eprintln!("error: {error}");
    eprint!("{}", help());
}

/// The command list: the plan's seven §1.1 commands; each line names the
/// roadmap row that owns the command, and every command is real.
fn help() -> String {
    let mut text = String::new();
    let _ = writeln!(text, "smelt — SMELT-CORE CLI (docs/ARCHITECTURE.md §1.1)");
    let _ = writeln!(
        text,
        "commands: build run test watch why replay du gc clean wrap stats verify repair doctor"
    );
    let _ = writeln!(
        text,
        "  --json (du, why, build, test, replay, stats, gc, clean, verify, repair, doctor)  one schema'd JSON object instead of the text report (schema/cli.v1.json, §2.1)"
    );
    let _ = writeln!(
        text,
        "  du [dir]     walk a directory tree; report logical vs on-disk bytes and dedup savings (real, M1)"
    );
    let _ = writeln!(
        text,
        "  build        build the crate graph through the driver pool (real, M2 slice 1; W37: bin targets compile through the stock path, the plugin is attempted by default, --no-plugin escapes)"
    );
    let _ = writeln!(
        text,
        "  build --release  the release lifecycle: build, export the §2.5.6 release image (real, M4 — §5 W22)"
    );
    let _ = writeln!(
        text,
        "  build --timings [FILE]  write a self-contained HTML timing report (total wall, one bar per unit, one bar per phase row) to FILE, or smelt-timings.html; the normal answer is unchanged (real, W92)"
    );
    let _ = writeln!(
        text,
        "  why [crate]  explain a rerun from recorded reads (real, M2 slice 1)"
    );
    let _ = writeln!(
        text,
        "  replay       re-run a recorded build from the recorded reads and print a replay receipt: per-unit matched/diverged/skipped; exits non-zero on divergence (real, W63)"
    );
    let _ = writeln!(
        text,
        "  run          the §1.4 run lifecycle: build, execute — a bin workspace spawns the real binary cold (observed stdout + exit status); an image workspace links the ingots and hot-reloads per save (real, M3 — §5 W20; W37 adds the bin cold path)"
    );
    let _ = writeln!(
        text,
        "  stats        cumulative usage report over the checkout's smelt artifacts: wrap cache, records store, latest build report (real, W69)"
    );
    let _ = writeln!(
        text,
        "  gc [--dry-run] collect the records store from live leases and the answer of record; --dry-run reports what gc would reap without reaping (real, M4 — §5 W24; W86 adds --dry-run)"
    );
    let _ = writeln!(
        text,
        "  clean [--dry-run] remove this checkout's own smelt artifacts under target/: the records store arena, the wrap cache, and per-crate incremental session directories; --dry-run reports path, file count and bytes, removing nothing (real, W86)"
    );
    let _ = writeln!(
        text,
        "  test         select and run tests from CodeId postings through the fork-server (real, M5 — §5 W27)"
    );
    let _ = writeln!(
        text,
        "  watch        the §1.4 watch lifecycle: speculate-on-save on an idle worker, warm hand-off, cancel (real, M6 — §5 W30)"
    );
    let _ = writeln!(
        text,
        "  wrap <rustc> <rustc-args...>  RUSTC_WRAPPER cache mode: run the real rustc and replay cached outputs/stdout/stderr on a content-addressed hit under target/smelt/wrap-cas (real, W61)"
    );
    let _ = writeln!(
        text,
        "  verify       walk the records store arena read-only and report integrity findings; exits 3 on findings, 0 when clean or absent (real, W75)"
    );
    let _ = writeln!(
        text,
        "  repair       trim a torn tail and reset corrupt head slots in the records store arena, reporting any remaining findings; exits 3 on remaining findings, 0 when repaired, clean or absent (real, W80)"
    );
    let _ = writeln!(
        text,
        "  doctor       read-only environment readiness report: pinned toolchain, rustc-dev, codegen plugin, records store and wrap cache (real, W75)"
    );
    text
}
