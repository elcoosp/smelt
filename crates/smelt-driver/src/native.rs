//! The §3.3 `cc` native objects execution half: the real I/O edge the plan
//! defers to the driver.
//!
//! §3.3 "C/C++ `cc`-crate dependencies" of `docs/ARCHITECTURE.md` (the W33
//! acceptance line):
//!
//! > "Native object compilations are content-addressed in the same CAS
//! >  (kache-style native cache). Objects link into ingots via the linker
//! >  stage; keyed by compiler + flags + source content. Cross-filesystem
//! >  restores copy (no hardlink) for mutable objects."
//!
//! and §3.3's delegation:
//!
//! > "The `cc` invocation itself is the driver's job."
//!
//! The sans-IO keying core already lived in `smelt_cas::drive_native`; this
//! module wraps it with the real nouns §3.3 names:
//!
//! * a `CC` wrapper shim the driver injects into the build-script env
//!   (`CC=<driver> cc-shim <arena> <records>`); the `cc`-crate build
//!   dependency calls `$CC`, so every native compile routes through the
//!   shim;
//! * the shim records the real `cc` invocation (the toolchain identity, the
//!   exact flag list in invocation order, the source content), keys via
//!   [`smelt_cas::native_key`], and drives [`smelt_cas::drive_native`] as
//!   the decision layer;
//! * on a cache hit the shim restores the prior `.o` from the CAS to the
//!   `-o` target through [`smelt_cas::restore_record`] with
//!   [`Method::Copy`] — §3.3's "Cross-filesystem restores copy (no
//!   hardlink) for mutable objects", reserving the hardlink rung for
//!   immutable `.rlib` records;
//! * on a miss the shim delegates to the real `cc`, harvests the produced
//!   `.o` into the CAS under its content key
//!   ([`Tag::NativeObject`](smelt_cas::Tag::NativeObject)), and stores the
//!   [`NativePrior`] ledger under the `native_key` so the next build's hit
//!   path serves it without re-invoking `cc`.
//!
//! INV-07: every noun here is a real external interface — a spawned
//! build-script process whose `cc`-crate calls the shim, a real `cc`
//! delegation, a real CAS restore — never a simulation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use smelt_cas::{
    FileStore, Key, MappedStore, Method, NativeOp, NativeRecord, NativeReport, NativeViolation,
    Store, Tag, drive_native, native_key, restore_record,
};

use crate::pool::{DriverError, io_error};

/// The domain label the per-package native-object prior record is stored
/// under, so the record can never alias a blob, read-list, or native key
/// hashed from the same bytes.
const PRIOR_LABEL: &str = "smelt native prior 1";

/// The fixed-address key the prior native record for one `native_key` lives
/// under in the records store, so the next build re-opens it without a scan.
/// The key folds the `native_key` in so two distinct invocations never share
/// a ledger slot.
#[must_use]
pub fn native_prior_key(key: &Key) -> Key {
    Key::domain(PRIOR_LABEL, &[key.as_bytes()])
}

/// The stored prior run for one `cc` invocation (§3.3 "keyed by compiler +
/// flags + source content"): the `native_key` the ledger filed the record
/// under, the toolchain identity, the exact flag list in invocation order,
/// the source content digest, and the object content key the run produced.
/// The object bytes themselves live in the CAS under their content key
/// ([`Tag::NativeObject`]); this record is the ledger that points at them.
#[derive(Clone, Debug)]
pub struct NativePrior {
    /// The §3.3 cache key the record was filed under.
    pub key: Key,
    /// The toolchain identity digest (compiler path + version).
    pub compiler: Key,
    /// The exact flag list, in invocation order — `cc` flags are
    /// order-sensitive, so the key binds them as given.
    pub flags: Vec<String>,
    /// The C/C++ source content digest.
    pub source: Key,
    /// The object bytes' content key: the BLAKE3 of the object, under which
    /// the [`Tag::NativeObject`] record lives.
    pub object: Key,
}

