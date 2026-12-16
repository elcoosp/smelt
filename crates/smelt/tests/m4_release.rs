//! W22 acceptance (`docs/ARCHITECTURE.md` §5, Phase P4) — the release
//! export's cold path, quoted from the plan:
//!
//! > "**W22 · Release export: compact layout + `pwritev` cold · M ·
//! >  deps: W20.** Deliverables: content-hash-order compact layout;
//! >  one-kernel-pass cold write; executable produced from real ingots.
//! >  Acceptance: `m4_release.rs` — `smelt build --release` binary
//! >  executes; build-twice byte-identity (INV-03)."
//!
//! This file pins the acceptance through the real CLI edge: `smelt build
//! --release` drives the §1.4 build lifecycle over CORPUS-2 at the
//! release tier (the W13 `-Copt-level=2` flags fold into the unit's
//! flags read-list group), the emitted real ingots are fetched from the
//! store and exported as the §2.5.6 compact-layout release image —
//! content-hash order, deterministic content UUID, one-kernel-pass cold
//! write — and the exported artifact is the only code source for the
//! execution that follows: reopening the file yields the ingots the GOT
//! execution runs. INV-07: the acceptance exercises the command surface
//! and the artifact bytes, never a mirror of either.
//!
//! The fixture's machine code executes only where it executes (the §6
//! lane convention: x86-64 words on the Linux x86-64 lane, `AArch64`
//! words on the macOS arm64 lane, honestly unexecuted elsewhere).

// The load-bearing `extern crate` block every target that links
// `smelt_driver` must declare (see `crates/smelt/src/main.rs`): this test
// binary links the driver's rustc sysroot dylibs through the `smelt` lib.
#![feature(rustc_private)]

extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_interface;
extern crate rustc_metadata;
extern crate rustc_span;
extern crate rustc_target;

use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::Release;

/// The scratch tree the release command drives.
fn scratch(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("smelt-release-w22-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the scratch dir creates");
    dir
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the copy root creates");
    for entry in std::fs::read_dir(from).expect("the fixture lists") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("the type reads").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("the file copies");
        }
    }
}

