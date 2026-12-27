//! The coordinator↔worker protocol: length-framed records over the worker's
//! stdin and stdout.
//!
//! §2.3.1 of `docs/ARCHITECTURE.md`:
//!
//! > "**Fix: `Command::spawn` × N once at startup; each worker loops one
//! >  compile at a time.**" (v1.0's `run_compiler(args, &mut callbacks)`
//! >  spelling names the same seam; the pinned nightly's driving form is
//! >  `rustc_driver_impl::compiler_entrypoint(args, callbacks)`.)
//!
//! Each spawned worker is a `smelt-driver worker` process; this module is the
//! one language both sides of that pipe speak. The wire is deliberately
//! dependency-free and self-describing: a request is `run` (a compile job)
//! or `quit`; a reply is `ok` (outputs + the session's recorded read-list)
//! or `err` (a diagnostic message). Every count and byte string is framed by
//! a decimal length line, so no argument, path, or digest can bleed across
//! the framing. Paths on the wire are UTF-8 (rustc's argv is `String`s by
//! the same rule); keys are the 32 raw [`Key`] bytes.

use std::collections::BTreeMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use smelt_cas::{Key, ReadList};

/// The wire version the two sides handshake before the first request
/// (§2.3.1: "The protocol is dependency-free and versioned by a
/// `proto_version` handshake byte; bump it on any framing change"). v2
/// added the per-job plugin path and the `fallback` reply (§2.4.5, W11).
/// v3 adds the per-job environment map (§3.2 W32: a reader crate whose
/// `build.rs` wrote `$OUT_DIR/gen.rs` compiles with `OUT_DIR` set to the
/// canonical VFS path the generated file is served from). v4 adds the
/// `ok` reply's per-session phase timings (§5 W45: the per-cycle warm
/// breakdown's worker-side rows — `vfs_materialize`, `session_wall`). v5
/// adds the per-job incremental flag (W47: a dep-closure rlib job rides no
/// incremental store — the session path would embed into the rlib's
/// metadata bytes and break the checkout-free artifact identity).
pub const PROTO_VERSION: u32 = 5;

/// One compile job the coordinator hands a worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    /// The rustc argv, without `argv[0]`: the worker drives
    /// `compiler_entrypoint` with `["rustc", …these…]`.
    pub args: Vec<String>,
    /// The unit's source table: every path the front-end may open, with the
    /// content key its bytes live under in the shared CAS mapping. The
    /// worker materializes exactly these records into its session's RAM
    /// arena — no source file is read from disk (§2.3.3).
    pub sources: BTreeMap<PathBuf, Key>,
    /// The paths a successful compile must produce. The worker reports the
    /// subset that exists; a successful run missing one is an error.
    pub outputs: Vec<PathBuf>,
    /// The `-Zcodegen-backend` dylib to attempt this unit with, when the
    /// coordinator wants the plugin tried (§2.4.1). `None` is the
    /// stock-LLVM path (§2.4.5's re-invocation target).
    pub plugin: Option<String>,
    /// The per-job environment the session applies before it drives
    /// `compiler_entrypoint` (§3.2 W32): a reader crate whose `build.rs`
    /// wrote `$OUT_DIR/gen.rs` compiles with `OUT_DIR` set to the canonical
    /// VFS path the generated file is served from, so `env!("OUT_DIR")` and
    /// `include!(concat!(env!("OUT_DIR"), …))` resolve through the CAS
    /// arena, not the disk. Empty for units without a build script.
    pub env: BTreeMap<String, String>,
    /// Whether the session rides the per-root RAM incremental store (§2.3.5,
    /// D-07) — every lib/FE session does. W47: a dep-closure rlib job does
    /// NOT: its reuse mechanism is the input-keyed ledger, and the
    /// incremental session path embeds into rlib metadata bytes, which would
    /// break the checkout-free artifact identity the W37/W41 precedent
    /// keeps (a macro dylib never embeds it; an rlib does).
    pub incremental: bool,
}

