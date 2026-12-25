//! `smelt wrap` — the `RUSTC_WRAPPER` cache mode (W61).
//!
//! Cargo invokes a `RUSTC_WRAPPER` as `<wrapper> <rustc-path> <rustc-args...>`,
//! so `smelt wrap <rustc> <args...>` runs the real compiler once per distinct
//! key and replays the recorded output files, stdout, stderr and exit status
//! on a hit. The cache lives under the checkout's target directory:
//! `target/smelt/wrap-cas/<blake3-key>/`.
//!
//! # What the key covers
//!
//! * the key format tag, so an entry written by an older scheme never matches;
//! * the rustc `--version` output;
//! * the full argument vector after the rustc path, length-prefixed;
//! * every `.rs` file in the directory tree of the crate root (the last
//!   positional `.rs` file argument), keyed by its path relative to that
//!   directory and its content hash;
//! * every `--extern` path: its path plus the content hash of the file it
//!   names (or a missing marker);
//! * every `-L` search directory: the name plus content hash of each regular
//!   linkable library file directly inside it (or a missing marker when the
//!   directory does not exist), keyed without the directory's absolute path;
//! * the values of `--cfg` and `--check-cfg`, sorted and tagged, so a cfg
//!   change misses even though no source byte changed;
//! * the environment variables `CARGO_*`, `OUT_DIR`, `RUSTC_BOOTSTRAP`,
//!   `RUSTFLAGS` and `SOURCE_DATE_EPOCH`.
//!
//! # What the key does NOT cover
//!
//! * files read by `include_str!`/`include!`/`include_bytes!` that are not
//!   `.rs` files inside the crate root's directory tree;
//! * modules reached through `#[path = ...]` outside that tree;
//! * non-library files inside `-L` directories, and library files in
//!   subdirectories of a `-L` directory;
//! * `-C incremental` state or any other state outside the keyed inputs;
//! * environment variables outside the list above (for example `PATH`,
//!   `HOME`, locale settings).
//!
//! A key mismatch only costs a miss; the cache never serves an output it
//! cannot prove was produced for the same key, and it never caches a failed
//! compile. Any I/O failure on the cache side falls back to running rustc
//! directly.
//!
//! # Integrity
//!
//! The manifest records each cached output's blake3 hash alongside its name
//! (`<hex> <name>` per line), and the entry's `key` file must match the
//! invocation's key. Before a hit is served every cached file is read back
//! and re-hashed; any missing file, hash mismatch or key mismatch is a miss
//! and drops the bad entry so the next compile records a fresh one. The
//! bytes written to the destination are the exact verified bytes.
//!
//! # Cache byte budget
//!
//! When `SMELT_WRAP_MAX_BYTES` names a positive integer, a successful miss
//! that stores its entry also checks the total byte size of the cache. While
//! that total exceeds the budget, whole `<key>` entry directories are removed
//! oldest-first by modification time. The entry written by the current
//! invocation is never evicted. An absent, unparsable or zero
//! `SMELT_WRAP_MAX_BYTES` disables eviction, and an eviction failure never
//! fails the wrapped compile.
//!
//! With `SMELT_WRAP_DEBUG=1` the wrapper prints `smelt-wrap: hit <key>` or
//! `smelt-wrap: miss <key>` to stderr for each cacheable invocation, and
//! `smelt-wrap: evict <key>` once per evicted entry.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::SystemTime;

/// Bumped whenever the key composition changes.
const KEY_FORMAT: &[u8] = b"smelt-wrap-cache-v2";

