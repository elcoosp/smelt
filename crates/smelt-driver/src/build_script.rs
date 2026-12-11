//! The build-script execution half (§3.2): the driver compiles the real
//! `build.rs` to a host binary, spawns it as a real sandboxed process,
//! parses its `cargo:` directives, and keys the run and its `OUT_DIR`
//! through [`smelt_cas::drive_rerun`] — the sans-IO decision core this
//! module wraps with the real I/O edge §3.2 assigns to the driver.
//!
//! §3.2 "`build.rs` scripts" of `docs/ARCHITECTURE.md`:
//!
//! > "Run sandboxed; the files/env they declare (`cargo:rerun-if-changed`,
//! >  `cargo:rerun-if-env-changed`) are keyed. Outputs cached by content.
//! >  The script's `OUT_DIR` contents join the key of the crate that reads
//! >  them."
//!
//! The cas core ([`smelt_cas::drive_rerun`]) decides rerun-or-reuse from the
//! declared inputs against the prior run's stored declarations; this module
//! is the real noun that core was waiting for — the spawned process whose
//! stdout carries the declarations, and the `OUT_DIR` whose contents land in
//! the CAS. The placement is §0's "wrap the existing core, add the real I/O
//! edge": execution lives in the driver, storage and keying reuse `smelt-cas`.
//!
//! The `OUT_DIR` join is folded into the reading lib unit's key through the
//! `Source` read-list group (the §1.4 groups `smelt why` diffs): a synthetic
//! source entry whose content is the `OUT_DIR` digest. A rebuilt `OUT_DIR`
//! moves that entry and forces the reader; a byte-identical one does not.
//! [`smelt_cas::join_out_dir`] is the documented keying function the digest
//! feeds (carried as [`BuildScriptRun::reader_key`]), and the
//! [`smelt_cas::RerunViolation::UnjoinedOutDir`] plant is the INV-01 control:
//! a reader keyed without the join misses an input it reads.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use smelt_cas::{
    FileStore, Graph, Group, Key, MappedStore, ReadList, RerunOp, RerunViolation, Store, Tag, Unit,
    drive_rerun, join_out_dir,
};

use crate::pool::{DriverError, io_error};

/// The domain label the per-package build-script prior record is stored
/// under, so the fixed-address pointer to "this package's last run" can
/// never alias a blob, rerun key, or generation record.
const PRIOR_LABEL: &str = "smelt rerun prior 1";

/// The domain label the `OUT_DIR` digest is hashed under, so a reader key
/// built from it can never alias a unit key or a rerun key.
const OUT_DIR_LABEL: &str = "smelt outdir 1";

/// The fixed-address key the prior build-script run for `(root, package)`
/// lives under — the pointer the next build loads to feed [`drive_rerun`]'s
/// `prior` and to reuse a cached `OUT_DIR` without re-spawning the script.
#[must_use]
pub(crate) fn prior_key(root: &Path, package: &str) -> Key {
    Key::domain(
        PRIOR_LABEL,
        &[root.as_os_str().as_encoded_bytes(), package.as_bytes()],
    )
}

/// The `OUT_DIR` digest: [`Key::domain`] over the `OUT_DIR`'s files sorted
/// by name, so a rebuilt `OUT_DIR` (a changed or added file) moves the
/// digest and a byte-identical one does not. The digest is the value the
/// `OUT_DIR` join folds into the reader's key ([`join_out_dir`], §3.2).
#[must_use]
fn out_dir_digest(files: &[(String, Key)]) -> Key {
    let mut sorted: Vec<&(String, Key)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut parts: Vec<&[u8]> = Vec::with_capacity(sorted.len() * 2);
    for (name, key) in &sorted {
        parts.push(name.as_bytes());
        parts.push(key.as_bytes());
    }
    Key::domain(OUT_DIR_LABEL, &parts)
}

