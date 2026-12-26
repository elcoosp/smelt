//! W95 acceptance: the `SMELT_TRACE` debug seam writes one build's
//! scheduler trace as a self-describing JSON file.
//!
//! `SMELT_TRACE=<path>` writes the trace there when the build finishes;
//! `SMELT_TRACE=1` writes `target/smelt/trace.json` under the build root;
//! unset writes nothing; an unwritable path is reported on stderr without
//! failing the build.

#![feature(rustc_private)]
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_driver::{BuildRequest, run_build};

fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-driver-w95-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_fixture_into(dir: &Path) {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../smelt/fixtures/two_crate");
    copy_tree(&fixture, dir);
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn request(dir: &Path) -> BuildRequest {
    BuildRequest {
        root: dir.to_path_buf(),
        workers: 2,
        driver: Some(PathBuf::from(env!("CARGO_BIN_EXE_smelt-driver"))),
        plugin: None,
        flags: Vec::new(),
        profile: smelt_cas::Profile::Dev,
        stock_demand: false,
    }
}

struct EnvGuard {
    previous: Option<OsString>,
}

impl EnvGuard {
    fn set(value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os("SMELT_TRACE");
        unsafe {
            std::env::set_var("SMELT_TRACE", value.as_ref());
        }
        Self { previous }
    }

    fn unset() -> Self {
        let previous = std::env::var_os("SMELT_TRACE");
        unsafe {
            std::env::remove_var("SMELT_TRACE");
        }
        Self { previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var("SMELT_TRACE", value),
                None => std::env::remove_var("SMELT_TRACE"),
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Uint(u64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        let Self::Object(fields) = self else {
            return None;
        };
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }

    fn str_field(&self, key: &str) -> &str {
        self.get(key)
            .and_then(Self::as_str)
            .unwrap_or_else(|| panic!("field {key} is a string: {self:?}"))
    }

    fn u64_field(&self, key: &str) -> u64 {
        self.get(key)
            .and_then(Self::as_u64)
            .unwrap_or_else(|| panic!("field {key} is an unsigned integer: {self:?}"))
    }

    fn array_field(&self, key: &str) -> &[Json] {
        self.get(key)
            .and_then(Self::as_arr)
            .unwrap_or_else(|| panic!("field {key} is an array: {self:?}"))
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }

    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Uint(value) => Some(*value),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }
}

fn parse_json(text: &str) -> Result<Json, String> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    let value = parser.value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing bytes at offset {}", parser.pos));
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Parser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "expected `{}` at offset {}",
                char::from(byte),
                self.pos
            ))
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.string().map(Json::Str),
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'0'..=b'9') => self.uint(),
            other => Err(format!("unexpected byte {other:?} at offset {}", self.pos)),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(format!("bad literal at offset {}", self.pos))
        }
    }

    fn uint(&mut self) -> Result<Json, String> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
        text.parse()
            .map(Json::Uint)
            .map_err(|error| format!("bad number {text}: {error}"))
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(byte) = self.peek() else {
                return Err("unterminated string".to_owned());
            };
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(escape) = self.peek() else {
                        return Err("unterminated escape".to_owned());
                    };
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            out.push(char::from_u32(code).unwrap());
                        }
                        other => {
                            return Err(format!("bad escape \\{}", char::from(other)));
                        }
                    }
                }
                other => out.push(char::from(other)),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let end = self.pos + 4;
        if end > self.bytes.len() {
            return Err("short unicode escape".to_owned());
        }
        let text = std::str::from_utf8(&self.bytes[self.pos..end]).unwrap();
        self.pos = end;
        u32::from_str_radix(text, 16).map_err(|error| format!("bad unicode escape: {error}"))
    }

    fn object(&mut self) -> Result<Json, String> {
        self.expect(b'{')?;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(fields));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            let value = self.value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(fields));
                }
                _ => return Err(format!("expected `,` or `}}` at offset {}", self.pos)),
            }
        }
    }

    fn array(&mut self) -> Result<Json, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err(format!("expected `,` or `]` at offset {}", self.pos)),
            }
        }
    }
}

