//! Native object cache: C/C++ `cc`-crate compilations live in the same CAS.
//!
//! §3.3 "C/C++ `cc`-crate dependencies" of `docs/ARCHITECTURE.md`:
//!
//! > "Native object compilations are content-addressed in the same CAS
//! >  (kache-style native cache). Objects link into ingots via the linker
//! >  stage; keyed by compiler + flags + source content. Cross-filesystem
//! >  restores copy (no hardlink) for mutable objects."
//!
//! [`drive_native`] is the deterministic core for that clause. The `cc`
//! invocation itself is the driver's job; what the store needs is the
//! keying and cache contract the native compile owes it, and that is what
//! this module holds. The oracle holds the clause to its three visible
//! commitments:
//!
//! * "keyed by compiler + flags + source content": the cache decision keys
//!   under [`native_key`] — the toolchain identity, the exact flag list in
//!   invocation order, and the source content digest. A cached record
//!   whose key no longer matches the recomputed one must not be served: a
//!   reuse across a moved key is [`NativeViolation::StaleReuse`] — §3.6
//!   invariant 1 ("a key that misses an input is a bug") — because the
//!   link would pull an object compiled without the new flag or source.
//! * "content-addressed in the same CAS … Objects link into ingots via
//!   the linker stage": the object lands as a
//!   [`Tag::NativeObject`](crate::Tag::NativeObject) record keyed by the
//!   BLAKE3 of the object bytes — the store enforces that key itself
//!   ([`Store::insert`](crate::Store::insert) rejects a mismatched key),
//!   so the "content-addressed" half is the store's invariant, not a
//!   convention here. The linker-stage half is this module's: an
//!   invocation that feeds an ingot resolves the object the link pulls
//!   (the cached record's on a hit, the fresh run's on a compile), and a
//!   link whose object record is not committed is
//!   [`NativeViolation::MissingLinkInput`].
//! * "Cross-filesystem restores copy (no hardlink) for mutable objects":
//!   the §2.2.4 ladder restores a native object through the `CoW` clone on
//!   the store's filesystem and a plain copy across a boundary —
//!   [`Method::Hardlink`] is reserved for immutable `.rlib` records. A
//!   native object restored through the hardlink rung is
//!   [`NativeViolation::HardlinkedObject`].
//!
//! The keyed and laddered commitments carry planted controls (§3.7: "If a
//! mutation survives, the test lacks teeth and is fixed before the feature
//! lands"): [`planted_stale_object`] and [`planted_hardlinked_restore`]
//! re-run the fixture with one bug planted each and must be caught; the
//! linker-stage commitment is planted by dropping the record
//! ([`planted_missing_link_input`]).

use crate::format::Key;
use crate::restore::Method;

/// The domain label every native cache key is hashed under, so a native
/// key can never alias a blob, rerun key, or compile key hashed from the
/// same fields.
const NATIVE_LABEL: &str = "smelt native 1";

/// An invariant the native-cache oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeViolation {
    /// A cached record was reused though its key moved: the link would
    /// pull an object compiled without the changed compiler, flag, or
    /// source (§3.6 invariant 1).
    StaleReuse,
    /// An ingot's linker stage pulls the object but the record is not
    /// committed under its content key: the link would serve nothing
    /// (§3.3 "Objects link into ingots via the linker stage", §3.6
    /// invariant 1).
    MissingLinkInput,
    /// A native object was restored through the hardlink rung: §3.3
    /// "Cross-filesystem restores copy (no hardlink) for mutable objects",
    /// and §2.2.4 reserves [`Method::Hardlink`] for immutable `.rlib`
    /// records.
    HardlinkedObject,
}

/// The prior record the cache ledger holds for a native compilation: the
/// §3.3 cache key it was keyed under and the object content key it
/// produced.
#[derive(Clone, Debug)]
pub struct NativeRecord {
    /// The cache key the record was keyed under ([`native_key`]).
    pub key: Key,
    /// The object record's content key: the BLAKE3 of the object bytes
    /// ([`Tag::NativeObject`](crate::Tag::NativeObject) is
    /// content-addressed).
    pub object: Key,
}

/// One native object compilation the core decides on: the toolchain
/// identity, the invocation, the object it produced, the ledger's prior
/// record, and the link and restore facts the harness observed.
#[derive(Clone, Debug)]
pub struct NativeOp {
    /// The toolchain identity digest: compiler path, version, target.
    pub compiler: Key,
    /// The exact flag list, in invocation order — `cc` flags are
    /// order-sensitive, so the key binds them as given.
    pub flags: Vec<String>,
    /// The C/C++ source content digest.
    pub source: Key,
    /// The object bytes' content key this run produced: the BLAKE3 of the
    /// object, under which the [`Tag::NativeObject`](crate::Tag::NativeObject)
    /// record lives.
    pub object: Key,
    /// The prior record the cache ledger holds, when one is on file.
    pub cached: Option<NativeRecord>,
    /// The ingot compile identity the object links into via the linker
    /// stage, when it feeds one.
    pub feeds: Option<Key>,
    /// The object content key actually committed in the store, when the
    /// record is there: the ground truth the harness observes. The linker
    /// stage pulls the record under the resolved object key
    /// ([`Tag::NativeObject`](crate::Tag::NativeObject)).
    pub committed_record: Option<Key>,
    /// The restore destination sits on another filesystem than the store.
    pub cross_fs: bool,
    /// Planted bug: reuse the cached record though its key moved.
    pub stale: bool,
    /// Planted bug: restore through the hardlink rung — reserved for
    /// immutable `.rlib` records, forbidden for mutable native objects.
    pub hardlink: bool,
}