/// The manifest entry standing for the `-o <file>` destination.
const OUTPUT_ENTRY: &str = "__output__";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Run `smelt wrap <rustc> <args...>` and return the process exit code.
///
/// On a cache hit the recorded outputs are copied to the invocation's
/// destination, stdout/stderr are replayed verbatim and 0 is returned without
/// spawning rustc. On a miss the real rustc runs with its streams passed
/// through; a successful exit records the emitted files. Any cache-side
/// failure degrades to a plain passthrough.
#[must_use]
pub fn run(rustc: &OsStr, args: &[OsString]) -> i32 {
    if rustc.is_empty() {
        eprintln!("error: `smelt wrap` needs the rustc path: `smelt wrap <rustc> <rustc-args...>`");
        return 2;
    }
    let Some(plan) = Plan::new(rustc, args) else {
        return passthrough(rustc, args);
    };
    if let Some(entries) = plan.lookup()
        && plan.replay(&entries)
    {
        debug_marker("hit", &plan.key);
        return 0;
    }
    debug_marker("miss", &plan.key);
    let before = plan.snapshot();
    let (code, stdout, stderr) = run_captured(rustc, args);
    if code == 0 {
        plan.record(&before, &stdout, &stderr);
    }
    code
}

/// One cached output: its file name and the blake3 hash recorded when it was
/// written.
struct CachedEntry {
    name: String,
    hash: blake3::Hash,
}

/// Print a deterministic cache marker when `SMELT_WRAP_DEBUG=1`.
fn debug_marker(outcome: &str, key: &str) {
    if std::env::var_os("SMELT_WRAP_DEBUG").is_some_and(|value| value == "1") {
        eprintln!("smelt-wrap: {outcome} {key}");
    }
}

/// One cacheable invocation: its key, cache entry path and output destination.
struct Plan {
    cache_dir: PathBuf,
    cas_dir: PathBuf,
    key: String,
    out_dir: Option<PathBuf>,
    output_file: Option<PathBuf>,
}

/// Output-file stamps taken before the compile to discover what rustc wrote.
#[derive(Default)]
struct Snapshot {
    dir: BTreeMap<String, FileStamp>,
    output: Option<FileStamp>,
}

/// Size and mtime of one output file.
#[derive(Clone, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
}

impl Plan {
    /// Build the plan for one invocation, or `None` when the invocation has
    /// no output location we can discover or the rustc version probe fails.
    #[must_use]
    fn new(rustc: &OsStr, args: &[OsString]) -> Option<Self> {
        let out_dir = parse_out_dir(args);
        let output_file = parse_output_file(args);
        if out_dir.is_none() && output_file.is_none() {
            return None;
        }
        let key = compute_key(rustc, args)?;
        let cas_dir = cache_root(out_dir.as_deref());
        let cache_dir = cas_dir.join(&key);
        Some(Self {
            cache_dir,
            cas_dir,
            key,
            out_dir,
            output_file,
        })
    }

    /// Read and verify the cache entry. Every recorded file must exist and
    /// hash to its manifest value, and the stored key must match ours;
    /// anything short of that drops the entry and is a miss.
    fn lookup(&self) -> Option<Vec<CachedEntry>> {
        self.read_entry()
    }