/// What a worker reports after one job.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// The compile ran: the outputs that exist on disk, and the read-list
    /// the session's VFS recorded (§3.6 invariant 1: a value is valid by
    /// its key _or_ its read-list).
    Ok(Report),
    /// The compile failed; the message carries the worker's summary. The
    /// worker exits after reporting so the coordinator can respawn it
    /// (§2.3.2 crash recovery treats a dead worker the same way).
    Err(String),
    /// The plugin attempt failed but recorded its reason (§2.4.5): the
    /// coordinator re-invokes the unit without `-Zcodegen-backend`. The
    /// message carries the recorded reason's summary. v5: the frame also
    /// carries the timings the session recorded (`vfs_materialize`,
    /// `session_wall`) — a fallback's session did the work (the
    /// incremental load, the typeck, the boundary save) and its wall is
    /// evidence like an Ok session's; dropping it would leave the FE
    /// attempt's row empty exactly where the covered path's recorded
    /// fallback rides every cycle.
    Fallback(String, Vec<(String, u64)>),
}

/// The payload of an [`Outcome::Ok`].
#[derive(Clone, Debug)]
pub struct Report {
    /// The declared outputs that exist after the run, in job order.
    pub outputs: Vec<PathBuf>,
    /// The source reads the session's VFS recorded, encoded.
    pub reads: ReadList,
    /// The session's own phase timings (§5 W45's per-cycle breakdown):
    /// `("vfs_materialize", µs)` — the session's RAM arena materialized
    /// out of the shared mapping (the mapping open + the table serve) —
    /// and `("session_wall", µs)` — the `compiler_entrypoint` call the
    /// session drove. The coordinator aggregates them into the build
    /// report's phase rows, and the probe's per-cycle row renders them.
    /// The names are the INV-12 breakdown row's keys; a session that
    /// recorded nothing rides an empty list.
    pub timings: Vec<(String, u64)>,
}

/// One request from coordinator to worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Run one compile job.
    Run(Job),
    /// Drain and exit successfully.
    Quit,
}

/// Write one request. The worker reads it with [`read_request`].
///
/// # Errors
///
/// Returns the underlying `io` error when the pipe rejects a write.
pub fn write_request(pipe: &mut impl Write, request: &Request) -> std::io::Result<()> {
    match request {
        Request::Quit => pipe.write_all(b"quit\n"),
        Request::Run(job) => {
            pipe.write_all(b"run\n")?;
            write_strings(pipe, &job.args)?;
            pipe.write_all(&job.sources.len().to_string().into_bytes())?;
            pipe.write_all(b"\n")?;
            for (path, key) in &job.sources {
                write_string(pipe, &path.to_string_lossy())?;
                pipe.write_all(key.as_bytes())?;
            }
            write_strings(
                pipe,
                &job.outputs
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
            )?;
            match &job.plugin {
                Some(path) => {
                    pipe.write_all(b"1\n")?;
                    write_string(pipe, path)?;
                }
                None => pipe.write_all(b"0\n")?,
            }
            // v3: the per-job environment (§3.2 W32). `OUT_DIR` and the
            // other names a build script's reader compile needs ride the
            // wire in declaration order, so the worker sets them before the
            // session and rustc's `env!`/`include!` resolve through the CAS.
            write_string_len(pipe, job.env.len())?;
            for (name, value) in &job.env {
                write_string(pipe, name)?;
                write_string(pipe, value)?;
            }
            // v5: the per-job incremental flag (W47).
            write_string_len(pipe, usize::from(job.incremental))?;
            Ok(())
        }
    }
}

/// Write the protocol-version handshake the worker sends on connect
/// (§2.3.1). The coordinator verifies it with [`read_handshake`] before
/// its first request.
///
/// # Errors
///
/// Returns the underlying `io` error when the pipe rejects a write.
pub fn write_handshake(pipe: &mut impl Write) -> std::io::Result<()> {
    writeln!(pipe, "version {PROTO_VERSION}")
}

/// Read and verify the protocol-version handshake the worker sends on
/// connect. A mismatched version is a framing error: the two sides would
/// disagree about every later field.
///
/// # Errors
///
/// Returns an `InvalidData` error on a wrong or unreadable version.
pub fn read_handshake(pipe: &mut impl BufRead) -> std::io::Result<()> {
    let line = read_command_line(pipe)?;
    let expected = format!("version {PROTO_VERSION}");
    if line != expected {
        return Err(bad(&format!(
            "the worker speaks `{line}`, this coordinator speaks `{expected}`"
        )));
    }
    Ok(())
}