impl NativePrior {
    /// Encode the prior record for the records store: the `native_key`, the
    /// compiler key, the flag list, the source key, and the object content
    /// key.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(self.key.as_bytes());
        out.extend_from_slice(self.compiler.as_bytes());
        out.extend_from_slice(self.source.as_bytes());
        out.extend_from_slice(self.object.as_bytes());
        out.extend_from_slice(
            &u32::try_from(self.flags.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        for flag in &self.flags {
            out.extend_from_slice(&u32::try_from(flag.len()).unwrap_or(u32::MAX).to_le_bytes());
            out.extend_from_slice(flag.as_bytes());
        }
        out
    }

    /// Decode a prior record.
    ///
    /// # Errors
    ///
    /// Returns a string when the body is short or a flag is not UTF-8.
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let mut cursor = 0;
        let key = take_key(bytes, &mut cursor)?;
        let compiler = take_key(bytes, &mut cursor)?;
        let source = take_key(bytes, &mut cursor)?;
        let object = take_key(bytes, &mut cursor)?;
        let count = take_u32(bytes, &mut cursor)? as usize;
        let mut flags = Vec::with_capacity(count);
        for _ in 0..count {
            let len = take_u32(bytes, &mut cursor)? as usize;
            let raw = take_raw(bytes, &mut cursor, len)?;
            flags.push(
                String::from_utf8(raw.to_vec())
                    .map_err(|_| "a native flag was not UTF-8".to_owned())?,
            );
        }
        Ok(Self {
            key,
            compiler,
            flags,
            source,
            object,
        })
    }
}

/// One native compile's answer in the build report: the package the
/// invocation belonged to, whether the shim compiled this build (a cache
/// miss) or restored from the CAS (a hit), the §3.3 cache key, the object
/// content key the linker stage pulls, and the restore rung the ladder
/// picked.
#[derive(Clone, Debug)]
pub struct NativeOutcome {
    /// The package the `cc` invocation belonged to.
    pub package: String,
    /// The source path the invocation compiled (canonical VFS name).
    pub source: PathBuf,
    /// Whether the shim compiled this build (`drive_native` miss) or
    /// restored the cached object from the CAS (a hit). `false` on a hit —
    /// the real `cc` was not invoked.
    pub ran: bool,
    /// Whether the §3.3 cache served the prior object (`drive_native` hit).
    pub hit: bool,
    /// The §3.3 cache key over compiler, flags, and source content.
    pub key: Key,
    /// The object content key the linker stage pulls.
    pub object: Key,
    /// The §2.2.4 rung the restore ladder picked: [`Method::Copy`] for a
    /// mutable native object (§3.3), never [`Method::Hardlink`].
    pub restore: Method,
    /// Every [`NativeViolation`] the decision layer surfaced, in detection
    /// order. Empty on an honest run.
    pub violations: Vec<NativeViolation>,
}

/// The real `cc` toolchain identity digest: the compiler path the shim
/// delegates to and the `cc --version` bytes, hashed under a domain label so
/// a toolchain upgrade (a new compiler path or version string) moves the key
/// and forces a recompile. The path is resolved through `PATH` so a
/// `CC=clang` build script's identity is distinct from a `cc=gcc` one.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the compiler's `--version` cannot be
/// run.
pub fn compiler_identity(compiler: &str) -> Result<Key, DriverError> {
    let version = Command::new(compiler)
        .arg("--version")
        .output()
        .map_err(|error| io_error(&format!("running {compiler} --version"), &error))?;
    let version_bytes = if version.status.success() {
        version.stdout
    } else {
        version.stderr
    };
    let parts: Vec<Vec<u8>> = vec![compiler.as_bytes().to_vec(), version_bytes];
    let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    Ok(Key::domain("smelt native compiler 1", &refs))
}

/// Drive the §3.3 contract over one `cc` invocation: wrap
/// [`smelt_cas::drive_native`] as the decision layer. `op` carries the
/// invocation's claim (its inputs, the object it produced, the ledger's
/// prior record) plus the link and restore facts the harness observed.
#[must_use]
pub fn decide(op: &NativeOp) -> NativeReport {
    drive_native(op)
}

/// The `cc`-shim's decision over one invocation: whether the cache serves
/// the prior object, the object content key the linker stage pulls, and any
/// violations the decision surfaced. The shim resolves these from the real
/// `cc` argv, then acts on the report: a hit restores the cached object, a
/// miss delegates to the real `cc` and harvests the result.
struct ShimDecision {
    /// The object content key the linker stage pulls: the cached record's
    /// on a hit, the fresh run's on a miss.
    object: Key,
    /// Whether the cache serves the prior object.
    hit: bool,
    /// Every violation the decision surfaced.
    violations: Vec<NativeViolation>,
}