/// One build-script run's harvest: whether the script re-spawned, the
/// `OUT_DIR` digest that joins the reader's key, the canonical joined
/// reader key, the generated files the reader's VFS serves, and any
/// violations the [`drive_rerun`] oracle raised.
#[derive(Clone, Debug)]
pub(crate) struct BuildScriptRun {
    /// Whether the script was re-spawned this build (`false` on a cache hit:
    /// the prior `OUT_DIR` was reused from the CAS without spawning).
    pub reran: bool,
    /// The `OUT_DIR` digest — the value [`join_out_dir`] folds into the
    /// reader's key (§3.2).
    pub out_dir_digest: Key,
    /// The canonical joined reader key: [`join_out_dir`]`(unit.key, digest)`.
    /// The read-list `Source` entry is its expression in the group `smelt why`
    /// diffs; this is the documented key §3.2 names.
    pub reader_key: Key,
    /// The `OUT_DIR` files the reader's VFS serves, under canonical names
    /// (`<package>/OUT_DIR/<name>` → content key), so a reader that
    /// `include!`s a generated file compiles against the real bytes.
    pub generated: Vec<(PathBuf, Key)>,
    /// The violations the [`drive_rerun`] oracle raised this run.
    pub violations: Vec<RerunViolation>,
}

/// One parsed `cargo:` directive the build script printed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Directive {
    /// `cargo:rerun-if-changed=<path>` — a file whose change re-runs the script.
    RerunIfChanged(String),
    /// `cargo:rerun-if-env-changed=<name>` — an env value whose change re-runs.
    RerunIfEnvChanged(String),
}

impl Directive {
    /// The numeric kind a stored directive carries (1 = rerun-if-changed,
    /// 2 = rerun-if-env-changed).
    fn code(&self) -> u8 {
        match self {
            Self::RerunIfChanged(_) => 1,
            Self::RerunIfEnvChanged(_) => 2,
        }
    }

    /// Inverse of [`code`](Self::code).
    fn from_code(code: u8, name: String) -> Option<Self> {
        match code {
            1 => Some(Self::RerunIfChanged(name)),
            2 => Some(Self::RerunIfEnvChanged(name)),
            _ => None,
        }
    }
}

/// The prior run the records store holds: the directives (so the next build
/// can re-probe the declared files at their current content), the declared
/// `ReadList` (the stored keys the decision diffs against), the `OUT_DIR`
/// files (so a cache hit restores the reader's VFS without re-spawning), and
/// the `OUT_DIR` digest.
#[derive(Clone, Debug)]
struct PriorRun {
    directives: Vec<Directive>,
    declared: ReadList,
    out_dir_files: Vec<(String, Key)>,
    out_dir_digest: Key,
}

impl PriorRun {
    /// Encode for the records store: length-framed, deterministic.
    fn encode(&self) -> Vec<u8> {
        let mut wire = Vec::new();
        wire.extend_from_slice(&(self.directives.len() as u64).to_le_bytes());
        for directive in &self.directives {
            wire.push(directive.code());
            wire.extend_from_slice(&(directive_name(directive).len() as u64).to_le_bytes());
            wire.extend_from_slice(directive_name(directive).as_bytes());
        }
        let reads = self.declared.encode();
        wire.extend_from_slice(&(reads.len() as u64).to_le_bytes());
        wire.extend_from_slice(&reads);
        wire.extend_from_slice(&(self.out_dir_files.len() as u64).to_le_bytes());
        for (name, key) in &self.out_dir_files {
            wire.extend_from_slice(&(name.len() as u64).to_le_bytes());
            wire.extend_from_slice(name.as_bytes());
            wire.extend_from_slice(key.as_bytes());
        }
        wire.extend_from_slice(self.out_dir_digest.as_bytes());
        wire
    }

