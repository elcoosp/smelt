//! W66 acceptance (`docs/ARCHITECTURE.md` §5, competitor plan S2): the
//! five-way comparator `scripts/compare-engines.py` reports honest numbers.
//!
//! One `--smoke --json` run over the `two_crate` fixture must produce a
//! parseable report whose five engine rows are present, where every
//! measured wall is a finite positive p50 and a missing engine (or a
//! build that fails) is reported as an honest `not installed` / `failed`
//! status instead of a fabricated number.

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

/// Run the comparator in smoke JSON mode and return its stdout. The cargo
/// vars this test harness runs under are cleared so the engines under test
/// see the host's own environment (and `smelt` rebuilds its driver beside
/// the workspace's real target dir instead of a test-only one).
fn smoke_report() -> String {
    let mut command = Command::new("python3");
    command
        .arg(script())
        .args(["--smoke", "--json"])
        .env_remove("CARGO")
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("RUSTFLAGS");
    let output = command.output().expect("python3 runs the comparator");
    assert!(
        output.status.success(),
        "the smoke run exits 0: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("the report is UTF-8")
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
fn the_smoke_report_is_honest_and_numeric() {
    let text = smoke_report();
    let trimmed = text.trim();
    assert!(
        trimmed.starts_with('{'),
        "the report is a JSON object: {text}"
    );
    assert!(trimmed.ends_with('}'), "the report closes cleanly: {text}");
    assert!(
        trimmed.contains("\"schema\": \"smelt.compare-engines.v1\""),
        "{text}"
    );
    assert!(!trimmed.contains("NaN"), "no NaN in the report: {text}");
    assert!(
        !trimmed.contains("nan"),
        "no nan token in the report: {text}"
    );
    assert!(
        !trimmed.contains("\": -"),
        "no negative metric in the report: {text}"
    );

    for name in ["cargo", "kache", "whizzler", "blaze", "smelt"] {
        let object = engine_object(&text, name);
        let status = field_str(object, "status").expect("every row carries a status");
        if status == "ok" {
            for key in ["cold_p50", "warm_p50", "edit_p50"] {
                let value = field_num(object, key)
                    .unwrap_or_else(|| panic!("an ok `{name}` row carries numeric `{key}`"));
                assert!(
                    value.is_finite() && value > 0.0,
                    "`{name}` `{key}` is a positive wall (got {value})"
                );
            }
        } else {
            assert!(
                status == "not installed" || status == "failed",
                "`{name}` carries an honest non-ok status (got {status})"
            );
            assert!(
                field_num(object, "cold_p50").is_none(),
                "a {status} `{name}` row carries no fabricated wall"
            );
        }
    }

    let cargo = engine_object(&text, "cargo");
    assert_eq!(
        field_str(cargo, "status").as_deref(),
        Some("ok"),
        "stock cargo is installed on the host running the test"
    );
    let smelt = engine_object(&text, "smelt");
    let smelt_status = field_str(smelt, "status").expect("smelt carries a status");
    assert!(
        smelt_status == "ok" || smelt_status == "not installed" || smelt_status == "failed",
        "smelt is measured or honestly unavailable (got {smelt_status})"
    );
}
