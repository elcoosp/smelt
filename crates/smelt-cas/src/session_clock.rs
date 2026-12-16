//! The session clock (§5 W50 NOUN A): the load path's own phase rows, put
//! on the wire's existing `Report.timings` rows (proto v5, no bump).
//!
//! The rows the warm-cycle breakdown reads: `fe_attempt` (the front-end
//! span — the dep-graph load, the parse, the expansion, the re-typeck),
//! `fe_evidence` (the identity/ingot derivation span), `prior_store_open`
//! (the evidence store's open, the W50 NOUN B retention's own cost),
//! `retention_walk` (the per-body retention walk), `incr_save` (the
//! dep-graph + query-cache encode `tcx.finish()` holds), `incr_publish`
//! (the `-working`→`-final` rename), plus the per-session counts
//! `evidence_retained`/`evidence_derived`.
//!
//! The medium is a clock FILE, not process statics: the backend is
//! dlopen'd into the worker's process, but it links its OWN copy of
//! `smelt_cas` — its statics are its own and the worker's `drain` could
//! never see them. The worker's [`session_start`] names the file (the
//! `SMELT_SESSION_CLOCK` env var, else a pid-fallback path — the same
//! process, so the fallback converges), truncates it, stamps the session
//! start into the header, and exports the env var so the backend's copy
//! appends to the same file. [`drain`] reads the rows back and removes
//! the file, so the next session starts clean.
//!
//! The fallback-records rule: when the file is unavailable (a read-only
//! `/tmp`, a stripped env), the rows land in process statics instead and
//! `drain` merges them — a record is never silently dropped, and a
//! missing file is never a wrong number.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;

/// The clock file's format line: `<name>\t<micros>` per duration row,
/// `count\t<name>\t<n>` per count row, after the header block.
const HEADER: &str = "# smelt session clock v1";

/// The per-process clock state: the local session start (the worker copy
/// stamps it; a backend copy reads it from the file) and the fallback
/// rows the no-file path records.
#[derive(Default)]
struct ClockState {
    session_started: Option<Instant>,
    session_start_unix_us: Option<u64>,
    fallback_rows: Vec<(String, u64)>,
}

static STATE: Mutex<ClockState> = Mutex::new(ClockState {
    session_started: None,
    session_start_unix_us: None,
    fallback_rows: Vec::new(),
});

/// The clock file's path: the `SMELT_SESSION_CLOCK` env var when the
/// caller (or the worker's own `session_start`, which exports it) named
/// one, else the pid fallback — `/tmp/smelt-session-clock-<pid>.clock`.
/// The same process's backend copy resolves the SAME path: the dlopen'd
/// dylib sees the exported env var, and its pid is the worker's pid.
fn clock_path() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("SMELT_SESSION_CLOCK") {
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
    }
    let pid = u64::try_from(std::process::id()).ok()?;
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-session-clock-{pid}.clock"));
    Some(dir)
}

/// The unix-micros timestamp now (the header's session-start stamp; the
/// backend's `note_at_session_start` reads it back through the file).
fn unix_micros() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    now.as_micros().try_into().unwrap_or(u64::MAX)
}

/// Append one text line to the clock file. A failed append is not an
/// error: the row rides the process-static fallback instead (the
/// fallback-records rule), so the caller never invents and never drops.
fn append_line(line: &str) -> bool {
    let Some(path) = clock_path() else {
        return false;
    };
    use std::io::Write;
    let Ok(mut file) = std::fs::OpenOptions::new().append(true).create(true).open(&path) else {
        return false;
    };
    file.write_all(line.as_bytes()).is_ok() && file.write_all(b"\n").is_ok()
}

/// The header block's session-start stamp: the `#session_start_us` line
/// the worker's `session_start` wrote. A backend copy reads it through
/// the file — its own statics never saw the worker's stamp.
fn stamped_session_start_us() -> Option<u64> {
    {
        let state = STATE.lock().ok()?;
        if let Some(us) = state.session_start_unix_us {
            return Some(us);
        }
    }
    let path = clock_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        if let Some(us) = line.strip_prefix("#session_start_us ") {
            return us.trim().parse().ok();
        }
    }
    None
}

/// Open the worker's session: resolve the clock file, truncate it, stamp
/// the session start into the header, and export the `SMELT_SESSION_CLOCK`
/// env var so the dlopen'd backend copy appends to the same file. The
/// worker calls this once per compile session, before
/// `compiler_entrypoint` loads the backend.
pub fn session_start() {
    let now_unix = unix_micros();
    let path = clock_path().unwrap_or_else(|| {
        std::env::temp_dir().join("smelt-session-clock-unknown.clock")
    });
    // A fresh session starts a fresh file: truncate, then the header
    // block (the format line + the session-start stamp). A failed write
    // degrades to the process-static fallback; the rows still drain.
    let header = format!("{HEADER}\n#session_start_us {now_unix}\n");
    let wrote = std::fs::write(&path, header).is_ok();
    // The export is the backend copy's convergence: the dylib's
    // `clock_path` reads the same var and lands on the same file.
    // SAFETY: single-threaded session start (the worker calls this before
    // the compile session spawns its threads; rustc's driver has not yet
    // read the var once). `set_var` is unsafe in the 2024 edition only.
    unsafe {
        std::env::set_var("SMELT_SESSION_CLOCK", &path);
    }
    let mut state = STATE.lock().expect("the clock state locks");
    state.session_started = Some(Instant::now());
    state.session_start_unix_us = Some(now_unix);
    if !wrote {
        // The file refused: the fallback rows record into statics alone.
        state.fallback_rows.clear();
    }
}

