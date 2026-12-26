//! W99 acceptance: `scripts/compare-engines.py --markdown FILE` writes the
//! Markdown table beside whatever stdout carries.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/xtask sits two levels below the root")
        .to_path_buf()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "smelt-m9-w99-markdown-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

#[test]
fn the_markdown_table_is_written_beside_the_json_answer() {
    let dir = scratch("write");
    let table = dir.join("engines.md");
    let root = repo_root();
    let out = Command::new("python3")
        .arg(root.join("scripts/compare-engines.py"))
        .args(["--smoke", "--json", "--markdown"])
        .arg(&table)
        .output()
        .expect("python3 runs");
    assert!(
        out.status.success(),
        "the smoke run exits 0: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.trim_start().starts_with('{'),
        "--json still owns stdout: {stdout}"
    );
    let written = fs::read_to_string(&table).expect("the markdown file lands");
    let lines: Vec<&str> = written.lines().collect();
    assert!(
        lines.len() >= 3,
        "a header, a separator and at least one engine row: {written}"
    );
    assert!(lines[0].starts_with("| engine |"), "header row: {written}");
    assert!(
        lines[1].starts_with("|---|"),
        "the separator row is present: {written}"
    );
    assert!(
        lines[0].contains("test no-op p50") && lines[0].contains("edit-to-build p50"),
        "every measured column is named: {written}"
    );
    for row in &lines[2..] {
        assert!(
            row.starts_with("| ") && row.ends_with(" |"),
            "a row is a table row: {row}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}
