//! The coordinator↔worker protocol: length-framed records over the worker's
//! stdin and stdout.
//!
//! §2.3.1 of `docs/ARCHITECTURE.md`:
//!
//! > "**Fix: `Command::spawn` × N once at startup; each worker loops
//! >  `run_compiler(args, &mut callbacks)`, one session at a time.**"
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
}

/// The payload of an [`Outcome::Ok`].
#[derive(Clone, Debug)]
pub struct Report {
    /// The declared outputs that exist after the run, in job order.
    pub outputs: Vec<PathBuf>,
    /// The source reads the session's VFS recorded, encoded.
    pub reads: ReadList,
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
            Ok(())
        }
    }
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
            Ok(Request::Run(Job {
                args,
                sources,
                outputs,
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
        "ok" => {
            let outputs = read_strings(pipe)?.into_iter().map(PathBuf::from).collect();
            let len = read_count(pipe)?;
            let mut reads = vec![0_u8; len];
            pipe.read_exact(&mut reads)?;
            let reads = ReadList::decode(&reads)
                .map_err(|error| bad(&format!("worker read-list failed to decode: {error}")))?;
            Ok(Outcome::Ok(Report { outputs, reads }))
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
        Job, Outcome, Report, Request, read_outcome, read_request, write_outcome, write_request,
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
        // carry them verbatim.
        let job = Job {
            args: vec![
                "--crate-name".to_owned(),
                "liba with spaces\nand a newline".to_owned(),
            ],
            sources,
            outputs: vec![PathBuf::from("target/smelt/out/libliba.rlib")],
        };
        assert_eq!(
            roundtrip_request(&Request::Run(job.clone())),
            Request::Run(job)
        );
    }

    #[test]
    fn an_ok_outcome_carries_outputs_and_reads() {
        let mut reads = ReadList::new();
        reads.push(smelt_cas::Group::Source, Key::of(b"source bytes"));
        let outcome = Outcome::Ok(Report {
            outputs: vec![PathBuf::from("out/liblibb.rlib")],
            reads: reads.clone(),
        });
        let round = roundtrip_outcome(&outcome);
        match round {
            Outcome::Ok(report) => {
                assert_eq!(report.outputs, vec![PathBuf::from("out/liblibb.rlib")]);
                assert_eq!(report.reads.key(), reads.key());
            }
            Outcome::Err(message) => panic!("the ok outcome lost its body: {message}"),
        }
    }

    #[test]
    fn an_err_outcome_carries_the_message() {
        let outcome = Outcome::Err("error: could not compile `libb`".to_owned());
        match roundtrip_outcome(&outcome) {
            Outcome::Err(message) => assert_eq!(message, "error: could not compile `libb`"),
            Outcome::Ok(_) => panic!("the err outcome lost its body"),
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