/// Read one request. [`read_request`] is the worker's side of [`write_request`].
///
/// # Errors
///
/// Returns the underlying `io` error, or an `InvalidData` error when the
/// framing is corrupt (a bad length, a short read, an unknown command).
pub fn read_request(pipe: &mut impl BufRead) -> std::io::Result<Request> {
    let line = read_command_line(pipe)?;
    match line.as_str() {
        "quit" => Ok(Request::Quit),
        "run" => {
            let args = read_strings(pipe)?;
            let count = read_count(pipe)?;
            let mut sources = BTreeMap::new();
            for _ in 0..count {
                let path = PathBuf::from(read_string(pipe)?);
                let mut key = [0_u8; 32];
                pipe.read_exact(&mut key)?;
                sources.insert(path, Key::from_bytes(key));
            }
            let outputs = read_strings(pipe)?.into_iter().map(PathBuf::from).collect();
            let plugin = if read_count(pipe)? == 1 {
                Some(read_string(pipe)?)
            } else {
                None
            };
            // v3: the per-job environment (§3.2 W32).
            let env_count = read_count(pipe)?;
            let mut env = BTreeMap::new();
            for _ in 0..env_count {
                let name = read_string(pipe)?;
                let value = read_string(pipe)?;
                env.insert(name, value);
            }
            // v5: the per-job incremental flag (W47).
            let incremental = read_count(pipe)? == 1;
            Ok(Request::Run(Job {
                args,
                sources,
                outputs,
                plugin,
                env,
                incremental,
            }))
        }
        other => Err(bad(&format!("unknown request `{other}`"))),
    }
}

/// Write one outcome. [`read_outcome`] is the coordinator's side. The
/// caller must flush afterwards: the encoded read-list is binary, so a
/// line-buffered stdout would otherwise hold its tail indefinitely.
///
/// # Errors
///
/// Returns the underlying `io` error when the pipe rejects a write.
pub fn write_outcome(pipe: &mut impl Write, outcome: &Outcome) -> std::io::Result<()> {
    match outcome {
        Outcome::Err(message) => {
            pipe.write_all(b"err\n")?;
            write_string(pipe, message)
        }
        Outcome::Fallback(reason, timings) => {
            pipe.write_all(b"fallback\n")?;
            write_string(pipe, reason)?;
            // v5: the session's phase timings, framed exactly like the Ok
            // frame's (a decimal count line, then one length-framed name
            // and a decimal µs line per entry).
            pipe.write_all(format!("{}\n", timings.len()).as_bytes())?;
            for (name, us) in timings {
                write_string(pipe, name)?;
                pipe.write_all(format!("{us}\n").as_bytes())?;
            }
            Ok(())
        }
        Outcome::Ok(report) => {
            pipe.write_all(b"ok\n")?;
            write_strings(
                pipe,
                &report
                    .outputs
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect::<Vec<_>>(),
            )?;
            let reads = report.reads.encode();
            write_string_len(pipe, reads.len())?;
            pipe.write_all(&reads)?;
            // v4: the session's phase timings, framed like every other
            // count: a decimal length line, then one length-framed name
            // and a decimal µs line per entry.
            pipe.write_all(format!("{}\n", report.timings.len()).as_bytes())?;
            for (name, us) in &report.timings {
                write_string(pipe, name)?;
                pipe.write_all(format!("{us}\n").as_bytes())?;
            }
            Ok(())
        }
    }
}

/// Read one outcome. The coordinator's side of [`write_outcome`].
///
/// # Errors
///
/// Returns the underlying `io` error, or an `InvalidData` error when the
/// framing is corrupt.
pub fn read_outcome(pipe: &mut impl BufRead) -> std::io::Result<Outcome> {
    let line = read_command_line(pipe)?;
    match line.as_str() {
        "err" => Ok(Outcome::Err(read_string(pipe)?)),
        "fallback" => {
            let reason = read_string(pipe)?;
            // v5: the session's phase timings, framed like the Ok frame's.
            let timings = read_timings(pipe)?;
            Ok(Outcome::Fallback(reason, timings))
        }
        "ok" => {
            let outputs = read_strings(pipe)?.into_iter().map(PathBuf::from).collect();
            let len = read_count(pipe)?;
            let mut reads = vec![0_u8; len];
            pipe.read_exact(&mut reads)?;
            let reads = ReadList::decode(&reads)
                .map_err(|error| bad(&format!("worker read-list failed to decode: {error}")))?;
            // v4: the session's phase timings (zero or more entries).
            let timings = read_timings(pipe)?;
            Ok(Outcome::Ok(Report {
                outputs,
                reads,
                timings,
            }))
        }
        other => Err(bad(&format!("unknown outcome `{other}`"))),
    }
}