/// Resolve the §3.3 decision for one `cc` invocation the shim intercepted:
/// compute the `native_key`, load the ledger's prior record, and drive
/// [`smelt_cas::drive_native`]. The object the linker stage pulls is the
/// cached record's on a hit, the fresh run's on a miss.
fn resolve(
    records: &mut FileStore,
    compiler: &Key,
    flags: &[String],
    source: &Key,
    object: &Key,
) -> Result<ShimDecision, DriverError> {
    let key = native_key(compiler, flags, source);
    let cached = load_prior(records, &key)?;
    let op = NativeOp {
        compiler: *compiler,
        flags: flags.to_vec(),
        source: *source,
        object: *object,
        cached: cached.clone(),
        feeds: None,
        committed_record: Some(*object),
        cross_fs: false,
        stale: false,
        hardlink: false,
    };
    let report = decide(&op);
    Ok(ShimDecision {
        object: report.object,
        hit: report.hit,
        violations: report.violations,
    })
}

/// Load the stored prior native record for `key`, when one is on file.
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the records store fails, or when a
/// stored record is corrupt (a short or mismatched body).
pub(crate) fn load_prior(
    records: &mut FileStore,
    key: &Key,
) -> Result<Option<NativeRecord>, DriverError> {
    let prior_key = native_prior_key(key);
    let Some((tag, bytes)) = records.get(&prior_key)? else {
        return Ok(None);
    };
    let (kind, _) = Tag::unpack(tag)
        .ok_or_else(|| DriverError::Io("a native prior record has a bad tag".to_owned()))?;
    if kind != Tag::Manifest {
        return Err(DriverError::Io(
            "a native prior record is not a manifest".to_owned(),
        ));
    }
    let prior = NativePrior::decode(&bytes)
        .map_err(|error| DriverError::Io(format!("a native prior record: {error}")))?;
    Ok(Some(NativeRecord {
        key: prior.key,
        object: prior.object,
    }))
}

/// Store the prior native record for `key` under its fixed-address ledger
/// slot.
///
/// # Errors
///
/// Propagates the records store's insert failure.
pub(crate) fn store_prior(
    records: &mut FileStore,
    compiler: &Key,
    flags: &[String],
    source: &Key,
    object: &Key,
) -> Result<Key, DriverError> {
    let key = native_key(compiler, flags, source);
    let prior = NativePrior {
        key,
        compiler: *compiler,
        flags: flags.to_vec(),
        source: *source,
        object: *object,
    };
    let prior_key = native_prior_key(&key);
    let bytes = prior.encode();
    records.insert(prior_key, Tag::Manifest.pack(false), &bytes)?;
    Ok(key)
}

/// The argv the shim parsed from the real `cc` invocation: the source file
/// the compile reads, the output path it writes, and the flag list (every
/// non-source, non-output argument, in invocation order — `cc` flags are
/// order-sensitive).
#[derive(Clone, Debug)]
pub struct CcArgv {
    /// The source file the compile reads (the first `.c`/`.cc`/`.cpp`
    /// argument; `cc` compiles one source per invocation in the `cc`-crate
    /// pattern).
    pub source: PathBuf,
    /// The `-o` target the compile writes.
    pub output: PathBuf,
    /// The flag list, in invocation order, excluding the source and the
    /// `-o <path>` pair.
    pub flags: Vec<String>,
}

/// Parse the real `cc` argv the shim intercepted. The first `.c`/`.cc`/
/// `.cpp` argument is the source; `-o <path>` names the output; every other
/// argument is a flag, kept in invocation order so the key binds them as
/// given. The `-c` flag (compile-only, no link) is the `cc`-crate's standard
/// invocation and is kept as a flag.
///
/// # Errors
///
/// Returns a string when the argv carries no source or no `-o` target.
pub fn parse_cc_argv(args: &[String]) -> Result<CcArgv, String> {
    let mut source = None;
    let mut output = None;
    let mut flags = Vec::new();
    let mut iter = args.iter().enumerate();
    while let Some((_, arg)) = iter.next() {
        if arg == "-o" {
            let (_, value) = iter
                .next()
                .ok_or_else(|| "the cc argv's `-o` has no target".to_owned())?;
            output = Some(PathBuf::from(value));
        } else if arg.starts_with("-o") && arg.len() > 2 {
            output = Some(PathBuf::from(&arg[2..]));
        } else if is_source_path(arg) {
            // A bare `foo.c` is the source; a `-Dfoo.c` is not (it starts
            // with `-`).
            source = Some(PathBuf::from(arg));
        } else {
            flags.push(arg.clone());
        }
    }
    let source = source.ok_or_else(|| "the cc argv carries no source".to_owned())?;
    let output = output.ok_or_else(|| "the cc argv carries no `-o` target".to_owned())?;
    Ok(CcArgv {
        source,
        output,
        flags,
    })
}