    /// Decode the prior record's bytes.
    ///
    /// # Errors
    ///
    /// Returns [`DriverError::Io`] when the framing is corrupt.
    fn decode(bytes: &[u8]) -> Result<Self, DriverError> {
        let mut cursor = 0_usize;
        let dir_count = usize::try_from(read_u64(bytes, &mut cursor)?)
            .map_err(|_| DriverError::Io("a prior directive count overflowed".to_owned()))?;
        let mut directives = Vec::with_capacity(dir_count);
        for _ in 0..dir_count {
            let kind = read_raw(bytes, &mut cursor, 1)?[0];
            let name_len = usize::try_from(read_u64(bytes, &mut cursor)?)
                .map_err(|_| DriverError::Io("a prior name length overflowed".to_owned()))?;
            let name_bytes = read_raw(bytes, &mut cursor, name_len)?;
            let name = String::from_utf8(name_bytes.to_vec())
                .map_err(|_| DriverError::Io("a prior directive name was not UTF-8".to_owned()))?;
            let directive = Directive::from_code(kind, name)
                .ok_or_else(|| DriverError::Io("a prior directive kind is unknown".to_owned()))?;
            directives.push(directive);
        }
        let read_len = usize::try_from(read_u64(bytes, &mut cursor)?)
            .map_err(|_| DriverError::Io("a prior read-list length overflowed".to_owned()))?;
        let read_bytes = read_raw(bytes, &mut cursor, read_len)?;
        let declared = ReadList::decode(read_bytes).map_err(|error| {
            DriverError::Io(format!("a prior read-list failed to decode: {error}"))
        })?;
        let file_count = usize::try_from(read_u64(bytes, &mut cursor)?)
            .map_err(|_| DriverError::Io("a prior file count overflowed".to_owned()))?;
        let mut out_dir_files = Vec::with_capacity(file_count);
        for _ in 0..file_count {
            let name_len = usize::try_from(read_u64(bytes, &mut cursor)?)
                .map_err(|_| DriverError::Io("a prior name length overflowed".to_owned()))?;
            let name_bytes = read_raw(bytes, &mut cursor, name_len)?;
            let name = String::from_utf8(name_bytes.to_vec())
                .map_err(|_| DriverError::Io("a prior file name was not UTF-8".to_owned()))?;
            let key_bytes = read_raw(bytes, &mut cursor, 32)?;
            let key = Key::from_bytes(
                key_bytes
                    .try_into()
                    .map_err(|_| DriverError::Io("a prior key did not fit".to_owned()))?,
            );
            out_dir_files.push((name, key));
        }
        let digest_bytes = read_raw(bytes, &mut cursor, 32)?;
        let out_dir_digest = Key::from_bytes(
            digest_bytes
                .try_into()
                .map_err(|_| DriverError::Io("a prior digest did not fit".to_owned()))?,
        );
        Ok(Self {
            directives,
            declared,
            out_dir_files,
            out_dir_digest,
        })
    }
}

/// The name a directive carries (the path or env name).
fn directive_name(directive: &Directive) -> &str {
    match directive {
        Directive::RerunIfChanged(name) | Directive::RerunIfEnvChanged(name) => name,
    }
}

fn read_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, DriverError> {
    if bytes.len() < *cursor + 8 {
        return Err(DriverError::Io("a prior record ended mid-field".to_owned()));
    }
    let mut raw = [0_u8; 8];
    raw.copy_from_slice(&bytes[*cursor..*cursor + 8]);
    *cursor += 8;
    Ok(u64::from_le_bytes(raw))
}

fn read_raw<'a>(bytes: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], DriverError> {
    if bytes.len() < *cursor + len {
        return Err(DriverError::Io("a prior record ended mid-field".to_owned()));
    }
    let raw = &bytes[*cursor..*cursor + len];
    *cursor += len;
    Ok(raw)
}