#[test]
fn smelt_trace_path_writes_parseable_json_with_units_and_phase_rows() {
    let dir = scratch("path");
    copy_fixture_into(&dir);
    let trace = dir.join("trace-out.json");
    let guard = EnvGuard::set(&trace);

    let report = run_build(&request(&dir)).expect("the build succeeds");
    drop(guard);

    let text = fs::read_to_string(&trace).expect("SMELT_TRACE wrote the trace file");
    let root = parse_json(&text).expect("the trace file parses as JSON");
    assert_eq!(root.str_field("schema"), "smelt.trace.v1");
    assert_eq!(root.u64_field("generation"), report.generation);
    assert_eq!(
        root.str_field("schema"),
        smelt_driver::trace_file::TRACE_SCHEMA
    );

    let units = root.array_field("units");
    assert_eq!(units.len(), 2, "the trace names both units");
    let mut names: Vec<&str> = units.iter().map(|unit| unit.str_field("name")).collect();
    names.sort_unstable();
    assert_eq!(names, vec!["liba", "libb"]);

    let phases = root.array_field("phases");
    assert!(!phases.is_empty(), "the trace carries the phase rows");
    let phase_names: Vec<&str> = phases.iter().map(|row| row.str_field("phase")).collect();
    for expected in ["ingest_manifests", "drive_schedule", "generation_commit"] {
        assert!(
            phase_names.contains(&expected),
            "the phase rows name {expected}: {phase_names:?}"
        );
    }
    for row in phases {
        assert!(row.get("us").and_then(Json::as_u64).is_some());
        assert!(row.get("bytes").and_then(Json::as_u64).is_some());
        assert!(row.get("count").and_then(Json::as_u64).is_some());
    }

    let runs = root.array_field("runs");
    assert!(!runs.is_empty(), "the scheduler trace carries its runs");
    for run in runs {
        assert!(matches!(run.str_field("phase"), "fe" | "cg"));
        assert!(matches!(run.str_field("class"), "P" | "E"));
        assert!(run.get("commit_us").and_then(Json::as_u64).is_some());
    }

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn smelt_trace_unset_writes_no_file() {
    let dir = scratch("unset");
    copy_fixture_into(&dir);
    let guard = EnvGuard::unset();

    let report = run_build(&request(&dir)).expect("the build succeeds");
    drop(guard);

    assert_eq!(report.units.len(), 2);
    assert!(
        !dir.join("target/smelt/trace.json").exists(),
        "an unset SMELT_TRACE writes no trace file"
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn smelt_trace_one_writes_the_default_path() {
    let dir = scratch("default");
    copy_fixture_into(&dir);
    let guard = EnvGuard::set("1");

    run_build(&request(&dir)).expect("the build succeeds");
    drop(guard);

    let trace = dir.join("target/smelt/trace.json");
    let text = fs::read_to_string(&trace).expect("SMELT_TRACE=1 wrote target/smelt/trace.json");
    let root = parse_json(&text).expect("the default trace parses as JSON");
    assert_eq!(root.str_field("schema"), "smelt.trace.v1");
    assert_eq!(root.array_field("units").len(), 2);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_unwritable_trace_path_does_not_fail_the_build_and_prints_a_message() {
    let dir = scratch("unwritable");
    copy_fixture_into(&dir);
    let blocked = dir.join("trace-is-a-directory");
    fs::create_dir_all(&blocked).unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "trace_child_builds_with_unwritable_trace",
            "--nocapture",
        ])
        .env("SMELT_TRACE", &blocked)
        .env("SMELT_W95_CHILD_ROOT", &dir)
        .env("RUST_TEST_THREADS", "1")
        .output()
        .expect("the child test process spawns");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "the build succeeds despite the unwritable trace path: {stderr}"
    );
    assert!(
        stderr.contains("SMELT_TRACE") && stderr.contains("cannot write"),
        "the write failure is reported on stderr: {stderr}"
    );
    assert!(blocked.is_dir(), "the blocked path is untouched");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn trace_child_builds_with_unwritable_trace() {
    let Some(root) = std::env::var_os("SMELT_W95_CHILD_ROOT") else {
        return;
    };
    let dir = PathBuf::from(root);
    let report = run_build(&request(&dir)).expect("an unwritable trace path never fails the build");
    assert_eq!(report.units.len(), 2);
}