fn bad(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message.to_owned())
}

/// One command line: `run`/`quit` (coordinator→worker) or `ok`/`err`
/// (worker→coordinator).
fn read_command_line(pipe: &mut impl BufRead) -> std::io::Result<String> {
    let mut line = String::new();
    if pipe.read_line(&mut line)? == 0 {
        return Err(bad("the peer closed the pipe mid-message"));
    }
    Ok(line.trim_end_matches(['\n', '\r']).to_owned())
}

/// Read the count-framed timings section both the Ok and the fallback
/// frames carry (v4's Ok shape; v5 extends it to the fallback frame).
///
/// # Errors
///
/// Returns the underlying `io` error, or an `InvalidData` error when a
/// count or framing line is corrupt.
fn read_timings(pipe: &mut impl BufRead) -> std::io::Result<Vec<(String, u64)>> {
    let count = read_count(pipe)?;
    let mut timings = Vec::with_capacity(count);
    for _ in 0..count {
        let name = read_string(pipe)?;
        let us = read_count(pipe)?;
        let us = u64::try_from(us).map_err(|_| bad("the session timing overflows u64"))?;
        timings.push((name, us));
    }
    Ok(timings)
}

fn read_count(pipe: &mut impl BufRead) -> std::io::Result<usize> {
    let mut line = String::new();
    let read = pipe.read_line(&mut line)?;
    if read == 0 {
        return Err(bad("the peer closed the pipe mid-message"));
    }
    line.trim_end_matches(['\n', '\r'])
        .parse::<usize>()
        .map_err(|_| bad("expected a count line"))
}

fn write_string_len(pipe: &mut impl Write, len: usize) -> std::io::Result<()> {
    pipe.write_all(&len.to_string().into_bytes())?;
    pipe.write_all(b"\n")
}

fn write_string(pipe: &mut impl Write, value: &str) -> std::io::Result<()> {
    write_string_len(pipe, value.len())?;
    pipe.write_all(value.as_bytes())
}

fn write_strings(pipe: &mut impl Write, values: &[String]) -> std::io::Result<()> {
    write_string_len(pipe, values.len())?;
    for value in values {
        write_string(pipe, value)?;
    }
    Ok(())
}

fn read_string(pipe: &mut impl BufRead) -> std::io::Result<String> {
    let len = read_count(pipe)?;
    let mut bytes = vec![0_u8; len];
    pipe.read_exact(&mut bytes)?;
    String::from_utf8(bytes).map_err(|_| bad("a framed string was not UTF-8"))
}