    /// Parse the manifest and verify every entry; `None` on any mismatch.
    fn read_entry(&self) -> Option<Vec<CachedEntry>> {
        let stored_key = fs::read_to_string(self.cache_dir.join("key")).ok()?;
        if stored_key.trim() != self.key {
            self.drop_entry();
            return None;
        }
        let manifest = fs::read_to_string(self.cache_dir.join("manifest")).ok()?;
        let mut entries = Vec::new();
        for line in manifest.lines().filter(|line| !line.is_empty()) {
            let Some((hash, name)) = line.split_once(' ') else {
                self.drop_entry();
                return None;
            };
            let Ok(hash) = blake3::Hash::from_hex(hash) else {
                self.drop_entry();
                return None;
            };
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
                self.drop_entry();
                return None;
            }
            entries.push(CachedEntry {
                name: name.to_owned(),
                hash,
            });
        }
        if entries.is_empty() {
            self.drop_entry();
            return None;
        }
        for entry in &entries {
            if !self.verify(entry) {
                self.drop_entry();
                return None;
            }
        }
        Some(entries)
    }

    /// Whether the cached file still hashes to the recorded value.
    fn verify(&self, entry: &CachedEntry) -> bool {
        fs::read(self.cache_dir.join("files").join(&entry.name))
            .is_ok_and(|bytes| blake3::hash(&bytes) == entry.hash)
    }

    /// Remove a broken entry so the next successful compile can replace it.
    fn drop_entry(&self) {
        let _ = fs::remove_dir_all(&self.cache_dir);
    }

    /// Restore the recorded outputs and streams; false on any I/O failure so
    /// the caller runs rustc instead.
    fn replay(&self, entries: &[CachedEntry]) -> bool {
        let (Ok(stdout), Ok(stderr)) = (
            fs::read(self.cache_dir.join("stdout")),
            fs::read(self.cache_dir.join("stderr")),
        ) else {
            return false;
        };
        let mut payloads = Vec::with_capacity(entries.len());
        for entry in entries {
            let Some(destination) = self.destination(&entry.name) else {
                return false;
            };
            let source = self.cache_dir.join("files").join(&entry.name);
            let Ok(bytes) = fs::read(&source) else {
                return false;
            };
            if blake3::hash(&bytes) != entry.hash {
                self.drop_entry();
                return false;
            }
            let permissions = fs::metadata(&source).ok().map(|meta| meta.permissions());
            payloads.push((destination, bytes, permissions));
        }
        for (destination, bytes, permissions) in payloads {
            if let Some(parent) = destination.parent()
                && !parent.as_os_str().is_empty()
                && fs::create_dir_all(parent).is_err()
            {
                return false;
            }
            if fs::write(&destination, &bytes).is_err() {
                return false;
            }
            if let Some(permissions) = permissions
                && fs::set_permissions(&destination, permissions).is_err()
            {
                return false;
            }
        }
        let mut out = io::stdout().lock();
        let _ = out.write_all(&stdout);
        let _ = out.flush();
        drop(out);
        let mut err = io::stderr().lock();
        let _ = err.write_all(&stderr);
        let _ = err.flush();
        true
    }

    /// Where one manifest entry lands in this invocation.
    fn destination(&self, entry: &str) -> Option<PathBuf> {
        if entry == OUTPUT_ENTRY {
            self.output_file.clone()
        } else {
            self.out_dir.as_ref().map(|dir| dir.join(entry))
        }
    }

    /// Stamp the destination before the compile.
    fn snapshot(&self) -> Snapshot {
        if let Some(dir) = &self.out_dir {
            Snapshot {
                dir: snapshot_dir(dir),
                output: None,
            }
        } else {
            Snapshot {
                dir: BTreeMap::new(),
                output: self.output_file.as_deref().and_then(file_stamp),
            }
        }
    }

    /// The files rustc wrote or rewrote during this invocation.
    fn changed_outputs(&self, before: &Snapshot) -> Vec<String> {
        if let Some(dir) = &self.out_dir {
            snapshot_dir(dir)
                .into_iter()
                .filter(|(name, stamp)| before.dir.get(name) != Some(stamp))
                .map(|(name, _)| name)
                .collect()
        } else if let Some(file) = &self.output_file {
            if file_stamp(file).is_some_and(|stamp| before.output.as_ref() != Some(&stamp)) {
                vec![OUTPUT_ENTRY.to_owned()]
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    }

    /// Write the cache entry atomically (temp dir + rename). Every failure is
    /// dropped on purpose: a cache write must never fail the compile.
    fn record(&self, before: &Snapshot, stdout: &[u8], stderr: &[u8]) {
        let entries = self.changed_outputs(before);
        if entries.is_empty() {
            return;
        }
        let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = self
            .cas_dir
            .join(format!(".tmp-{}-{unique}", std::process::id()));
        let files = tmp.join("files");
        if fs::create_dir_all(&files).is_err() {
            return;
        }
        let mut ok = fs::write(tmp.join("stdout"), stdout).is_ok()
            && fs::write(tmp.join("stderr"), stderr).is_ok()
            && fs::write(tmp.join("key"), format!("{}\n", self.key)).is_ok();
        let mut manifest = String::new();
        if ok {
            for entry in &entries {
                let Some(source) = self.destination(entry) else {
                    ok = false;
                    break;
                };
                let Ok(bytes) = fs::read(&source) else {
                    ok = false;
                    break;
                };
                if fs::copy(&source, files.join(entry)).is_err() {
                    ok = false;
                    break;
                }
                manifest.push_str(blake3::hash(&bytes).to_hex().as_ref());
                manifest.push(' ');
                manifest.push_str(entry);
                manifest.push('\n');
            }
        }
        if ok {
            ok = fs::write(tmp.join("manifest"), manifest).is_ok();
        }
        if ok && fs::rename(&tmp, &self.cache_dir).is_ok() {
            self.evict();
            return;
        }
        let _ = fs::remove_dir_all(&tmp);
    }

    /// Enforce `SMELT_WRAP_MAX_BYTES` by removing whole entry directories,
    /// oldest by modification time first, never the entry just written.
    fn evict(&self) {
        let Some(budget) = wrap_max_bytes() else {
            return;
        };
        let Ok(entries) = fs::read_dir(&self.cas_dir) else {
            return;
        };
        let mut total = 0_u64;
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let size = dir_size(&path);
            total = total.saturating_add(size);
            if name == self.key {
                continue;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|metadata| metadata.modified().ok());
            candidates.push((modified, name, path, size));
        }
        if total <= budget {
            return;
        }
        candidates.sort_by_key(|(modified, ..)| *modified);
        for (_, name, path, size) in candidates {
            if total <= budget {
                break;
            }
            if fs::remove_dir_all(&path).is_ok() {
                total = total.saturating_sub(size);
                debug_marker("evict", &name);
            }
        }
    }
}

