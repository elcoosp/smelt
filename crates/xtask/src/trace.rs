//! W97: `xtask trace <FILE> [--json]` — read a `smelt.trace.v1` file back
//! and summarise it.
//!
//! The trace is written by `SMELT_TRACE=<path>` at the end of a build
//! (`crates/smelt-driver/src/trace_file.rs`). This module owns the reading
//! half: a minimal JSON parser (the workspace carries no JSON crate, the
//! same stance the writer takes) and the two renderings of the summary.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

/// The schema tag the writer stamps; a file without it is refused.
pub const TRACE_SCHEMA: &str = "smelt.trace.v1";

/// One parsed JSON value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Json {
    /// `null`.
    Null,
    /// `true` / `false`.
    Bool(bool),
    /// A non-negative integer.
    Uint(u64),
    /// A string.
    Str(String),
    /// An array.
    Arr(Vec<Json>),
    /// An object (key order not preserved).
    Obj(BTreeMap<String, Json>),
}

impl Json {
    /// The value under `key`, when this is an object.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Obj(map) => map.get(key),
            _ => None,
        }
    }

    /// The integer, when this is one.
    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Uint(value) => Some(*value),
            _ => None,
        }
    }

    /// The string, when this is one.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(text) => Some(text),
            _ => None,
        }
    }

    /// The array, when this is one.
    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Arr(items) => Some(items),
            _ => None,
        }
    }
}

/// Parse one JSON document.
///
/// # Errors
///
/// Returns a message naming the byte offset of the first syntax error.
pub fn parse(text: &str) -> Result<Json, String> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        at: 0,
    };
    let value = parser.value()?;
    parser.ws();
    if parser.at != parser.bytes.len() {
        return Err(format!("trailing bytes at offset {}", parser.at));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self
            .bytes
            .get(self.at)
            .is_some_and(|byte| matches!(byte, b' ' | b'\n' | b'\r' | b'\t'))
        {
            self.at += 1;
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.ws();
        match self.bytes.get(self.at).copied() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(byte) if byte.is_ascii_digit() => self.uint(),
            other => Err(format!("unexpected {other:?} at offset {}", self.at)),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, String> {
        if self.bytes[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            Ok(value)
        } else {
            Err(format!("bad literal at offset {}", self.at))
        }
    }

    fn uint(&mut self) -> Result<Json, String> {
        let start = self.at;
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.at])
            .map_err(|error| format!("bad number at offset {start}: {error}"))?;
        text.parse::<u64>()
            .map(Json::Uint)
            .map_err(|error| format!("bad number at offset {start}: {error}"))
    }

    fn string(&mut self) -> Result<String, String> {
        self.at += 1;
        let mut out = String::new();
        loop {
            match self.bytes.get(self.at).copied() {
                None => return Err(format!("unterminated string at offset {}", self.at)),
                Some(b'"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.at += 1;
                    let escaped = self
                        .bytes
                        .get(self.at)
                        .copied()
                        .ok_or_else(|| format!("truncated escape at offset {}", self.at))?;
                    self.at += 1;
                    match escaped {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.at..self.at + 4)
                                .ok_or_else(|| format!("truncated \\u at offset {}", self.at))?;
                            let hex = std::str::from_utf8(hex).map_err(|error| {
                                format!("bad \\u at offset {}: {error}", self.at)
                            })?;
                            let code = u32::from_str_radix(hex, 16).map_err(|error| {
                                format!("bad \\u at offset {}: {error}", self.at)
                            })?;
                            self.at += 4;
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        other => {
                            return Err(format!(
                                "unknown escape {} at offset {}",
                                char::from(other),
                                self.at
                            ));
                        }
                    }
                }
                Some(_) => {
                    let start = self.at;
                    while self
                        .bytes
                        .get(self.at)
                        .is_some_and(|b| *b != b'"' && *b != b'\\')
                    {
                        self.at += 1;
                    }
                    let chunk = std::str::from_utf8(&self.bytes[start..self.at])
                        .map_err(|error| format!("bad utf8 at offset {start}: {error}"))?;
                    out.push_str(chunk);
                }
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.at += 1;
        let mut items = Vec::new();
        self.ws();
        if self.bytes.get(self.at) == Some(&b']') {
            self.at += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.ws();
            match self.bytes.get(self.at).copied() {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(Json::Arr(items));
                }
                other => return Err(format!("expected , or ] got {other:?} at {}", self.at)),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.at += 1;
        let mut map = BTreeMap::new();
        self.ws();
        if self.bytes.get(self.at) == Some(&b'}') {
            self.at += 1;
            return Ok(Json::Obj(map));
        }
        loop {
            self.ws();
            let key = self.string()?;
            self.ws();
            if self.bytes.get(self.at) != Some(&b':') {
                return Err(format!("expected : at offset {}", self.at));
            }
            self.at += 1;
            let value = self.value()?;
            map.insert(key, value);
            self.ws();
            match self.bytes.get(self.at).copied() {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Json::Obj(map));
                }
                other => return Err(format!("expected , or }} got {other:?} at {}", self.at)),
            }
        }
    }
}

