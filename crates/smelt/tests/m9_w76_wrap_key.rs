//! W76 acceptance: the wrap key covers `-L` library files and cfg values.
//!
//! A deterministic fake rustc (same harness shape as `m9_w61_wrap`) counts
//! invocations, so a hit is proven by the counter staying put. Changing a
//! linkable file inside a `-L` directory or a `--cfg`/`--check-cfg` value
//! must miss; an unchanged invocation must hit and a missing `-L` directory
//! must be keyed by a marker without failing.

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
    dir.push(format!(
        "smelt-m9-w76-wrap-key-{name}-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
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

#[test]
fn changed_library_file_under_search_path_misses() {
    let root = scratch("libpath");
    let libs = root.join("libs");
    fs::create_dir_all(&libs).unwrap();
    let lib = libs.join("libdemo.rlib");
    fs::write(&lib, b"rlib-v1").unwrap();
    let rustc = fake_rustc(&root);
    let extra = ["-L", libs.to_str().unwrap()];

    assert!(wrap(&root, &rustc, &extra).status.success());
    assert_eq!(counter(&root), 1);
    assert!(wrap(&root, &rustc, &extra).status.success());
    assert_eq!(counter(&root), 1, "unchanged invocation must hit");

    fs::write(&lib, b"rlib-v2").unwrap();
    let changed = wrap(&root, &rustc, &extra);
    assert!(changed.status.success());
    assert_eq!(counter(&root), 2, "changed library file must miss");

    fs::write(&lib, b"rlib-v3").unwrap();
    assert!(wrap(&root, &rustc, &extra).status.success());
    assert_eq!(counter(&root), 3, "second library change must miss");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn changed_cfg_value_misses() {
    let root = scratch("cfg");
    let rustc = fake_rustc(&root);

    assert!(
        wrap(&root, &rustc, &["--cfg", "feature=\"alpha\""])
            .status
            .success()
    );
    assert_eq!(counter(&root), 1);
    assert!(
        wrap(&root, &rustc, &["--cfg", "feature=\"alpha\""])
            .status
            .success()
    );
    assert_eq!(counter(&root), 1, "unchanged cfg must hit");

    let changed = wrap(&root, &rustc, &["--cfg", "feature=\"beta\""]);
    assert!(changed.status.success());
    assert_eq!(counter(&root), 2, "changed --cfg value must miss");

    let check = wrap(
        &root,
        &rustc,
        &["--check-cfg", "cfg(feature, values(\"alpha\",\"beta\"))"],
    );
    assert!(check.status.success());
    assert_eq!(counter(&root), 3, "added --check-cfg must miss");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unchanged_invocation_hits_and_missing_search_path_is_honest() {
    let root = scratch("stable");
    let missing = root.join("no-such-libs");
    let rustc = fake_rustc(&root);
    let extra = ["-L", missing.to_str().unwrap()];

    let first = wrap(&root, &rustc, &extra);
    assert!(first.status.success());
    assert_eq!(counter(&root), 1);

    let second = wrap(&root, &rustc, &extra);
    assert!(second.status.success());
    assert_eq!(
        counter(&root),
        1,
        "unchanged invocation with absent -L must hit"
    );

    let out_dir = root.join("target/debug/deps");
    fs::create_dir_all(&missing).unwrap();
    fs::write(missing.join("libnew.rlib"), b"rlib-added").unwrap();
    let third = wrap(&root, &rustc, &extra);
    assert!(third.status.success());
    assert_eq!(
        counter(&root),
        2,
        "a new library must miss the absent-dir entry"
    );
    assert!(out_dir.is_dir());

    let _ = fs::remove_dir_all(&root);
}
