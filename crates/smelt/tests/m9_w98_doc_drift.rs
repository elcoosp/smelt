//! W98 acceptance: the CLI's `--help` command list and the README cannot
//! drift apart.
//!
//! The help text and README both carry a `commands: ...` line, and the
//! README carries a usage row per command. This gate compares the sets,
//! checks every command has its usage row and its help detail line, and
//! proves the comparator itself catches a missing command on a synthetic
//! pair.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

fn help_text() -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg("--help")
        .output()
        .expect("the smelt binary runs");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn readme_text() -> String {
    let root: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crates/smelt sits two levels below the root")
        .to_path_buf();
    std::fs::read_to_string(root.join("README.md")).expect("README.md reads")
}

/// The command names on a `commands: ...` line, order-normalised.
fn commands_on(text: &str) -> BTreeSet<String> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix("commands:"))
        .map(|rest| rest.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// The symmetric difference of two command lists — the comparator the
/// planted control exercises.
fn symmetric_difference(left: &BTreeSet<String>, right: &BTreeSet<String>) -> Vec<String> {
    let mut out: Vec<String> = left.symmetric_difference(right).cloned().collect();
    out.sort();
    out
}

#[test]
fn the_help_and_readme_command_lists_match() {
    let help = help_text();
    let readme = readme_text();
    let help_commands = commands_on(&help);
    let readme_commands = commands_on(&readme);
    assert!(
        !help_commands.is_empty(),
        "the help text carries a `commands:` line: {help}"
    );
    assert!(
        !readme_commands.is_empty(),
        "the README carries a `commands:` line"
    );
    assert_eq!(
        symmetric_difference(&help_commands, &readme_commands),
        Vec::<String>::new(),
        "the help's command set and the README's agree"
    );
}

#[test]
fn every_command_has_a_usage_row_in_the_readme() {
    let help = help_text();
    let readme = readme_text();
    for command in commands_on(&help) {
        let needle = format!("| `smelt {command}");
        assert!(
            readme.contains(&needle),
            "README has a usage row for `{command}` (looking for {needle:?})"
        );
    }
}

#[test]
fn the_help_lists_a_detail_line_for_every_command() {
    let help = help_text();
    for command in commands_on(&help) {
        let prefix = format!("  {command} ");
        let bare = format!("  {command}\n");
        assert!(
            help.lines()
                .any(|line| line.starts_with(&prefix) || line == bare),
            "the help has a detail line for `{command}`"
        );
    }
}

#[test]
fn the_comparator_catches_a_missing_command() {
    let left: BTreeSet<String> = ["build", "test", "doctor"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let right: BTreeSet<String> = ["build", "test"].iter().map(|s| (*s).to_owned()).collect();
    assert_eq!(
        symmetric_difference(&left, &right),
        vec!["doctor".to_owned()],
        "a command present on one side only is named"
    );
    assert_eq!(
        symmetric_difference(&left, &left),
        Vec::<String>::new(),
        "identical sets differ by nothing"
    );
}