/// The configured `SMELT_WRAP_MAX_BYTES` budget, or `None` when it is absent,
/// unparsable or zero.
fn wrap_max_bytes() -> Option<u64> {
    let value = std::env::var_os("SMELT_WRAP_MAX_BYTES")?;
    let budget = value.to_str()?.trim().parse::<u64>().ok()?;
    (budget > 0).then_some(budget)
}

/// Total size in bytes of every regular file below `dir`.
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0_u64;
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            total = total.saturating_add(dir_size(&entry.path()));
        } else if entry.file_type().is_ok_and(|kind| kind.is_file())
            && let Ok(metadata) = entry.metadata()
        {
            total = total.saturating_add(metadata.len());
        }
    }
    total
}

/// Run rustc directly with inherited streams.
fn passthrough(rustc: &OsStr, args: &[OsString]) -> i32 {
    match Command::new(rustc).args(args).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!(
                "error: failed to run rustc `{}`: {error}",
                Path::new(rustc).display()
            );
            1
        }
    }
}

/// Run rustc with both streams captured and teed through unchanged.
fn run_captured(rustc: &OsStr, args: &[OsString]) -> (i32, Vec<u8>, Vec<u8>) {
    let mut command = Command::new(rustc);
    command
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            eprintln!(
                "error: failed to run rustc `{}`: {error}",
                Path::new(rustc).display()
            );
            return (1, Vec::new(), Vec::new());
        }
    };
    let out_handle = child.stdout.take().map(|pipe| pump(pipe, Stream::Out));
    let err_handle = child.stderr.take().map(|pipe| pump(pipe, Stream::Err));
    let code = child
        .wait()
        .ok()
        .and_then(|status| status.code())
        .unwrap_or(1);
    let stdout = out_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let stderr = err_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    (code, stdout, stderr)
}

#[derive(Clone, Copy)]
enum Stream {
    Out,
    Err,
}

/// Forward one child pipe to our own stream while capturing every byte.
fn pump(mut reader: impl Read + Send + 'static, stream: Stream) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut captured = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    captured.extend_from_slice(&buffer[..count]);
                    match stream {
                        Stream::Out => {
                            let mut sink = io::stdout().lock();
                            let _ = sink.write_all(&buffer[..count]);
                            let _ = sink.flush();
                        }
                        Stream::Err => {
                            let mut sink = io::stderr().lock();
                            let _ = sink.write_all(&buffer[..count]);
                            let _ = sink.flush();
                        }
                    }
                }
            }
        }
        captured
    })
}