/// Record one duration row: `<name>` held from `started` until now.
/// The backend's copy calls this from the dlopen'd dylib; the row lands
/// in the clock file the worker's `drain` reads back.
pub fn note(name: &str, started: Instant) {
    let us = crate::stats::elapsed_us(started.elapsed());
    record_row(name, us);
}

/// Record one duration row measured from the SESSION START (the
/// `fe_attempt` span: the front-end's whole run — the load, the parse,
/// the expansion, the re-typeck — ends when the backend gains control).
/// The backend copy never saw the worker's `session_start`, so the stamp
/// is read from the clock file's header; a missing header records the
/// honest zero (the breakdown renders absence and ≈0 alike).
pub fn note_at_session_start(name: &str) {
    let us = stamped_session_start_us()
        .map(|start| unix_micros().saturating_sub(start))
        .unwrap_or(0);
    record_row(name, us);
}

/// Record one count row (`evidence_retained`/`evidence_derived`): the
/// value rides the report's `(µs, session count)` slot as its raw count —
/// the breakdown renders it beside the duration rows, the sum over the
/// build's sessions is the build's number.
pub fn note_count(name: &str, n: u64) {
    record_row(name, n);
}

/// One row into the clock file, or the process-static fallback when the
/// file is unavailable. Never both for the same row (the drain would
/// double-count), never dropped silently.
fn record_row(name: &str, value: u64) {
    let line = format!("{name}\t{value}");
    if append_line(&line) {
        return;
    }
    if let Ok(mut state) = STATE.lock() {
        state.fallback_rows.push((name.to_owned(), value));
    }
}

/// Drain the session's rows (the worker's call, after the compile
/// session ended): the clock file's rows in recorded order, the
/// fallback statics merged behind them, the file removed so the next
/// session starts clean. Duration rows ride their µs; count rows ride
/// their raw value.
pub fn drain() -> Vec<(String, u64)> {
    let mut rows = Vec::new();
    if let Some(path) = clock_path() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines().skip(1) {
                // The header block: the format line (skipped above) and
                // the session-start stamp (not a row).
                if line.starts_with('#') {
                    continue;
                }
                if let Some((name, value)) = line.split_once('\t') {
                    if let Ok(value) = value.trim().parse::<u64>() {
                        rows.push((name.to_owned(), value));
                    }
                }
            }
        }
        // The file is the session's medium; its removal is the drain's
        // cleanup. A failed removal is harmless: the next session_start
        // truncates.
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut state) = STATE.lock() {
        rows.append(&mut state.fallback_rows);
        state.session_started = None;
        state.session_start_unix_us = None;
    }
    rows
}

/// The rows the warm-cycle breakdown folds, in the order the wire
/// carries them (the `assemble_breakdown` reader walks this list; the
/// clock's own rows are the second half).
pub const CLOCK_ROWS: [&str; 8] = [
    "fe_attempt",
    "fe_evidence",
    "prior_store_open",
    "retention_walk",
    "incr_save",
    "incr_publish",
    "evidence_retained",
    "evidence_derived",
];

/// A drained row-set indexed by name (the tests' and the probes' reader:
/// the `BTreeMap` keeps the INV-12 printouts' order stable). Duration
/// rows keep their µs; count rows keep their raw value.
pub fn index_of(rows: &[(String, u64)]) -> BTreeMap<&str, u64> {
    rows.iter()
        .map(|(name, value)| (name.as_str(), *value))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The format round-trips: a session_start stamps the header, notes
    /// land in recorded order, counts ride raw values, the drain clears
    /// the file so a second session starts clean.
    #[test]
    fn the_clock_file_round_trips_rows_in_recorded_order() {
        let path = std::env::temp_dir().join(format!(
            "smelt-session-clock-test-{}.clock",
            std::process::id()
        ));
        // SAFETY: the test process is single-threaded here; the var is
        // the clock's own contract.
        unsafe {
            std::env::set_var("SMELT_SESSION_CLOCK", &path);
        }
        let _ = std::fs::remove_file(&path);
        session_start();
        note("a_duration", Instant::now());
        note_at_session_start("fe_attempt");
        note_count("evidence_retained", 6145);
        let rows = drain();
        let index = index_of(&rows);
        assert_eq!(index.get("evidence_retained"), Some(&6145));
        assert!(index.contains_key("a_duration"));
        assert!(index.contains_key("fe_attempt"));
        // The order is the recorded order: the duration row first, the
        // session-start row second, the count last.
        let names: Vec<&str> = rows.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            vec!["a_duration", "fe_attempt", "evidence_retained"]
        );
        // The drain removed the file: a second session starts clean.
        assert!(!path.exists(), "the drain removes the clock file");
        session_start();
        let rows = drain();
        assert!(rows.is_empty(), "a fresh session drains no rows");
        let _ = std::fs::remove_file(&path);
    }
}