/// The shared execution context one `cc`-shim invocation drives over: the
/// CAS arena path (the object bytes' content-addressed home), the records
/// store path (the prior ledger), the real `cc` compiler to delegate to on
/// a miss, and the workspace root (so the source path resolves and the
/// harvest reads the produced object). Grouped so [`run_shim`] stays under
/// the `too_many_arguments` complexity threshold without an inline allow
/// (the allow-scan gate forbids those).
pub struct ShimExec<'a> {
    /// The shared CAS arena file path the shim reopens to store/restore the
    /// object bytes.
    pub arena_path: &'a Path,
    /// The records store file path the prior ledger lives in.
    pub records_path: &'a Path,
    /// The real `cc` compiler the shim delegates to on a cache miss (the
    /// `cc`-crate's default, resolved through `PATH`).
    pub compiler: &'a str,
    /// The workspace root the source path resolves against.
    pub root: &'a Path,
}

/// Open the CAS arena the shim stores/restores native objects in, creating
/// it when missing (mirrors `pool::open_arena`). The coordinator pre-creates
/// the arena before the build-script pass, but a shim that runs ahead of the
/// coordinator (a standalone `cc-shim` invocation, or a build script whose
/// package has no lib unit) must self-create.
fn open_arena(path: &Path) -> Result<MappedStore, DriverError> {
    if !path.exists() {
        return MappedStore::create(path).map_err(DriverError::from);
    }
    match MappedStore::open(path) {
        Ok(store) => Ok(store),
        Err(smelt_cas::Error::Torn) => MappedStore::create(path).map_err(DriverError::from),
        Err(error) => Err(DriverError::from(error)),
    }
}

/// Open the records store the native ledger lives in, creating it when
/// missing (mirrors `pool::open_records`).
fn open_records(path: &Path) -> Result<FileStore, DriverError> {
    if !path.exists() {
        return FileStore::create(path).map_err(DriverError::from);
    }
    match FileStore::open(path) {
        Ok(store) => Ok(store),
        Err(smelt_cas::Error::Torn) => FileStore::create(path).map_err(DriverError::from),
        Err(error) => Err(DriverError::from(error)),
    }
}

/// One `cc` invocation the shim intercepted, classified (§3.3): the clause
/// keys *compilations* — "Native object compilations are content-addressed
/// in the same CAS … keyed by compiler + flags + source content" — and a
/// real `cc`-crate build dependency drives other invocations beside
/// compiles: tool queries (`--version`), preprocessor expansions (`-E`),
/// flag probes (`is_flag_supported` runs `$CC -c probe.c` with no `-o`).
/// Compiles route through the CAS; everything else reaches the real
/// compiler verbatim.
#[derive(Clone, Debug)]
pub enum ShimRoute {
    /// A compile-to-object invocation: exactly one source, an `-o` target,
    /// `-c` among the flags — the §3.3 cache's noun.
    Compile(CcArgv),
    /// Every other invocation — multi-source drives, links, queries,
    /// probes — passes through to the real compiler untouched.
    Passthrough,
}

/// The shim's answer for one intercepted invocation.
#[derive(Clone, Debug)]
pub enum ShimRun {
    /// The shim handled the invocation (a cached restore or a real compile
    /// the shim harvested); the outcome row is the §3.3 report row.
    Native(NativeOutcome),
    /// A non-compile invocation: the real compiler ran verbatim (stdio
    /// inherited, so `--version` output and probe stdout/stderr reach the
    /// caller) and exited with this status.
    Passthrough(std::process::ExitStatus),
}

/// Route one intercepted `$CC` argv. A compile-to-object invocation parses
/// to exactly one source with an `-o` target and `-c` among the flags;
/// anything else — a second source in the argv, no `-o`, no `-c` — is not a
/// native-object compilation the §3.3 clause keys, so it passes through.
/// A malformed argv also passes through: the real compiler is the honest
/// reporter of its own usage errors.
#[must_use]
pub fn route_cc_argv(args: &[String]) -> ShimRoute {
    let source_count = args.iter().filter(|arg| is_source_path(arg)).count();
    match parse_cc_argv(args) {
        Ok(parsed) if source_count == 1 && parsed.flags.iter().any(|flag| flag == "-c") => {
            ShimRoute::Compile(parsed)
        }
        _ => ShimRoute::Passthrough,
    }
}

