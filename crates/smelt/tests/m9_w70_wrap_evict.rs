//! W70 acceptance: `SMELT_WRAP_MAX_BYTES` byte budget and LRU eviction.
//!
//! A fake rustc drives cache misses deterministically while pre-seeded entry
//! directories with known modification times stand in for older builds. The
//! wrapper must evict whole entries oldest-first, always keep the entry it
//! just wrote even when that entry alone exceeds the budget, and leave the
//! cache untouched when the budget is absent, zero or unparsable.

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
use std::time::{Duration, SystemTime};

/// One scratch workspace with a `src/lib.rs`.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-m9-w70-wrap-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

/// A deterministic fake rustc: `--version` answers without counting, every
/// compile increments `counter`, writes `artifact.txt` into `--out-dir` and
/// echoes its counter to both streams.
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
         exit 0\n",
        root = root.display()
    );
    fs::write(&script, body).unwrap();
    let mut permissions = fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).unwrap();
    script
}

/// Invoke `smelt wrap <fake-rustc>` with `SMELT_WRAP_DEBUG=1` and an optional
/// `SMELT_WRAP_MAX_BYTES` value.
fn wrap(root: &Path, rustc: &Path, budget: Option<&str>) -> Output {
    let out_dir = root.join("target/debug/deps");
    let src = root.join("src/lib.rs");
    let mut command = Command::new(env!("CARGO_BIN_EXE_smelt"));
    command
        .arg("wrap")
        .arg(rustc)
        .args(["--crate-name", "demo", "--out-dir"])
        .arg(&out_dir)
        .arg(&src)
        .env("SMELT_WRAP_DEBUG", "1")
        .env_remove("SMELT_WRAP_MAX_BYTES")
        .env_remove("CARGO_TARGET_DIR");
    if let Some(budget) = budget {
        command.env("SMELT_WRAP_MAX_BYTES", budget);
    }
    command.output().unwrap()
}

/// Seed one cache entry directory with a payload of `bytes` bytes and a
/// directory modification time `age` in the past.
fn seed(cas: &Path, name: &str, bytes: usize, age: Duration) {
    let entry = cas.join(name);
    fs::create_dir_all(entry.join("files")).unwrap();
    fs::write(entry.join("files/payload"), vec![b'x'; bytes]).unwrap();
    fs::write(entry.join("manifest"), "00 payload\n").unwrap();
    fs::write(entry.join("key"), format!("{name}\n")).unwrap();
    let modified = SystemTime::now().checked_sub(age).unwrap();
    fs::File::open(&entry)
        .unwrap()
        .set_modified(modified)
        .unwrap();
}

/// Names of the cache entry directories under `cas`.
fn entry_names(cas: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(cas)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// The one entry name that was not seeded.
fn new_entry_name(cas: &Path, seeded: &[&str]) -> String {
    let fresh: Vec<String> = entry_names(cas)
        .into_iter()
        .filter(|name| !seeded.contains(&name.as_str()))
        .collect();
    assert_eq!(fresh.len(), 1, "{fresh:?}");
    fresh.into_iter().next().unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn budget_evicts_least_recently_used_entries_and_keeps_newest() {
    let root = scratch("lru");
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 1 }\n").unwrap();
    let rustc = fake_rustc(&root);
    let cas = root.join("target/smelt/wrap-cas");
    seed(&cas, "oldest-key", 10_000, Duration::from_secs(7_200));
    seed(&cas, "middle-key", 10_000, Duration::from_secs(3_600));

    let output = wrap(&root, &rustc, Some("16000"));
    assert!(output.status.success(), "{output:?}");
    let log = stderr(&output);
    assert!(
        log.contains("smelt-wrap: evict oldest-key"),
        "oldest entry must be evicted:\n{log}"
    );
    assert!(
        !log.contains("smelt-wrap: evict middle-key"),
        "the newer seeded entry must survive:\n{log}"
    );

    let names = entry_names(&cas);
    assert!(!names.contains(&"oldest-key".to_owned()), "{names:?}");
    assert!(names.contains(&"middle-key".to_owned()), "{names:?}");
    let fresh = new_entry_name(&cas, &["oldest-key", "middle-key"]);
    assert!(cas.join(&fresh).join("manifest").is_file(), "{fresh}");
    assert!(cas.join(&fresh).join("key").is_file(), "{fresh}");
}

#[test]
fn just_written_entry_survives_even_when_alone_over_budget() {
    let root = scratch("oversize");
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 2 }\n").unwrap();
    let rustc = fake_rustc(&root);
    let cas = root.join("target/smelt/wrap-cas");
    seed(&cas, "old-a", 1_000, Duration::from_secs(7_200));
    seed(&cas, "old-b", 1_000, Duration::from_secs(3_600));

    let output = wrap(&root, &rustc, Some("1"));
    assert!(output.status.success(), "{output:?}");
    let log = stderr(&output);
    assert!(log.contains("smelt-wrap: evict old-a"), "{log}");
    assert!(log.contains("smelt-wrap: evict old-b"), "{log}");

    let names = entry_names(&cas);
    assert!(!names.contains(&"old-a".to_owned()), "{names:?}");
    assert!(!names.contains(&"old-b".to_owned()), "{names:?}");
    let fresh = new_entry_name(&cas, &["old-a", "old-b"]);
    assert!(cas.join(&fresh).join("manifest").is_file(), "{fresh}");
    assert!(cas.join(&fresh).join("files").is_dir(), "{fresh}");
}

#[test]
fn absent_budget_evicts_nothing() {
    let root = scratch("absent");
    fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 3 }\n").unwrap();
    let rustc = fake_rustc(&root);
    let cas = root.join("target/smelt/wrap-cas");
    seed(&cas, "old-a", 1_000, Duration::from_secs(7_200));
    seed(&cas, "old-b", 1_000, Duration::from_secs(3_600));

    let output = wrap(&root, &rustc, None);
    assert!(output.status.success(), "{output:?}");
    assert!(!stderr(&output).contains("smelt-wrap: evict"), "{output:?}");

    let names = entry_names(&cas);
    assert!(names.contains(&"old-a".to_owned()), "{names:?}");
    assert!(names.contains(&"old-b".to_owned()), "{names:?}");
    let fresh = new_entry_name(&cas, &["old-a", "old-b"]);
    assert!(cas.join(&fresh).join("manifest").is_file(), "{fresh}");
}

#[test]
fn zero_or_unparsable_budget_evicts_nothing() {
    for (label, budget) in [("zero", "0"), ("garbage", "not-a-number")] {
        let root = scratch(label);
        fs::write(root.join("src/lib.rs"), "pub fn answer() -> u32 { 4 }\n").unwrap();
        let rustc = fake_rustc(&root);
        let cas = root.join("target/smelt/wrap-cas");
        seed(&cas, "old-a", 1_000, Duration::from_secs(7_200));
        seed(&cas, "old-b", 1_000, Duration::from_secs(3_600));

        let output = wrap(&root, &rustc, Some(budget));
        assert!(output.status.success(), "{label}: {output:?}");
        assert!(
            !stderr(&output).contains("smelt-wrap: evict"),
            "{label}: {output:?}"
        );

        let names = entry_names(&cas);
        assert!(names.contains(&"old-a".to_owned()), "{label}: {names:?}");
        assert!(names.contains(&"old-b".to_owned()), "{label}: {names:?}");
        let fresh = new_entry_name(&cas, &["old-a", "old-b"]);
        assert!(
            cas.join(&fresh).join("manifest").is_file(),
            "{label}: {fresh}"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
