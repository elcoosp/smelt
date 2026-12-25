//! W61 acceptance: `smelt wrap`, the `RUSTC_WRAPPER` cache mode.
//!
//! A fake rustc (a small shell script that increments a counter file, writes
//! one output file into `--out-dir` and prints to both streams) makes the
//! cache behavior deterministic: a hit must not run the fake at all, a
//! planted source/flag change must miss, and a failing compile must never be
//! cached.

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`).
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// One scratch workspace with a `src/lib.rs`.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w61-wrap-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

/// A deterministic fake rustc: `--version` answers without counting, every
/// compile increments `counter`, writes `artifact.txt` into `--out-dir` and
/// echoes its counter to both streams. `fail` in the base dir forces exit 7.
fn fake_rustc(root: &Path) -> PathBuf {
    let script = root.join("fake-rustc");
    let body = format!(
        "#!/bin/sh\n\
         if [ \"$1\" = \"--version\" ]; then\n\
           echo 'fake-rustc 9.9.9'\n\
           exit 0\n\
         fi\n\
         base='{root}'\n\
         counter=\"$base/counter\"\n\
         n=0\n\
         if [ -f \"$counter\" ]; then n=$(cat \"$counter\"); fi\n\
         n=$((n + 1))\n\
         printf '%s\\n' \"$n\" > \"$counter\"\n\
         outdir=''\n\
         src=''\n\
         expect=0\n\
         for a in \"$@\"; do\n\
           if [ \"$expect\" = \"1\" ]; then outdir=\"$a\"; expect=0; continue; fi\n\
           case \"$a\" in\n\
             --out-dir) expect=1 ;;\n\
             --out-dir=*) outdir=\"${{a#--out-dir=}}\" ;;\n\
             *.rs) src=\"$a\" ;;\n\
           esac\n\
         done\n\
         mkdir -p \"$outdir\"\n\
         {{ cat \"$src\"; printf '%s\\n' \"$@\"; }} > \"$outdir/artifact.txt\"\n\
         echo \"fake-stdout $n\"\n\
         echo \"fake-stderr $n\" >&2\n\
         if [ -f \"$base/fail\" ]; then exit 7; fi\n\
         exit 0\n",
        root = root.display()
    );
    fs::write(&script, body).unwrap();
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();
    script
}

/// Invoke `smelt wrap <fake-rustc> --crate-name demo --out-dir ... <extra> lib.rs`.
fn wrap(root: &Path, rustc: &Path, extra: &[&str]) -> Output {
    let out_dir = root.join("target/debug/deps");
    let src = root.join("src/lib.rs");
    let mut command = Command::new(env!("CARGO_BIN_EXE_smelt"));
    command
        .arg("wrap")
        .arg(rustc)
        .arg("--crate-name")
        .arg("demo")
        .arg("--out-dir")
        .arg(&out_dir);
    command.args(extra);
    command.arg(src);
    command.output().unwrap()
}

fn counter(root: &Path) -> u32 {
    fs::read_to_string(root.join("counter"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn artifact(root: &Path) -> PathBuf {
    root.join("target/debug/deps/artifact.txt")
}

#[test]
fn miss_then_hit_replays_outputs_without_running_rustc() {
    let root = scratch("miss-hit");
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 41 }\n").unwrap();
    let rustc = fake_rustc(&root);

    let first = wrap(&root, &rustc, &[]);
    assert!(first.status.success(), "{first:?}");
    assert_eq!(counter(&root), 1);
    let bytes = fs::read(artifact(&root)).unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("pub fn answer"));
    assert_eq!(String::from_utf8_lossy(&first.stdout), "fake-stdout 1\n");
    assert_eq!(String::from_utf8_lossy(&first.stderr), "fake-stderr 1\n");
    assert!(root.join("target/smelt/wrap-cas").is_dir());

    fs::remove_file(artifact(&root)).unwrap();
    let second = wrap(&root, &rustc, &[]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(counter(&root), 1, "a hit must not invoke rustc");
    assert_eq!(fs::read(artifact(&root)).unwrap(), bytes);
    assert_eq!(String::from_utf8_lossy(&second.stdout), "fake-stdout 1\n");
    assert_eq!(String::from_utf8_lossy(&second.stderr), "fake-stderr 1\n");
}

#[test]
fn changed_source_content_misses() {
    let root = scratch("source");
    let src = root.join("src/lib.rs");
    fs::write(&src, "pub fn answer() -> u32 { 1 }\n").unwrap();
    let rustc = fake_rustc(&root);

    assert!(wrap(&root, &rustc, &[]).status.success());
    assert_eq!(counter(&root), 1);

    fs::write(&src, "pub fn answer() -> u32 { 42 }\n").unwrap();
    let second = wrap(&root, &rustc, &[]);
    assert!(second.status.success());
    assert_eq!(counter(&root), 2, "changed source must miss");
    assert!(String::from_utf8_lossy(&fs::read(artifact(&root)).unwrap()).contains("42"));
}

#[test]
fn changed_flag_misses_and_keeps_separate_entries() {
    let root = scratch("flag");
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 7 }\n").unwrap();
    let rustc = fake_rustc(&root);

    assert!(wrap(&root, &rustc, &[]).status.success());
    assert_eq!(counter(&root), 1);

    assert!(wrap(&root, &rustc, &["--cfg", "demo"]).status.success());
    assert_eq!(counter(&root), 2, "changed flag must miss");

    assert!(wrap(&root, &rustc, &["--cfg", "demo"]).status.success());
    assert_eq!(counter(&root), 2, "same flag set hits");
    assert!(wrap(&root, &rustc, &[]).status.success());
    assert_eq!(counter(&root), 2, "the first flag set still hits");
}

#[test]
fn failed_compile_is_not_cached_and_status_propagates() {
    let root = scratch("fail");
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 9 }\n").unwrap();
    let rustc = fake_rustc(&root);
    fs::write(root.join("fail"), "1").unwrap();

    let failed = wrap(&root, &rustc, &[]);
    assert_eq!(failed.status.code(), Some(7));
    assert_eq!(counter(&root), 1);
    assert_eq!(String::from_utf8_lossy(&failed.stderr), "fake-stderr 1\n");

    fs::remove_file(root.join("fail")).unwrap();
    let again = wrap(&root, &rustc, &[]);
    assert!(again.status.success());
    assert_eq!(counter(&root), 2, "a failed compile must not be cached");
}

#[test]
fn help_lists_the_wrap_command() {
    let output = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("wrap <rustc>"), "{text}");
}

/// Resolve a real `rustc` from the environment or `PATH`, never a hardcoded
/// toolchain path. Fails with a clear message when no compiler is reachable.
fn real_rustc() -> PathBuf {
    if let Some(rustc) = std::env::var_os("RUSTC")
        && !rustc.is_empty()
    {
        return PathBuf::from(rustc);
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let candidate = dir.join("rustc");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!("the real rustc smoke needs `rustc`: set RUSTC or put rustc on PATH");
}

#[test]
fn real_rustc_smoke() {
    let root = scratch("real");
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
    let rustc = real_rustc();
    let out_dir = root.join("target/debug/deps");
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_smelt"))
            .env("SMELT_WRAP_DEBUG", "1")
            .arg("wrap")
            .arg(&rustc)
            .args([
                "--crate-type",
                "lib",
                "--crate-name",
                "smoke",
                "--emit",
                "link,metadata",
                "--out-dir",
            ])
            .arg(&out_dir)
            .arg(root.join("src/lib.rs"))
            .output()
            .unwrap_or_else(|error| panic!("spawning smelt wrap failed: {error}"))
    };
    let first = run();
    let first_stderr = String::from_utf8_lossy(&first.stderr);
    assert!(first.status.success(), "stderr: {first_stderr}");
    assert!(
        first_stderr.contains("smelt-wrap: miss"),
        "stderr: {first_stderr}"
    );
    let names: Vec<String> = fs::read_dir(&out_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        names.iter().any(|name| name.starts_with("libsmoke")
            && Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rlib"))),
        "{names:?}"
    );
    let second = run();
    let second_stderr = String::from_utf8_lossy(&second.stderr);
    assert!(second.status.success(), "stderr: {second_stderr}");
    assert!(
        second_stderr.contains("smelt-wrap: hit"),
        "stderr: {second_stderr}"
    );
}