/// Whether an argv position names a C/C++ source the way [`parse_cc_argv`]
/// sees one: a bare `.c`/`.cc`/`.cpp` path, never a flag's value (`-Dfoo.c`
/// starts with `-`). Shared with the parser so the route and the parse
/// agree on what a source is.
fn is_source_path(arg: &str) -> bool {
    let is_source = arg
        .strip_suffix(".c")
        .or_else(|| arg.strip_suffix(".cc"))
        .or_else(|| arg.strip_suffix(".cpp"))
        .is_some();
    is_source && !arg.starts_with('-')
}

/// Run the `cc`-shim for one intercepted invocation: route the argv, then
/// either delegate to the real `cc` verbatim (a passthrough, stdio
/// inherited) or resolve the §3.3 decision and either restore the cached
/// object from the CAS (a hit, no real `cc` invoked) or delegate to the
/// real `cc` and harvest the produced object into the CAS (a miss). The
/// restore always picks [`Method::Copy`] — §3.3's "Cross-filesystem
/// restores copy (no hardlink) for mutable objects".
///
/// # Errors
///
/// Returns [`DriverError::Io`] when the arena or records store fails, the
/// source is unreadable, or the restore fails; [`DriverError::Worker`] when
/// the real `cc` invocation fails.
pub fn run_shim(args: &[String], exec: &ShimExec<'_>) -> Result<ShimRun, DriverError> {
    match route_cc_argv(args) {
        ShimRoute::Passthrough => {
            let status = Command::new(exec.compiler)
                .args(args)
                .current_dir(exec.root)
                .status()
                .map_err(|error| {
                    io_error(
                        &format!("running {compiler}", compiler = exec.compiler),
                        &error,
                    )
                })?;
            Ok(ShimRun::Passthrough(status))
        }
        ShimRoute::Compile(parsed) => run_cached_compile(args, parsed, exec).map(ShimRun::Native),
    }
}

/// The §3.3 cache path over one compile-to-object invocation (the
/// [`ShimRoute::Compile`] arm of [`run_shim`]).
fn run_cached_compile(
    args: &[String],
    parsed: CcArgv,
    exec: &ShimExec<'_>,
) -> Result<NativeOutcome, DriverError> {
    let source_bytes = fs::read(exec.root.join(&parsed.source))
        .map_err(|error| io_error(&format!("reading {}", parsed.source.display()), &error))?;
    let source_key = Key::of(&source_bytes);
    let compiler_key = compiler_identity(exec.compiler)?;
    let mut arena = open_arena(exec.arena_path)?;
    let mut records = open_records(exec.records_path)?;
    // The object key is unknown until a compile produces bytes; on a hit the
    // ledger's prior record carries it. Probe the ledger first with a
    // placeholder, then re-resolve once the hit/miss is known.
    let placeholder = Key::of(b"smelt native object placeholder");
    let decision = resolve(
        &mut records,
        &compiler_key,
        &parsed.flags,
        &source_key,
        &placeholder,
    )?;
    let (ran, hit, object_key, restore, violations) = if decision.hit {
        // Cache hit: restore the cached object from the CAS to the `-o`
        // target through the copy rung (§3.3). The real `cc` is not invoked.
        let cached_object = decision.object;
        let Some((tag, bytes)) = arena.get(&cached_object)? else {
            return Err(DriverError::Io(format!(
                "the native cache hit for {} is missing its object record",
                parsed.source.display()
            )));
        };
        let (kind, _) = Tag::unpack(tag)
            .ok_or_else(|| DriverError::Io("a cached native object has a bad tag".to_owned()))?;
        if kind != Tag::NativeObject {
            return Err(DriverError::Io(
                "a cached native object is not a NativeObject record".to_owned(),
            ));
        }
        let dest = exec.root.join(&parsed.output);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| io_error("the native object's output dir failed", &error))?;
        }
        let used = restore_record(&bytes, false, &dest, Method::Copy)?;
        (false, true, cached_object, used, decision.violations)
    } else {
        // Cache miss: delegate to the real `cc`, harvest the produced object
        // into the CAS under its content key, and store the ledger.
        let dest = exec.root.join(&parsed.output);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| io_error("the native object's output dir failed", &error))?;
        }
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push(parsed.source.display().to_string());
        full_args.push("-o".to_owned());
        full_args.push(parsed.output.display().to_string());
        full_args.extend(parsed.flags.clone());
        let status = Command::new(exec.compiler)
            .args(&full_args)
            .current_dir(exec.root)
            .status()
            .map_err(|error| {
                io_error(
                    &format!("running {compiler}", compiler = exec.compiler),
                    &error,
                )
            })?;
        if !status.success() {
            return Err(DriverError::Worker(format!(
                "the native compile of {} exited {status}",
                parsed.source.display()
            )));
        }
        let object_bytes = fs::read(&dest)
            .map_err(|error| io_error(&format!("reading {}", dest.display()), &error))?;
        let object_key = Key::of(&object_bytes);
        if !arena.contains(&object_key)? {
            arena.insert(object_key, Tag::NativeObject.pack(false), &object_bytes)?;
        }
        store_prior(
            &mut records,
            &compiler_key,
            &parsed.flags,
            &source_key,
            &object_key,
        )?;
        (true, false, object_key, Method::Copy, decision.violations)
    };
    // Publish: the arena's commit is the sole publication point (§2.2.1),
    // and the records store's commit + flush persists the native ledger so
    // the next build's hit path re-opens it. A shim that crashed between
    // the insert and the commit leaves no partial state visible (INV-05):
    // an uncommitted record is invisible to `Store::get`.
    arena.commit()?;
    arena.flush()?;
    records.commit()?;
    records.flush()?;
    let key = native_key(&compiler_key, &parsed.flags, &source_key);
    Ok(NativeOutcome {
        package: parsed
            .source
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default(),
        source: parsed.source,
        ran,
        hit,
        key,
        object: object_key,
        restore,
        violations,
    })
}

