//! W82 acceptance: the engine comparator carries the two warm-path rows.
//!
//! `scripts/compare-engines.py` must emit `test_noop_p50` and
//! `edit_to_build_p50` for every engine row, in the JSON report and the
//! text table, with the same honest `not installed` / `failed` handling
//! as the existing rows. Each case drives the real script against a fake
//! engine fixture (a temp bin dir with stand-in engine commands and the
//! `two_crate` project), so the rows are exercised without a full host
//! build per engine.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The script every case drives (the real artifact, not a copy).
fn script() -> PathBuf {
    repo_root().join("scripts/compare-engines.py")
}

/// The workspace root: `crates/xtask` sits two levels below it.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/xtask sits two levels below the root")
        .to_path_buf()
}

/// A stand-in engine: succeeds on `build` and `test`, leaving fresh
/// target output so the comparator's output and freshness checks pass.
const FAKE_ENGINE: &str = r#"#!/bin/sh
name=$(basename "$0")
if [ "$1" = "test" ]; then
  if [ "$name" = "smelt" ]; then
    mkdir -p target/smelt
    echo test >> target/smelt/fake-test
  else
    mkdir -p target
    echo test >> target/fake-test
  fi
else
  if [ "$name" = "smelt" ]; then
    mkdir -p target/smelt
    echo build >> target/smelt/fake-build
  else
    mkdir -p target
    echo build >> target/fake-build
  fi
fi
exit 0
"#;

/// A temp fixture with fake engine commands on PATH and a clean project.
struct Fixture {
    root: PathBuf,
    bin: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!("smelt-w82-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bin = root.join("bin");
        fs::create_dir_all(&bin).expect("the fake bin dir is created");
        for name in ["cargo", "kache", "whizzler", "blaze", "smelt"] {
            let path = bin.join(name);
            fs::write(&path, FAKE_ENGINE).expect("the fake engine is written");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))
                .expect("the fake engine is executable");
        }
        let project = root.join("project");
        copy_tree(
            &repo_root().join("crates/smelt/fixtures/two_crate"),
            &project,
        );
        Self { root, bin, project }
    }

    fn command(&self, json: bool) -> Command {
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut command = Command::new("python3");
        command.arg(script()).arg("--project").arg(&self.project);
        command
            .arg("--smelt-bin")
            .arg(self.bin.join("smelt"))
            .args(["--smoke"]);
        if json {
            command.arg("--json");
        }
        command
            .env("PATH", path)
            .env_remove("CARGO")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("RUSTC_WORKSPACE_WRAPPER")
            .env_remove("RUSTFLAGS");
        command
    }

    fn run(&self, json: bool) -> String {
        let output = self
            .command(json)
            .output()
            .expect("python3 runs the comparator");
        assert!(
            output.status.success(),
            "the comparator exits 0: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("the report is UTF-8")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the project copy is created");
    for entry in fs::read_dir(from).expect("the fixture is readable") {
        let entry = entry.expect("a fixture entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("an entry type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("a fixture file copies");
        }
    }
}

/// The object text of one engine row: from the `{` that opens the row
/// (the brace before its `"engine"` key) to its matching `}`.
fn engine_object<'a>(text: &'a str, name: &str) -> &'a str {
    let needle = format!("\"engine\": \"{name}\"");
    let at = text
        .find(&needle)
        .unwrap_or_else(|| panic!("the report carries a `{name}` row"));
    let start = text[..at].rfind('{').expect("the row opens with a brace");
    let mut depth = 0_usize;
    for (offset, ch) in text[start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &text[start..=start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("the `{name}` row closes its brace");
}

/// The string value of `"key": "value"` in one object.
fn field_str(object: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\": \"");
    let start = object.find(&needle)? + needle.len();
    let end = object[start..].find('"')? + start;
    Some(object[start..end].to_owned())
}

/// The numeric value of `"key": 12.5` in one object, if it is numeric.
fn field_num(object: &str, key: &str) -> Option<f64> {
    let needle = format!("\"{key}\": ");
    let start = object.find(&needle)? + needle.len();
    let rest = &object[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.' && c != '-')
        .unwrap_or(rest.len());
    rest[..end].parse::<f64>().ok()
}

#[test]
fn every_engine_row_carries_the_warm_path_rows() {
    let fixture = Fixture::new("rows");
    let text = fixture.run(true);
    assert!(
        text.trim().starts_with('{') && text.trim().ends_with('}'),
        "the report is a JSON object: {text}"
    );
    for name in ["cargo", "kache", "whizzler", "blaze", "smelt"] {
        let object = engine_object(&text, name);
        let status = field_str(object, "status").expect("every row carries a status");
        assert_eq!(status, "ok", "the fake `{name}` engine is measured");
        for key in [
            "cold_p50",
            "warm_p50",
            "edit_p50",
            "test_noop_p50",
            "edit_to_build_p50",
        ] {
            assert!(
                object.contains(&format!("\"{key}\":")),
                "the `{name}` row carries `{key}`: {object}"
            );
            let value = field_num(object, key)
                .unwrap_or_else(|| panic!("the `{name}` row carries numeric `{key}`"));
            assert!(
                value.is_finite() && value > 0.0,
                "`{name}` `{key}` is a positive wall (got {value})"
            );
        }
        let samples = object
            .find("\"samples\":")
            .unwrap_or_else(|| panic!("the `{name}` row carries samples"));
        let samples = &object[samples..];
        assert!(
            samples.contains("\"test_noop\":") && samples.contains("\"edit_to_build\":"),
            "the `{name}` samples carry both new rows: {samples}"
        );
    }
}

#[test]
fn the_text_table_has_both_new_columns() {
    let fixture = Fixture::new("table");
    let text = fixture.run(false);
    assert!(
        text.contains("test no-op p50 (ms)"),
        "the table names the test no-op column: {text}"
    );
    assert!(
        text.contains("edit-to-build p50 (ms)"),
        "the table names the edit-to-build column: {text}"
    );
    for name in ["cargo", "kache", "whizzler", "blaze", "smelt"] {
        let line = text
            .lines()
            .find(|line| line.starts_with(&format!("| {name} |")))
            .unwrap_or_else(|| panic!("the table carries a `{name}` row: {text}"));
        assert_eq!(
            line.split('|').count(),
            9,
            "the `{name}` row fills all seven columns: {line}"
        );
    }
}