/// The path a package's build script lives at (cargo's default: `build.rs`
/// at the package root). The driver recognizes a build script by probing
/// this path — the real cargo behavior, since a manifest need not declare
/// `build = "build.rs"` for the default to take effect.
#[must_use]
fn build_script_path(root: &Path, package: &str) -> PathBuf {
    root.join(package).join("build.rs")
}

/// Locate `rustc`: the `RUSTC` env var cargo sets, then `rustc` on `PATH`.
fn rustc_binary() -> String {
    std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned())
}

/// Compile a package's `build.rs` to a host binary with real `rustc`
/// (§3.2: "Run sandboxed" — the binary the sandbox spawns). Returns the
/// compiled binary's path.
///
/// # Errors
///
/// Returns [`DriverError::Worker`] when `rustc` rejects the compile, and
/// [`DriverError::Io`] when the binary is not produced.
fn compile_build_script(
    root: &Path,
    package: &str,
    bin_dir: &Path,
) -> Result<PathBuf, DriverError> {
    let source = build_script_path(root, package);
    fs::create_dir_all(bin_dir)
        .map_err(|error| io_error("the build-script bin dir failed", &error))?;
    let stem = format!("{}_build", package.replace('-', "_"));
    let bin = bin_dir.join(&stem);
    let output = Command::new(rustc_binary())
        .arg("--edition=2021")
        .arg("--crate-name")
        .arg(&stem)
        .arg("--crate-type")
        .arg("bin")
        .arg("--out-dir")
        .arg(bin_dir)
        .arg(&source)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| io_error("the build-script compile failed to spawn rustc", &error))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(DriverError::Worker(format!(
            "the build script `{package}` failed to compile: {stderr}"
        )));
    }
    if !bin.is_file() {
        return Err(DriverError::Io(format!(
            "the build script `{package}` compiled but produced no binary at {}",
            bin.display()
        )));
    }
    Ok(bin)
}

/// Parse the `cargo:` directives from a build script's stdout. Each directive
/// is one `cargo:<kind>=<value>` line; non-directive lines (the script's
/// ordinary output) are ignored.
fn parse_directives(stdout: &str) -> Vec<Directive> {
    let mut directives = Vec::new();
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix("cargo:") else {
            continue;
        };
        if let Some(path) = rest.strip_prefix("rerun-if-changed=") {
            directives.push(Directive::RerunIfChanged(path.to_owned()));
        } else if let Some(name) = rest.strip_prefix("rerun-if-env-changed=") {
            directives.push(Directive::RerunIfEnvChanged(name.to_owned()));
        }
    }
    directives
}

/// The declared `ReadList` a set of directives + the script's inputs build:
/// each `rerun-if-changed` file's content key under [`Group::Source`], each
/// `rerun-if-env-changed` value under [`Group::Env`]. A file that does not
/// exist is keyed from its absence (a stable zero), so a later appearance
/// moves the key.
fn declared_read_list(root: &Path, package: &str, directives: &[Directive]) -> ReadList {
    let manifest_dir = root.join(package);
    let mut declared = ReadList::new();
    for directive in directives {
        match directive {
            Directive::RerunIfChanged(path) => {
                let resolved = manifest_dir.join(path);
                let bytes = fs::read(&resolved).unwrap_or_default();
                declared.push(Group::Source, Key::of(&bytes));
            }
            Directive::RerunIfEnvChanged(name) => {
                let value = std::env::var(name).unwrap_or_default();
                declared.push(Group::Env, Key::of(value.as_bytes()));
            }
        }
    }
    declared
}