/// The env the driver injects into a build-script spawn so the `cc`-crate
/// build dependency routes every native compile through the shim: `CC` points
/// at the driver's `cc-shim` subcommand, and `SMELT_NATIVE_ARENA` /
/// `SMELT_NATIVE_RECORDS` name the CAS paths the shim reopens. The real
/// compiler the shim delegates to rides `SMELT_NATIVE_CC` (default `cc`).
#[must_use]
pub fn shim_env(
    driver: &Path,
    arena_path: &Path,
    records_path: &Path,
    compiler: &str,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    let cc_value = format!(
        "{driver} cc-shim {arena} {records} {compiler}",
        driver = driver.display(),
        arena = arena_path.display(),
        records = records_path.display(),
    );
    env.insert("CC".to_owned(), cc_value);
    env
}

fn take_key(bytes: &[u8], cursor: &mut usize) -> Result<Key, String> {
    let raw = take_raw(bytes, cursor, 32)?;
    let mut arr = [0_u8; 32];
    arr.copy_from_slice(raw);
    Ok(Key::from_bytes(arr))
}

fn take_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, String> {
    let raw = take_raw(bytes, cursor, 4)?;
    let mut arr = [0_u8; 4];
    arr.copy_from_slice(raw);
    Ok(u32::from_le_bytes(arr))
}