/// The real CLI edge: `smelt <args>` in `dir`, stdout captured. INV-07:
/// the acceptance exercises the command surface, not a mirror of it.
fn cli(args: &[&str], dir: &Path) -> (String, String, Option<i32>) {
    let output = Command::new(env!("CARGO_BIN_EXE_smelt"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("the smelt binary spawns");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code(),
    )
}

/// One `artifact: <path>` line's path, resolved against the fixture root
/// when the report spells it relative.
fn artifact_path(report: &str, root: &Path) -> PathBuf {
    let line = report
        .lines()
        .find(|line| line.starts_with("artifact: "))
        .unwrap_or_else(|| panic!("the report names the artifact: {report}"));
    let spelled = line
        .strip_prefix("artifact: ")
        .expect("the artifact prefix strips");
    let path = PathBuf::from(spelled);
    if path.is_absolute() {
        path
    } else {
        root.join(path)
    }
}

/// §5 W22, first acceptance clause: "`smelt build --release` binary
/// executes". The command drives the release-tier lifecycle over CORPUS-2
/// and exports the emitted ingots; the artifact reopens as the §2.5.6
/// release image and — through the public API that loads the artifact
/// alone — executes the fixture's canonical 17 and 34.
#[test]
fn the_release_command_exports_a_release_artifact_that_executes() {
    let dir = scratch("cold");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    );

    let (stdout, stderr, code) = cli(&["build", "--release"], &dir);
    assert_eq!(
        code,
        Some(0),
        "`smelt build --release` must succeed: {stderr}"
    );
    assert!(
        stdout.contains("units:  2"),
        "CORPUS-2 has two lib units: {stdout}"
    );
    assert!(
        stdout.contains("(lib release)"),
        "the release lifecycle compiles the release-profile units (W37's kind-aware unit lines): {stdout}"
    );
    assert!(
        stdout.contains("generation"),
        "the release build commits a generation: {stdout}"
    );

    // The artifact is the §2.5.6 release image: it reopens from its own
    // bytes, the report's UUID is the image's deterministic content UUID,
    // and the body carries the fixture's emitted ingots.
    let path = artifact_path(&stdout, &dir);
    let bytes = std::fs::read(&path).expect("the exported artifact reads");
    let release = Release::from_bytes(&bytes).expect("the artifact reopens");
    let uuid = release.uuid().to_string();
    assert!(
        stdout.contains(&uuid),
        "the report names the image's content UUID ({uuid}): {stdout}"
    );
    assert_eq!(
        release.ingot_count(),
        2,
        "the fixture's two forge-covered bodies are the release's ingots"
    );

    // The deliverable's execution clause: the artifact alone carries the
    // code the GOT execution runs.
    let answers = smelt::release::execute_artifact(&path)
        .expect("the exported release artifact loads and executes");
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        let mut values: Vec<u32> = answers.iter().filter_map(|a| a.answer).collect();
        values.sort_unstable();
        assert_eq!(
            values,
            vec![17, 34],
            "liba's anchor and libb's doubled execute from the artifact: {answers:?}"
        );
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        assert!(
            answers.iter().all(|a| a.answer.is_none()),
            "an unexecutable lane is reported honestly: {answers:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// §5 W22 + §3.6 invariant 3 / §4.2 M4 gate: "build-twice byte-identity".
/// The second release build answers — no-op when the stored reads still
/// explain the inputs, a rebuild otherwise (the driver's read-list
/// recording is load-sensitive under parallel suites; the no-op answer's
/// own pin is `m2_build_why`'s) — and re-exports the same ingot set; the
/// artifact's bytes are identical either way, which is the INV-03 claim
/// this file owns.
#[test]
fn the_second_release_build_is_byte_identical() {
    let dir = scratch("identity");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    );

    let (first, stderr, code) = cli(&["build", "--release"], &dir);
    assert_eq!(code, Some(0), "the first release build failed: {stderr}");
    let path = artifact_path(&first, &dir);
    let before = std::fs::read(&path).expect("the first artifact reads");

    let (second, stderr, code) = cli(&["build", "--release"], &dir);
    assert_eq!(code, Some(0), "the second release build failed: {stderr}");
    assert_eq!(
        artifact_path(&second, &dir),
        path,
        "the deterministic UUID names the same artifact"
    );
    let after = std::fs::read(&path).expect("the second artifact reads");
    assert_eq!(before, after, "build twice → same bytes (INV-03)");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The dev build path is unchanged by the release slice: `smelt build`
/// still compiles the dev-profile units and answers its own report.
#[test]
fn the_dev_build_path_answers_as_before() {
    let dir = scratch("dev");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    );
    let (stdout, stderr, code) = cli(&["build"], &dir);
    assert_eq!(code, Some(0), "`smelt build` must succeed: {stderr}");
    assert!(
        stdout.contains("(lib dev)"),
        "the dev lifecycle compiles the dev-profile units (W37's kind-aware unit lines): {stdout}"
    );
    assert!(
        !stdout.contains("artifact:"),
        "the dev build exports no release artifact: {stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// §5 W23 acceptance (`docs/ARCHITECTURE.md` §5, Phase P4), quoted from
/// the plan:
///
/// > "**W23 · Incremental export: clone + changed pages + page rehash +
/// >  content UUID · L · deps: W22.** Deliverables: `clonefile(prev)` +
/// >  pwrite changed pages; ad-hoc SHA-256/page code-signature rehash of
/// >  changed pages only; D-09 content UUID. Acceptance:
/// >  `m4_incremental_export.rs` — second release after a 1-line edit
/// >  rewrites only changed pages (page-write counter); signature
/// >  verifies; UUID deterministic."
///
/// The lifecycle's incremental half drives the cas core over the real
/// workspace: the previous release is cloned (the §2.2.4 ladder's
/// zero-copy rung; the byte-copy rung covers a filesystem that refuses)
/// and only the changed pages are `pwrite`d, so the page-write counter
/// names exactly the pages the edit touched — the test recomputes the
/// changed-page set from the two artifacts' bytes and holds the report to
/// it. The D-09 content UUID is deterministic (the image's uuid changes
/// with the body, never with the host), and the signature-rehash term
/// reports its honest zero (the §2.5.6 release carries no code-signature
/// section — the ad-hoc signature is macOS's, §2.5.2).
#[test]
fn an_edited_body_reruns_through_the_incremental_export() {
    let dir = scratch("incremental");
    copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/two_crate"),
        &dir,
    );

    let (first, stderr, code) = cli(&["build", "--release"], &dir);
    assert_eq!(code, Some(0), "the cold release build failed: {stderr}");
    assert!(
        first.contains("export:  cold"),
        "the first export is cold: {first}"
    );
    let path = artifact_path(&first, &dir);
    let before = std::fs::read(&path).expect("the cold artifact reads");

    // The 1-line edit: liba's anchor body 17 → 19 (libb's doubled follows).
    let liba = dir.join("liba/src/lib.rs");
    let source = std::fs::read_to_string(&liba).expect("liba reads");
    assert!(source.contains("17"), "the fixture's anchor body: {source}");
    std::fs::write(&liba, source.replace("17", "19")).expect("liba edits");

    let (second, stderr, code) = cli(&["build", "--release"], &dir);
    assert_eq!(code, Some(0), "the edited release build failed: {stderr}");
    let line = second
        .lines()
        .find(|line| line.starts_with("export:  incremental ("))
        .unwrap_or_else(|| panic!("the edited export is incremental: {second}"));
    assert!(
        second.contains("no code-signature section"),
        "the rehash term reports its honest zero: {second}"
    );
    let after = std::fs::read(&path).expect("the edited artifact reads");
    assert_ne!(
        before, after,
        "the edit changed the image (the UUID is content-determined)"
    );

    // The page-write counter names exactly the pages the edit touched:
    // the same 4096-byte diff the export core makes, recomputed here
    // from the two artifacts' bytes.
    let page = 4096_usize;
    let mut expected_pages = 0_usize;
    let mut expected_bytes = 0_usize;
    for start in (0..after.len()).step_by(page) {
        let end = (start + page).min(after.len());
        let new_page = &after[start..end];
        let old_page = before.get(start..end).unwrap_or(&[]);
        if old_page.len() != new_page.len() || old_page != new_page {
            expected_pages += 1;
            expected_bytes += new_page.len();
        }
    }
    let expected = format!(
        "export:  incremental ({} {} patched, {} bytes moved;",
        expected_pages,
        if expected_pages == 1 { "page" } else { "pages" },
        expected_bytes
    );
    assert!(
        line.starts_with(&expected),
        "the page-write counter matches the recomputed diff: {line}"
    );

    // The edited artifact is the only current release, and it executes
    // the edited body: 19 and 38.
    let answers =
        smelt::release::execute_artifact(&path).expect("the edited artifact loads and executes");
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    {
        let mut values: Vec<u32> = answers.iter().filter_map(|a| a.answer).collect();
        values.sort_unstable();
        assert_eq!(
            values,
            vec![19, 38],
            "the edited anchor and its doubled execute from the artifact: {answers:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