/// The summary's numbers, lifted out of the trace object.
struct Summary {
    generation: u64,
    already_built: bool,
    units: usize,
    rebuilt: usize,
    phases: Vec<(String, u64, u64, u64)>,
    runs: usize,
    poll_commits: usize,
}

fn summarise(trace: &Json) -> Result<Summary, String> {
    match trace.get("schema").and_then(Json::as_str) {
        Some(TRACE_SCHEMA) => {}
        other => {
            return Err(format!("not a {TRACE_SCHEMA} trace (schema {other:?})"));
        }
    }
    let units = trace
        .get("units")
        .and_then(Json::as_array)
        .ok_or_else(|| "the trace carries no units array".to_owned())?;
    let rebuilt = units
        .iter()
        .filter(|unit| matches!(unit.get("rebuilt"), Some(Json::Bool(true))))
        .count();
    let mut phases: Vec<(String, u64, u64, u64)> = trace
        .get("phases")
        .and_then(Json::as_array)
        .ok_or_else(|| "the trace carries no phases array".to_owned())?
        .iter()
        .map(|row| {
            (
                row.get("phase")
                    .and_then(Json::as_str)
                    .unwrap_or("?")
                    .to_owned(),
                row.get("us").and_then(Json::as_u64).unwrap_or(0),
                row.get("count").and_then(Json::as_u64).unwrap_or(0),
                row.get("bytes").and_then(Json::as_u64).unwrap_or(0),
            )
        })
        .collect();
    phases.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
    Ok(Summary {
        generation: trace.get("generation").and_then(Json::as_u64).unwrap_or(0),
        already_built: matches!(trace.get("already_built"), Some(Json::Bool(true))),
        units: units.len(),
        rebuilt,
        phases,
        runs: trace
            .get("runs")
            .and_then(Json::as_array)
            .map_or(0, <[Json]>::len),
        poll_commits: trace
            .get("poll_commits")
            .and_then(Json::as_array)
            .map_or(0, <[Json]>::len),
    })
}

/// Read `path`, validate it as a trace, and render the summary: text by
/// default, one JSON object under `json`.
///
/// # Errors
///
/// Returns a message naming the path for an unreadable or non-trace file.
pub fn run(path: &Path, json: bool) -> Result<String, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let trace = parse(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    let summary = summarise(&trace).map_err(|error| format!("{}: {error}", path.display()))?;
    if json {
        return Ok(render_json(path, &summary));
    }
    let mut out = String::new();
    let _ = writeln!(out, "trace {}", path.display());
    let _ = writeln!(
        out,
        "generation {} ({})",
        summary.generation,
        if summary.already_built {
            "no-op"
        } else {
            "built"
        }
    );
    let _ = writeln!(
        out,
        "units {} ({} rebuilt, {} reused)",
        summary.units,
        summary.rebuilt,
        summary.units - summary.rebuilt
    );
    let _ = writeln!(out, "phases:");
    for (phase, us, count, bytes) in &summary.phases {
        let _ = writeln!(
            out,
            "  {phase:<20} {us:>10} us  {count:>6} calls  {bytes:>10} bytes"
        );
    }
    let _ = writeln!(
        out,
        "runs {} ({} poll commits)",
        summary.runs, summary.poll_commits
    );
    Ok(out)
}

fn render_json(path: &Path, summary: &Summary) -> String {
    let phases: Vec<String> = summary
        .phases
        .iter()
        .map(|(phase, us, count, bytes)| {
            format!(
                "{{\"phase\":{},\"us\":{us},\"count\":{count},\"bytes\":{bytes}}}",
                quote(phase)
            )
        })
        .collect();
    format!(
        "{{\"schema\":\"smelt.trace.summary.v1\",\"path\":{},\"generation\":{},\"already_built\":{},\"units\":{},\"rebuilt\":{},\"phases\":[{}],\"runs\":{},\"poll_commits\":{}}}\n",
        quote(&path.display().to_string()),
        summary.generation,
        summary.already_built,
        summary.units,
        summary.rebuilt,
        phases.join(","),
        summary.runs,
        summary.poll_commits,
    )
}

fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}