fn take_raw<'a>(bytes: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], String> {
    if *cursor + len > bytes.len() {
        return Err("the native prior record is short".to_owned());
    }
    let slice = &bytes[*cursor..*cursor + len];
    *cursor += len;
    Ok(slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_native_prior_record_roundtrips() {
        let prior = NativePrior {
            key: Key::of(b"native key"),
            compiler: Key::of(b"cc 13"),
            flags: vec!["-O2".to_owned(), "-fPIC".to_owned(), "-c".to_owned()],
            source: Key::of(b"foo.c"),
            object: Key::of(b"object bytes"),
        };
        let bytes = prior.encode();
        let decoded = NativePrior::decode(&bytes).expect("the prior decodes");
        assert_eq!(decoded.key, prior.key);
        assert_eq!(decoded.compiler, prior.compiler);
        assert_eq!(decoded.flags, prior.flags);
        assert_eq!(decoded.source, prior.source);
        assert_eq!(decoded.object, prior.object);
    }

    #[test]
    fn the_prior_key_is_stable_and_distinct() {
        let a = native_prior_key(&Key::of(b"key a"));
        let b = native_prior_key(&Key::of(b"key b"));
        assert_ne!(a, b, "distinct native keys file under distinct slots");
        assert_eq!(
            a,
            native_prior_key(&Key::of(b"key a")),
            "the slot is stable"
        );
    }

    #[test]
    fn parse_cc_argv_picks_the_source_output_and_flags() {
        let args: Vec<String> = [
            "-c".to_owned(),
            "foo.c".to_owned(),
            "-o".to_owned(),
            "foo.o".to_owned(),
            "-O2".to_owned(),
            "-fPIC".to_owned(),
        ]
        .to_vec();
        let parsed = parse_cc_argv(&args).expect("the argv parses");
        assert_eq!(parsed.source, PathBuf::from("foo.c"));
        assert_eq!(parsed.output, PathBuf::from("foo.o"));
        assert_eq!(parsed.flags, vec!["-c", "-O2", "-fPIC"]);
    }

    #[test]
    fn parse_cc_argv_rejects_an_argv_with_no_source() {
        let args: Vec<String> = ["-c".to_owned(), "-o".to_owned(), "foo.o".to_owned()].to_vec();
        assert!(parse_cc_argv(&args).is_err());
    }

    #[test]
    fn parse_cc_argv_rejects_an_argv_with_no_output() {
        let args: Vec<String> = ["-c".to_owned(), "foo.c".to_owned()].to_vec();
        assert!(parse_cc_argv(&args).is_err());
    }

    #[test]
    fn the_route_sends_a_compile_to_the_cache_and_probes_through() {
        // The §3.3 routing the real `cc` crate forces: a compile-to-object
        // invocation (one source, `-o`, `-c`) is the cache's noun; a flag
        // probe (`is_flag_supported` runs `$CC -c probe.c` with no `-o`) and
        // a tool query (`--version`) pass through to the real compiler. The
        // landed shim hard-errored on the probe's missing `-o`
        // (`parse_cc_argv_rejects_an_argv_with_no_output`), so every real-cc
        // build died at tool detection — this classification is the fix.
        let compile: Vec<String> = [
            "-c".to_owned(),
            "src.c".to_owned(),
            "-o".to_owned(),
            "src.o".to_owned(),
            "-O2".to_owned(),
            "-fPIC".to_owned(),
        ]
        .to_vec();
        assert!(
            matches!(route_cc_argv(&compile), ShimRoute::Compile(_)),
            "a compile-to-object argv routes to the cache"
        );
        let probe: Vec<String> = ["-c".to_owned(), "probe.c".to_owned()].to_vec();
        assert!(
            matches!(route_cc_argv(&probe), ShimRoute::Passthrough),
            "a flag probe (no -o) passes through: the real cc answers it"
        );
        let query: Vec<String> = vec!["--version".to_owned()];
        assert!(
            matches!(route_cc_argv(&query), ShimRoute::Passthrough),
            "a tool query passes through"
        );
        let multi_source: Vec<String> = [
            "-c".to_owned(),
            "a.c".to_owned(),
            "b.c".to_owned(),
            "-o".to_owned(),
            "out.o".to_owned(),
        ]
        .to_vec();
        assert!(
            matches!(route_cc_argv(&multi_source), ShimRoute::Passthrough),
            "a multi-source drive is not a single-object compile: passthrough"
        );
        // The route and the parse agree on what a source is: a `-D` value
        // ending in `.c` is a flag, never a source.
        let define: Vec<String> = [
            "-c".to_owned(),
            "src.c".to_owned(),
            "-o".to_owned(),
            "src.o".to_owned(),
            "-DNAME=value.c".to_owned(),
        ]
        .to_vec();
        assert!(
            matches!(route_cc_argv(&define), ShimRoute::Compile(_)),
            "a -D flag value ending in .c is not a second source"
        );
    }

    #[test]
    fn the_shim_env_names_the_driver_subcommand_and_cas_paths() {
        let env = shim_env(
            Path::new("/bin/smelt-driver"),
            Path::new("/ws/arena.cas"),
            Path::new("/ws/records.cas"),
            "cc",
        );
        let cc = env.get("CC").expect("CC is set");
        assert!(cc.contains("cc-shim"), "CC routes through the shim: {cc}");
        assert!(
            cc.contains("/ws/arena.cas"),
            "CC carries the arena path: {cc}"
        );
        assert!(
            cc.contains("/ws/records.cas"),
            "CC carries the records path: {cc}",
        );
        assert!(cc.ends_with(" cc"), "CC carries the real compiler: {cc}");
    }
}