/// Spawn the compiled build-script binary as a real sandboxed process
/// (§3.2: "Run sandboxed"): a restricted env (`OUT_DIR`,
/// `CARGO_MANIFEST_DIR`, and `PATH` so the script can find tools), captured
/// stdout, and the `OUT_DIR` the script writes its generated files into.
/// Returns the script's stdout (the `cargo:` directives ride in it).
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the spawn fails, and [`DriverError::Worker`]
/// when the script exits nonzero.
fn spawn_build_script(
    bin: &Path,
    out_dir: &Path,
    manifest_dir: &Path,
) -> Result<String, DriverError> {
    fs::create_dir_all(out_dir)
        .map_err(|error| io_error("the build-script OUT_DIR failed", &error))?;
    let output = Command::new(bin)
        .env_clear()
        .env("OUT_DIR", out_dir)
        .env("CARGO_MANIFEST_DIR", manifest_dir)
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .current_dir(manifest_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| io_error("the build script failed to spawn", &error))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(DriverError::Worker(format!(
            "the build script exited {}: {stderr}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Read the `OUT_DIR`'s files into `(name, content_key)` pairs and ingest
/// each into the shared arena under its content key (§3.2: "Outputs cached by
/// content"). The arena is content-addressed, so a byte-identical `OUT_DIR`
/// reuses every record.
fn harvest_out_dir(
    arena: &mut MappedStore,
    out_dir: &Path,
) -> Result<Vec<(String, Key)>, DriverError> {
    let mut files = Vec::new();
    let read_dir = fs::read_dir(out_dir)
        .map_err(|error| io_error("the build-script OUT_DIR is unreadable", &error))?;
    for entry in read_dir {
        let entry =
            entry.map_err(|error| io_error("the build-script OUT_DIR entry failed", &error))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let mut bytes = Vec::new();
        let mut file = fs::File::open(&path)
            .map_err(|error| io_error("a build-script output failed to open", &error))?;
        file.read_to_end(&mut bytes)
            .map_err(|error| io_error("a build-script output failed to read", &error))?;
        let key = Key::of(&bytes);
        if !arena.contains(&key)? {
            arena.insert(key, Tag::Blob.pack(false), &bytes)?;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| DriverError::Io("a build-script output name was not UTF-8".to_owned()))?
            .to_owned();
        files.push((name, key));
    }
    Ok(files)
}

/// Run the build scripts of every lib unit whose package carries one, and
/// return the per-unit harvest keyed by lib-unit index. A unit whose package
/// has no `build.rs` is absent from the map.
///
/// The decision layer is [`drive_rerun`]: the prior run's stored declarations
/// (loaded from the records store under [`prior_key`]) are diffed against the
/// current declared inputs (the prior's directives re-probed at their current
/// content) to decide rerun-or-reuse. A rerun re-spawns the real script and
/// re-harvests the `OUT_DIR`; a cache hit reuses the prior `OUT_DIR`'s
/// content keys (the blobs persist in the arena) without spawning. The
/// `OUT_DIR` digest joins the reader's key through the `Source` group (the
/// caller folds [`BuildScriptRun::out_dir_digest`] in).
///
/// # Errors
///
/// Returns [`DriverError::Worker`] when a build script fails to compile or
/// exits nonzero, and [`DriverError::Io`] for storage failures.
pub(crate) fn run_build_scripts(
    arena: &mut MappedStore,
    records: &mut FileStore,
    root: &Path,
    graph: &Graph,
    lib_units: &[usize],
    build_dir: &Path,
) -> Result<BTreeMap<usize, BuildScriptRun>, DriverError> {
    let units = graph.units();
    let mut runs = BTreeMap::new();
    for &index in lib_units {
        let unit: &Unit = &units[index];
        let script_path = build_script_path(root, &unit.package);
        if !script_path.is_file() {
            continue;
        }
        let run = drive_one_build_script(arena, records, root, unit, build_dir)?;
        runs.insert(index, run);
    }
    Ok(runs)
}

/// Drive one package's build script: load the prior, decide rerun-or-reuse
/// through [`drive_rerun`], spawn the real script on a rerun, harvest the
/// `OUT_DIR`, store the new prior, and report the violations.
fn drive_one_build_script(
    arena: &mut MappedStore,
    records: &mut FileStore,
    root: &Path,
    unit: &Unit,
    build_dir: &Path,
) -> Result<BuildScriptRun, DriverError> {
    let script_bytes = fs::read(build_script_path(root, &unit.package))
        .map_err(|error| io_error("the build script is unreadable", &error))?;
    let script_key = Key::of(&script_bytes);
    if !arena.contains(&script_key)? {
        arena.insert(script_key, Tag::Blob.pack(false), &script_bytes)?;
    }

    let prior_key = prior_key(root, &unit.package);
    let prior = load_prior(records, &prior_key)?;

    // The decision: the prior's declared inputs, re-probed at their current
    // content, against the stored declarations. A first run has no prior and
    // reruns unconditionally.
    let current_declared = match &prior {
        Some(prior) => declared_read_list(root, &unit.package, &prior.directives),
        None => ReadList::new(),
    };
    let prior_out_dir = prior
        .as_ref()
        .map_or(Key::of(&[]), |prior| prior.out_dir_digest);
    let op = RerunOp {
        script: script_key,
        unit: unit.key,
        prior: prior.as_ref().map(|prior| prior.declared.clone()),
        declared: current_declared,
        out_dir: prior_out_dir,
        stale: false,
        joined: true,
    };
    let report = drive_rerun(&op);

    let (reran, directives, out_dir_files, out_dir_digest, declared) = if report.rerun {
        // The real spawn: compile the script to a host binary and run it.
        let package_dir = build_dir.join(&unit.package);
        let bin = compile_build_script(root, &unit.package, &package_dir)?;
        let out_dir = package_dir.join("out");
        let manifest_dir = root.join(&unit.package);
        let stdout = spawn_build_script(&bin, &out_dir, &manifest_dir)?;
        let directives = parse_directives(&stdout);
        let declared = declared_read_list(root, &unit.package, &directives);
        let out_dir_files = harvest_out_dir(arena, &out_dir)?;
        let digest = out_dir_digest(&out_dir_files);
        (true, directives, out_dir_files, digest, declared)
    } else {
        // Cache hit: reuse the prior OUT_DIR's content keys (the blobs persist
        // in the arena) without re-spawning the script.
        let prior = prior.expect("a cache hit implies a prior run exists");
        (
            false,
            prior.directives.clone(),
            prior.out_dir_files.clone(),
            prior.out_dir_digest,
            prior.declared.clone(),
        )
    };

    let new_prior = PriorRun {
        directives: directives.clone(),
        declared: declared.clone(),
        out_dir_files: out_dir_files.clone(),
        out_dir_digest,
    };
    records.insert(prior_key, Tag::Manifest.pack(false), &new_prior.encode())?;

    let reader_key = join_out_dir(&unit.key, &out_dir_digest);

    // The generated files the reader's VFS serves: every OUT_DIR file under
    // `<package>/src/<name>`, so a reader that `include!`s a generated file
    // compiles against the real bytes the script wrote (the canonical src/
    // spelling the VFS serves, avoiding a checkout-absolute `OUT_DIR` path
    // the worker's compile-time `env!` could not read).
    let generated = out_dir_files
        .iter()
        .map(|(name, key)| {
            let path = Path::new(&unit.package).join("src").join(name);
            (path, *key)
        })
        .collect();

    Ok(BuildScriptRun {
        reran,
        out_dir_digest,
        reader_key,
        generated,
        violations: report.violations,
    })
}

/// Load the prior build-script run for `key`, if the records store holds one.
fn load_prior(records: &mut FileStore, key: &Key) -> Result<Option<PriorRun>, DriverError> {
    match records.get(key)? {
        Some((_, bytes)) => Ok(Some(PriorRun::decode(&bytes)?)),
        None => Ok(None),
    }
}

/// The `OUT_DIR` join folded into the reader's `Source` group: a synthetic
/// source entry whose content is the `OUT_DIR` digest, so a rebuilt `OUT_DIR`
/// moves the reader's read-list and a byte-identical one does not. The entry
/// is content-addressed (its key is the BLAKE3 of the digest bytes), so the
/// arena stores it as a real blob and the reuse decision diffs it like any
/// source. [`join_out_dir`] is the documented keying function this expresses
/// through the read-list mechanism §1.4 already keys on.
///
/// Returns `(canonical_path, content_key, bytes)` to insert into the arena
/// and append to the reader's source table.
#[must_use]
pub(crate) fn out_dir_join(unit: &Unit, digest: Key) -> (PathBuf, Key, Vec<u8>) {
    let bytes = digest.as_bytes().to_vec();
    let key = Key::of(&bytes);
    let path = Path::new(&unit.package).join("OUT_DIR.digest");
    (path, key, bytes)
}

#[cfg(test)]
mod tests {
    use super::{Directive, out_dir_digest, out_dir_join, parse_directives};
    use smelt_cas::{Group, Key, ReadList, Unit};
    use smelt_cas::{Profile, TargetKind};
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn directives_parse_from_stdout() {
        let stdout = "ordinary build output\ncargo:rerun-if-changed=input.txt\ncargo:rerun-if-env-changed=SMELT_FEATURE\ncargo:rustc-cfg=feature_x\n";
        let directives = parse_directives(stdout);
        assert_eq!(
            directives,
            [
                Directive::RerunIfChanged("input.txt".to_owned()),
                Directive::RerunIfEnvChanged("SMELT_FEATURE".to_owned()),
            ]
        );
    }

    #[test]
    fn out_dir_digest_moves_on_a_changed_file() {
        let files = vec![("gen.rs".to_owned(), Key::of(b"pub const G: u32 = 7;\n"))];
        let first = out_dir_digest(&files);
        let moved = out_dir_digest(&[("gen.rs".to_owned(), Key::of(b"pub const G: u32 = 8;\n"))]);
        assert_ne!(first, moved, "a changed OUT_DIR file moves the digest");
        let added = out_dir_digest(&[
            ("stamp.txt".to_owned(), Key::of(b"x")),
            ("gen.rs".to_owned(), Key::of(b"pub const G: u32 = 7;\n")),
        ]);
        assert_ne!(first, added, "an added file moves the digest");
        assert_eq!(
            out_dir_digest(&files),
            out_dir_digest(&files),
            "the same files hash stably"
        );
    }

    #[test]
    fn the_join_entry_is_content_addressed() {
        let unit = reader_unit();
        let digest = Key::of(b"out dir bytes");
        let (_path, key, bytes) = out_dir_join(&unit, digest);
        assert_eq!(key, Key::of(&bytes), "the join entry is content-addressed");
    }

    #[test]
    fn a_declared_read_list_keys_files_and_env() {
        let dir = tempfile_dir();
        fs::create_dir_all(dir.join("pkg")).unwrap();
        fs::write(dir.join("pkg/input.txt"), b"hello").unwrap();
        let directives = [
            Directive::RerunIfChanged("input.txt".to_owned()),
            Directive::RerunIfEnvChanged("ABSENT_ENV".to_owned()),
        ];
        let list = super::declared_read_list(&dir, "pkg", &directives);
        let mut expected = ReadList::new();
        expected.push(Group::Source, Key::of(b"hello"));
        expected.push(Group::Env, Key::of(b""));
        assert_eq!(list.key(), expected.key());
        fs::remove_dir_all(&dir).ok();
    }

    fn reader_unit() -> Unit {
        Unit {
            package: "reader".to_owned(),
            version: "0.0.0".to_owned(),
            profile: Profile::Dev,
            kind: TargetKind::Lib,
            name: "reader".to_owned(),
            features: BTreeSet::new(),
            key: Key::of(b"reader unit"),
            deps: Vec::new(),
        }
    }

    fn tempfile_dir() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("smelt-build-script-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }
}