/// The decision and the keying for one driven native compilation.
#[derive(Clone, Debug)]
pub struct NativeReport {
    /// Whether the cache serves the prior object; a fresh compile
    /// otherwise.
    pub hit: bool,
    /// The §3.3 cache key over compiler, flags, and source content — the
    /// key the ledger stores the record under.
    pub key: Key,
    /// The object content key the linker stage pulls: the cached record's
    /// on a hit, this run's on a compile. A planted
    /// [`NativeViolation::StaleReuse`] serves the cached object under a
    /// key that no longer describes it.
    pub object: Key,
    /// The §2.2.4 rung the restore ladder picks for this object: the `CoW`
    /// clone on the store's filesystem, a plain copy across one, and —
    /// under the [`NativeViolation::HardlinkedObject`] plant — the
    /// forbidden hardlink.
    pub restore: Method,
    /// Every violation, in detection order.
    pub violations: Vec<NativeViolation>,
}

/// The §3.3 cache key: `BLAKE3("smelt native 1", compiler, flags…,
/// source)`. Each part is length-prefixed ([`Key::domain`]), so compiler
/// identities, flag spellings, and source digests cannot alias, and the
/// flags bind in invocation order — `cc` flags are order-sensitive.
#[must_use]
pub fn native_key(compiler: &Key, flags: &[String], source: &Key) -> Key {
    let mut parts: Vec<&[u8]> = Vec::with_capacity(flags.len() + 2);
    parts.push(compiler.as_bytes());
    for flag in flags {
        parts.push(flag.as_bytes());
    }
    parts.push(source.as_bytes());
    Key::domain(NATIVE_LABEL, &parts)
}

/// Drive the §3.3 contract over one native compilation. `op` is the
/// invocation's claim (its inputs, the object it produced, the ledger's
/// prior record) plus the link and restore facts the harness observed.
///
/// The honest run keys the decision over compiler, flags, and source
/// content, serves the cached object only while the key holds, resolves
/// the object the linker stage pulls, and picks the restore rung the
/// ladder allows. A reuse across a moved key, a link whose object record
/// is not committed, or a hardlinked restore is a violation.
#[must_use]
pub fn drive_native(op: &NativeOp) -> NativeReport {
    let key = native_key(&op.compiler, &op.flags, &op.source);
    let honest_hit = op.cached.as_ref().is_some_and(|record| record.key == key);
    let hit = if op.stale {
        op.cached.is_some()
    } else {
        honest_hit
    };

    let mut violations = Vec::new();
    if op.stale && op.cached.is_some() && !honest_hit {
        violations.push(NativeViolation::StaleReuse);
    }
    // The object the linker stage pulls: the cached record's on a hit,
    // this run's on a fresh compile.
    let object = if hit {
        op.cached.as_ref().map_or(op.object, |record| record.object)
    } else {
        op.object
    };
    if op.feeds.is_some() && op.committed_record.as_ref() != Some(&object) {
        violations.push(NativeViolation::MissingLinkInput);
    }
    let restore = if op.hardlink {
        violations.push(NativeViolation::HardlinkedObject);
        Method::Hardlink
    } else if op.cross_fs {
        Method::Copy
    } else {
        Method::Clone
    };

    NativeReport {
        hit,
        key,
        object,
        restore,
        violations,
    }
}

/// The §3.3 fixture: the `cc` invocation that builds a `zstd`-style native
/// dependency for a crate's ingot — the toolchain identity, its flag list,
/// the source digest, and the object the run produced, feeding an ingot's
/// linker stage with its record committed. No cache record is on file —
/// the first drive compiles; a caller stores the ledger afterwards and
/// feeds it back as `cached` for the hit path. Honest run: the cache hits
/// while the cache key holds, the link pulls a committed object, and the
/// restore ladder picks the `CoW` clone.
#[must_use]
pub fn native_schedule() -> NativeOp {
    NativeOp {
        compiler: Key::of(b"cc 13 x86_64-linux-gnu"),
        flags: vec!["-O2".into(), "-fPIC".into()],
        source: Key::of(b"zstd decomposition source"),
        object: Key::of(b"native object bytes"),
        cached: None,
        feeds: Some(Key::of(b"ingot compile identity")),
        committed_record: Some(Key::of(b"native object bytes")),
        cross_fs: false,
        stale: false,
        hardlink: false,
    }
}

/// The planted-bug control for "keyed by compiler + flags + source
/// content": the fixture re-run with one flag added and the core still
/// reusing the cached record. A correct oracle catches
/// [`NativeViolation::StaleReuse`].
#[must_use]
pub fn planted_stale_object() -> NativeReport {
    let mut op = native_schedule();
    let prior_key = native_key(&op.compiler, &op.flags, &op.source);
    op.flags.push("-DZSTD_MULTITHREAD".into());
    op.cached = Some(NativeRecord {
        key: prior_key,
        object: op.object,
    });
    op.stale = true;
    drive_native(&op)
}

/// The planted-bug control for "Cross-filesystem restores copy (no
/// hardlink) for mutable objects": the fixture re-run with the restore
/// destination across a filesystem boundary and the ladder forcing the
/// hardlink rung. A correct oracle catches
/// [`NativeViolation::HardlinkedObject`].
#[must_use]
pub fn planted_hardlinked_restore() -> NativeReport {
    let mut op = native_schedule();
    op.cross_fs = true;
    op.hardlink = true;
    drive_native(&op)
}

/// The planted-bug control for "Objects link into ingots via the linker
/// stage": the fixture re-run with the object record never committed —
/// the linker stage would pull nothing. A correct oracle catches
/// [`NativeViolation::MissingLinkInput`].
#[must_use]
pub fn planted_missing_link_input() -> NativeReport {
    let mut op = native_schedule();
    op.committed_record = None;
    drive_native(&op)
}