/// The rustc version string, or `None` when the probe cannot run.
fn rustc_version(rustc: &OsStr) -> Option<Vec<u8>> {
    let output = Command::new(rustc)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    Some(output.stdout)
}

/// Compose the content-addressed key documented on the module.
fn compute_key(rustc: &OsStr, args: &[OsString]) -> Option<String> {
    let version = rustc_version(rustc)?;
    let mut hasher = blake3::Hasher::new();
    feed(&mut hasher, KEY_FORMAT);
    feed(&mut hasher, &version);
    for arg in args {
        feed(&mut hasher, arg.as_encoded_bytes());
    }
    if let Some(root) = crate_root(args) {
        let base = root.parent().unwrap_or_else(|| Path::new("."));
        let mut files = Vec::new();
        collect_sources(base, &mut files);
        files.sort();
        for file in files {
            let relative = file.strip_prefix(base).unwrap_or(&file);
            feed(&mut hasher, relative.as_os_str().as_encoded_bytes());
            if let Ok(bytes) = fs::read(&file) {
                feed(&mut hasher, blake3::hash(&bytes).as_bytes());
            }
        }
    }
    for path in extern_paths(args) {
        feed(&mut hasher, path.as_os_str().as_encoded_bytes());
        match fs::read(&path) {
            Ok(bytes) => feed(&mut hasher, blake3::hash(&bytes).as_bytes()),
            Err(_) => feed(&mut hasher, b"missing"),
        }
    }
    feed_library_paths(&mut hasher, args);
    feed_cfg_values(&mut hasher, args);
    feed_env(&mut hasher);
    Some(hasher.finalize().to_hex().to_string())
}

/// Length-prefix every chunk before hashing so concatenation is unambiguous.
fn feed(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&u64::try_from(bytes.len()).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(bytes);
}

/// The crate root: the last positional argument naming an existing `.rs` file.
fn crate_root(args: &[OsString]) -> Option<PathBuf> {
    args.iter()
        .rev()
        .filter(|arg| !arg.to_string_lossy().starts_with('-'))
        .map(PathBuf::from)
        .find(|path| path.extension().is_some_and(|ext| ext == "rs") && path.is_file())
}

/// Every `.rs` file under `dir`, skipping hidden directories and `target`.
fn collect_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if metadata.is_dir() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with('.') && name != "target" {
                collect_sources(&path, out);
            }
        } else if metadata.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The paths named by `--extern [priv:]name=path` arguments.
fn extern_paths(args: &[OsString]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy();
        let value = if text == "--extern" {
            iter.next().map(OsString::from)
        } else {
            text.strip_prefix("--extern=").map(OsString::from)
        };
        if let Some(value) = value {
            let value = value.to_string_lossy();
            if let Some((_, path)) = value.split_once('=') {
                out.push(PathBuf::from(path));
            }
        }
    }
    out
}

/// Hash the linkable library files directly inside each `-L` search
/// directory. Directories that do not exist or cannot be read contribute a
/// marker instead of failing, and no absolute directory path enters the key.
fn feed_library_paths(hasher: &mut blake3::Hasher, args: &[OsString]) {
    for dir in search_paths(args) {
        feed(hasher, b"libdir");
        match fs::read_dir(&dir) {
            Ok(entries) => {
                let mut files: Vec<(OsString, PathBuf)> = entries
                    .flatten()
                    .filter_map(|entry| {
                        let path = entry.path();
                        (path.is_file() && is_library_file(&path))
                            .then_some((entry.file_name(), path))
                    })
                    .collect();
                files.sort();
                feed(hasher, b"present");
                for (name, path) in files {
                    feed(hasher, name.as_encoded_bytes());
                    match fs::read(&path) {
                        Ok(bytes) => feed(hasher, blake3::hash(&bytes).as_bytes()),
                        Err(_) => feed(hasher, b"unreadable"),
                    }
                }
            }
            Err(_) => feed(hasher, b"missing"),
        }
    }
}