fn read_strings(pipe: &mut impl BufRead) -> std::io::Result<Vec<String>> {
    let count = read_count(pipe)?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(read_string(pipe)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{
        Job, Outcome, Report, Request, read_handshake, read_outcome, read_request, write_handshake,
        write_outcome, write_request,
    };
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::path::PathBuf;

    use smelt_cas::{Key, ReadList};

    fn roundtrip_request(request: &Request) -> Request {
        let mut wire = Vec::new();
        write_request(&mut wire, request).unwrap();
        read_request(&mut Cursor::new(wire)).unwrap()
    }

    fn roundtrip_outcome(outcome: &Outcome) -> Outcome {
        let mut wire = Vec::new();
        write_outcome(&mut wire, outcome).unwrap();
        read_outcome(&mut Cursor::new(wire)).unwrap()
    }

    #[test]
    fn quit_roundtrips() {
        assert_eq!(roundtrip_request(&Request::Quit), Request::Quit);
    }

    #[test]
    fn a_job_survives_the_pipe_byte_for_byte() {
        let mut sources = BTreeMap::new();
        sources.insert(
            PathBuf::from("liba/src/lib.rs"),
            Key::of(b"pub fn anchor() -> i32 { 17 }"),
        );
        // An arg and a path containing spaces and newlines: framing must
        // carry them verbatim. v3 also carries an env entry whose value has
        // a newline, so the per-job environment survives the pipe too.
        let mut env = BTreeMap::new();
        env.insert(
            "OUT_DIR".to_owned(),
            "/smelt/out/liba\nwith a newline".to_owned(),
        );
        let job = Job {
            args: vec![
                "--crate-name".to_owned(),
                "liba with spaces\nand a newline".to_owned(),
            ],
            sources,
            outputs: vec![PathBuf::from("target/smelt/out/libliba.rlib")],
            plugin: Some("libsmelt_codegen.so".to_owned()),
            env,
            incremental: true,
        };
        assert_eq!(
            roundtrip_request(&Request::Run(job.clone())),
            Request::Run(job.clone())
        );
        // A job without the plugin attempt carries the absence verbatim.
        let mut plain = job.clone();
        plain.plugin = None;
        assert_eq!(
            roundtrip_request(&Request::Run(plain.clone())),
            Request::Run(plain)
        );
        // A job with an empty env roundtrips the empty map.
        let mut no_env = job.clone();
        no_env.env = BTreeMap::new();
        assert_eq!(
            roundtrip_request(&Request::Run(no_env.clone())),
            Request::Run(no_env)
        );
    }

    #[test]
    fn the_handshake_agrees_and_rejects_a_mismatch() {
        let mut wire = Vec::new();
        write_handshake(&mut wire).unwrap();
        assert!(read_handshake(&mut Cursor::new(wire.clone())).is_ok());
        // v2 is the prior framing: a v2 worker's handshake is refused by a
        // v3 coordinator (the env map would mis-frame otherwise).
        let mut wrong = Vec::new();
        wrong.extend_from_slice(b"version 2\n");
        assert!(read_handshake(&mut Cursor::new(wrong)).is_err());
    }

    #[test]
    fn an_ok_outcome_carries_outputs_and_reads() {
        let mut reads = ReadList::new();
        reads.push(smelt_cas::Group::Source, Key::of(b"source bytes"));
        let outcome = Outcome::Ok(Report {
            outputs: vec![PathBuf::from("out/liblibb.rlib")],
            reads: reads.clone(),
            timings: vec![
                ("vfs_materialize".to_owned(), 12),
                ("session_wall".to_owned(), 34),
            ],
        });
        let round = roundtrip_outcome(&outcome);
        match round {
            Outcome::Ok(report) => {
                assert_eq!(report.outputs, vec![PathBuf::from("out/liblibb.rlib")]);
                assert_eq!(report.reads.key(), reads.key());
                assert_eq!(
                    report.timings,
                    vec![
                        ("vfs_materialize".to_owned(), 12),
                        ("session_wall".to_owned(), 34)
                    ]
                );
            }
            Outcome::Fallback(..) | Outcome::Err(_) => {
                panic!("the ok outcome lost its body")
            }
        }
    }

    #[test]
    fn a_fallback_outcome_carries_the_reason() {
        let outcome = Outcome::Fallback(
            "`liba` fell back to stock LLVM: empty forge subset".to_owned(),
            Vec::new(),
        );
        match roundtrip_outcome(&outcome) {
            Outcome::Fallback(reason, timings) => {
                assert!(reason.contains("liba"));
                assert!(timings.is_empty(), "the v5 fallback frame's timings decode");
            }
            _ => panic!("the fallback outcome lost its body"),
        }
    }

    #[test]
    fn an_err_outcome_carries_the_message() {
        let outcome = Outcome::Err("error: could not compile `libb`".to_owned());
        match roundtrip_outcome(&outcome) {
            Outcome::Err(message) => assert_eq!(message, "error: could not compile `libb`"),
            Outcome::Ok(_) | Outcome::Fallback(..) => panic!("the err outcome lost its body"),
        }
    }

    #[test]
    fn a_corrupt_command_is_rejected() {
        let mut wire = Vec::new();
        write_request(&mut wire, &Request::Quit).unwrap();
        wire.truncate(2);
        wire.push(b'x');
        wire.push(b'\n');
        assert!(read_request(&mut Cursor::new(wire)).is_err());
    }
}
