//! Build-script rerun keying: the declared inputs reach the run and its
//! reader.
//!
//! §3.2 "`build.rs` scripts" of `docs/ARCHITECTURE.md`:
//!
//! > "Run sandboxed; the files/env they declare (`cargo:rerun-if-changed`,
//! >  `cargo:rerun-if-env-changed`) are keyed. Outputs cached by content.‌
//! >  The script's `OUT_DIR` contents join the key of the crate that reads
//! >  them.‌"
//!
//! [`drive_rerun`] is the deterministic core for that clause. The sandboxed
//! execution of the script is the driver's job; what the store needs is the
//! keying and cache contract the run owes it, and that is what this module
//! holds. The script declares its inputs (files under
//! [`Group::Source`](crate::Group::Source), env values under
//! [`Group::Env`](crate::Group::Env) — the §1.4 groups `smelt why` diffs);
//! the oracle holds the clause to its three visible commitments:
//!
//! * "the files/env they declare … are keyed": the run's key
//!   ([`rerun_key`]) covers the script digest and every declared input, so
//!   a declared file that changes moves the key and forces the rerun, and
//!   identical declarations reuse the cached run. The decision compares the
//!   declarations against the stored prior run's — the same group-by-group
//!   merge [`crate::explain`] performs — and a declared input that changed
//!   while the core still reports a cache hit is
//!   [`RerunViolation::StaleReuse`]: the reader would compile against the
//!   previous script's outputs.
//! * "Outputs cached by content": the outputs are content-addressed
//!   records — [`Tag::Blob`](crate::Tag::Blob) records whose key is the
//!   BLAKE3 of their bytes. The store enforces that itself
//!   ([`Store::insert`](crate::Store::insert) rejects a mismatched key),
//!   so the contract is the store's invariant, not a convention here.
//! * "`OUT_DIR` contents join the key of the crate that reads them":
//!   [`join_out_dir`] folds the `OUT_DIR` digest into the reading unit's key,
//!   so a rebuilt `OUT_DIR` moves the reader and a byte-identical one does
//!   not. A reader keyed without the join is
//!   [`RerunViolation::UnjoinedOutDir`] — §3.6 invariant 1 ("a key that
//!   misses an input is a bug"): the crate's build identity would miss an
//!   input it reads.
//!
//! Both checks carry a planted control (§3.7: "If a mutation survives, the
//! test lacks teeth and is fixed before the feature lands"):
//! [`planted_stale_reuse`] and [`planted_unjoined_out_dir`] re-run the
//! fixture with one bug planted each and must be caught.

use crate::format::Key;
use crate::why::{Group, ReadList, explain};

/// The domain label every build-script run key is hashed under, so a rerun
/// key can never alias a blob, read-list, or compile key hashed from the
/// same fields.
const RERUN_LABEL: &str = "smelt rerun 1";

/// The domain label for the `OUT_DIR` join, so a reader key built here can
/// never alias a unit key or a rerun key hashed from the same bytes.
const READER_LABEL: &str = "smelt reader 1";

/// An invariant the rerun oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RerunViolation {
    /// A declared input changed but the core reused the cached run: the
    /// reader would compile against the previous script's outputs.
    StaleReuse,
    /// A reader of the script's outputs was keyed without the `OUT_DIR`
    /// join: its build identity misses an input it reads (§3.6
    /// invariant 1).
    UnjoinedOutDir,
}

/// One build-script run the core decides on: the script's digest, the
/// reader it feeds, the declarations, and the `OUT_DIR` its last run
/// produced.
#[derive(Clone, Debug)]
pub struct RerunOp {
    /// The build script's content digest: who ran.
    pub script: Key,
    /// The reading unit's key — the `package × profile × target` identity
    /// [`crate::ingest`] builds — the `OUT_DIR` digest joins into.
    pub unit: Key,
    /// The stored declarations of the prior run, when one is on record.
    pub prior: Option<ReadList>,
    /// The declarations this run makes: `cargo:rerun-if-changed` files
    /// under [`Group::Source`], `cargo:rerun-if-env-changed` values under
    /// [`Group::Env`].
    pub declared: ReadList,
    /// The `OUT_DIR` contents' digest from the last run.
    pub out_dir: Key,
    /// Planted bug: reuse the cached run though a declaration changed.
    pub stale: bool,
    /// Planted bug: key the reader without the `OUT_DIR` join.
    pub joined: bool,
}