/// The directories named by `-L [kind=]path` arguments.
fn search_paths(args: &[OsString]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy();
        let value = if text == "-L" {
            iter.next().map(OsString::from)
        } else {
            text.strip_prefix("-L")
                .filter(|value| !value.is_empty())
                .map(OsString::from)
        };
        if let Some(value) = value {
            let value = value.to_string_lossy();
            let path = match value.split_once('=') {
                Some(("dependency" | "crate" | "native" | "framework" | "all", path)) => path,
                _ => value.as_ref(),
            };
            out.push(PathBuf::from(path));
        }
    }
    out
}

/// Whether a regular file in a `-L` directory could be linked by rustc.
fn is_library_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    ["rlib", "rmeta", "so", "dylib", "dll", "a", "lib", "tbd"]
        .iter()
        .any(|ext| name.ends_with(&format!(".{ext}")) || name.contains(&format!(".{ext}.")))
}

/// Hash the `--cfg` and `--check-cfg` values in sorted order, tagged so a
/// value change misses even when no source byte changes.
fn feed_cfg_values(hasher: &mut blake3::Hasher, args: &[OsString]) {
    let mut values = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy();
        if text == "--cfg" || text == "--check-cfg" {
            if let Some(value) = iter.next() {
                values.push(format!("{text}={}", value.to_string_lossy()));
            }
        } else if let Some(value) = text.strip_prefix("--cfg=") {
            values.push(format!("--cfg={value}"));
        } else if let Some(value) = text.strip_prefix("--check-cfg=") {
            values.push(format!("--check-cfg={value}"));
        }
    }
    values.sort();
    for value in values {
        feed(hasher, b"cfg");
        feed(hasher, value.as_bytes());
    }
}

/// Hash the tracked environment variables in sorted order.
fn feed_env(hasher: &mut blake3::Hasher) {
    let mut vars: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (key, value) in std::env::vars_os() {
        let key = key.to_string_lossy().into_owned();
        let tracked = key.starts_with("CARGO_")
            || matches!(
                key.as_str(),
                "OUT_DIR" | "RUSTC_BOOTSTRAP" | "RUSTFLAGS" | "SOURCE_DATE_EPOCH"
            );
        if tracked {
            vars.insert(key, value.as_encoded_bytes().to_vec());
        }
    }
    for (key, value) in vars {
        feed(hasher, key.as_bytes());
        feed(hasher, &value);
    }
}

/// The invocation's `--out-dir`, either `--out-dir DIR` or `--out-dir=DIR`.
fn parse_out_dir(args: &[OsString]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy();
        if text == "--out-dir" {
            return iter.next().map(PathBuf::from);
        }
        if let Some(value) = text.strip_prefix("--out-dir=") {
            return Some(PathBuf::from(value));
        }
    }
    None
}

/// The invocation's `-o <file>`, either separate or attached.
fn parse_output_file(args: &[OsString]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy();
        if text == "-o" {
            return iter.next().map(PathBuf::from);
        }
        if !text.starts_with("--")
            && let Some(value) = text.strip_prefix("-o").filter(|value| !value.is_empty())
        {
            return Some(PathBuf::from(value));
        }
    }
    None
}

/// The cache store's root: `CARGO_TARGET_DIR`, else the `target` ancestor of
/// `--out-dir`, else `./target`.
fn cache_root(out_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir).join("smelt").join("wrap-cas");
    }
    if let Some(dir) = out_dir {
        let mut cursor = Some(dir);
        while let Some(path) = cursor {
            if path.file_name().is_some_and(|name| name == "target") {
                return path.join("smelt").join("wrap-cas");
            }
            cursor = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty());
        }
    }
    PathBuf::from("target").join("smelt").join("wrap-cas")
}

/// Stamp every regular file in `dir` by name.
fn snapshot_dir(dir: &Path) -> BTreeMap<String, FileStamp> {
    let mut map = BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_file())
            && let Some(stamp) = file_stamp(&entry.path())
        {
            map.insert(entry.file_name().to_string_lossy().into_owned(), stamp);
        }
    }
    map
}

/// Size and mtime of one regular file, or `None` when it does not exist.
fn file_stamp(path: &Path) -> Option<FileStamp> {
    let metadata = fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    Some(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok(),
    })
}