/// The decision and the keying for one driven build-script run.
#[derive(Clone, Debug)]
pub struct RerunReport {
    /// Whether the script must run: no prior record, or a declaration
    /// changed. A planted [`RerunViolation::StaleReuse`] forces this to
    /// `false` against the decision.
    pub rerun: bool,
    /// The run's key — the script digest and every declared input — under
    /// which the run's records live.
    pub key: Key,
    /// The reading unit's key with the `OUT_DIR` digest joined in, or `None`
    /// when the [`RerunViolation::UnjoinedOutDir`] plant is on.
    pub reader_key: Option<Key>,
    /// Every violation, in detection order.
    pub violations: Vec<RerunViolation>,
}

/// The §3.2 run key: `BLAKE3("smelt rerun 1", script, declared reads)`.
/// Each part is a length-prefixed part of a domain-separated BLAKE3
/// ([`Key::domain`]), so two scripts — or two declaration sets — never
/// alias.
#[must_use]
pub fn rerun_key(script: &Key, declared: &ReadList) -> Key {
    Key::domain(RERUN_LABEL, &[script.as_bytes(), declared.key().as_bytes()])
}

/// The §3.2 `OUT_DIR` join: `BLAKE3("smelt reader 1", unit key, out-dir
/// digest)`. A rebuilt `OUT_DIR` moves the reader's key; a byte-identical
/// `OUT_DIR` leaves it alone.
#[must_use]
pub fn join_out_dir(unit: &Key, out_dir: &Key) -> Key {
    Key::domain(READER_LABEL, &[unit.as_bytes(), out_dir.as_bytes()])
}

/// Drive the §3.2 contract over one build-script run. The honest run
/// decides rerun-or-reuse by diffing the declarations against the prior
/// run's stored ones, keys the run over the script and its declarations,
/// and hands back the reader key with the `OUT_DIR` digest joined in.
#[must_use]
pub fn drive_rerun(op: &RerunOp) -> RerunReport {
    let needed = match &op.prior {
        None => true,
        Some(prior) => !explain(prior, &op.declared).is_clean(),
    };
    let rerun = if op.stale { false } else { needed };

    let mut violations = Vec::new();
    if needed && !rerun {
        violations.push(RerunViolation::StaleReuse);
    }
    let reader_key = if op.joined {
        Some(join_out_dir(&op.unit, &op.out_dir))
    } else {
        violations.push(RerunViolation::UnjoinedOutDir);
        None
    };

    RerunReport {
        rerun,
        key: rerun_key(&op.script, &op.declared),
        reader_key,
        violations,
    }
}

/// The §3.2 fixture: a `config.rs`-emitting build script, the inputs it
/// declares (one `cargo:rerun-if-changed` config file, one
/// `cargo:rerun-if-env-changed` feature flag), and the `OUT_DIR` digest its
/// last run produced. No prior record is on file — the first drive reruns;
/// a caller stores the declarations afterwards and feeds them back as
/// `prior` for the cache-hit path. Honest run: the script reruns when the
/// declarations move, reuses the cache when they do not, and its reader
/// keys with the join in.
#[must_use]
pub fn rerun_schedule() -> RerunOp {
    let mut declared = ReadList::new();
    declared.push(Group::Source, Key::of(b"config/base.toml"));
    declared.push(Group::Env, Key::of(b"SMELT_FEATURE=x"));
    RerunOp {
        script: Key::of(b"build.rs"),
        unit: Key::of(b"reader crate"),
        prior: None,
        declared,
        out_dir: Key::of(b"`OUT_DIR` bytes"),
        stale: false,
        joined: true,
    }
}

/// The planted-bug control for "the files/env they declare … are keyed":
/// the fixture re-run with a declared input changed and the core still
/// reusing the cached run. A correct oracle catches
/// [`RerunViolation::StaleReuse`].
#[must_use]
pub fn planted_stale_reuse() -> RerunReport {
    let mut op = rerun_schedule();
    op.declared
        .push(Group::Env, Key::of(b"SMELT_FEATURE=changed"));
    op.stale = true;
    drive_rerun(&op)
}

/// The planted-bug control for "`OUT_DIR` contents join the key of the crate
/// that reads them": the fixture re-run with the reader keyed without the
/// join. A correct oracle catches [`RerunViolation::UnjoinedOutDir`].
#[must_use]
pub fn planted_unjoined_out_dir() -> RerunReport {
    let mut op = rerun_schedule();
    op.joined = false;
    drive_rerun(&op)
}
