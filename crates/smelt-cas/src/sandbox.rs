//! Proc-macro sandbox keying: the reads a macro performed reach its result.
//!
//! §3.1 "proc-macros" of `docs/ARCHITECTURE.md`:
//!
//! > "Proc-macros run in a sandbox (Wasmtime for pure-Rust; hypervisor
//! >  micro-VM for those linking C). **Every read they perform is recorded
//! >  and becomes part of the result's key.** A crate that loads a
//! >  manifest-reading macro is keyed checkout-local (forge's
//! >  `loads_manifest_reader`).‌ A proc-macro the backend can't build falls
//! >  back to stock rustc."
//!
//! [`drive_sandbox`] is the deterministic core for that clause. The
//! execution itself — the Wasmtime instance, the micro-VM — is the driver's
//! job; what the store needs is the contract the sandbox owes it, and that
//! is what this module holds. The sandbox hands over the [`ReadList`] it
//! recorded (file reads under [`Group::Source`](crate::Group::Source), env
//! reads under [`Group::Env`](crate::Group::Env) — the §1.4 groups `smelt
//! why` diffs), the reads the harness observed it serve, and the stock
//! record when Forge could not build the macro. The oracle then holds the
//! clause to its three visible commitments:
//!
//! * "recorded and becomes part of the result's key": a served read missing
//!   from the recorded ledger is [`SandboxViolation::MissedRead`] — §3.6
//!   invariant 1 ("a key that misses an input is a bug") — because a store
//!   probe under the result key would serve one run's expansion for
//!   another's. The honest run computes the key over the recorded ledger
//!   ([`sandbox_key`]), so equal reads always reopen one expansion.
//! * "keyed checkout-local": a macro that loads a manifest reader keys with
//!   the checkout identity folded in (`loads_manifest_reader`), so two
//!   checkouts holding byte-identical content still get distinct keys —
//!   one checkout's expansion is never served to another whose manifest
//!   differs. Keying such a macro content-only is
//!   [`SandboxViolation::CrossCheckout`]. A macro without a manifest reader
//!   keys by content only, so its expansion stays reusable across
//!   checkouts.
//! * "falls back to stock rustc": a backend failure routes the macro
//!   through the §2.4.5 machinery — the generation's
//!   [`FallbackRecord`](crate::FallbackRecord) must carry the proc-macro's
//!   unit, or `smelt why` cannot explain the stock rerun. A failing macro
//!   with no record is [`SandboxViolation::UnrecordedFallback`].
//!
//! Two commitments carry a planted control (§3.7: "If a mutation survives,
//! the test lacks teeth and is fixed before the feature lands"):
//! [`planted_missed_read`] and [`planted_cross_checkout`] re-run the fixture
//! with one bug planted each and must be caught; the third clause is planted
//! by dropping the record ([`planted_unrecorded_fallback`]).

use crate::fallback::FallbackRecord;
use crate::format::Key;
use crate::why::{Group, ReadList};

/// The domain label every proc-macro result key is hashed under, so a
/// sandbox key can never alias a blob, read-list, or compile key hashed
/// from the same fields.
const SANDBOX_LABEL: &str = "smelt sandbox 1";

/// An invariant the sandbox oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxViolation {
    /// A read the sandbox served is missing from the recorded ledger: the
    /// result key misses an input, and a probe under it would serve one
    /// run's expansion for another's (§3.6 invariant 1).
    MissedRead,
    /// A macro that loads a manifest reader was keyed content-only: its
    /// expansion would be served across checkouts whose manifest differs
    /// (§3.1 "keyed checkout-local").
    CrossCheckout,
    /// Forge could not build the macro but the §2.4.5 fallback record does
    /// not carry it: the stock rerun is an unexplained rerun (§1.4).
    UnrecordedFallback,
}

/// One proc-macro expansion the sandbox keyed, with the ledger it recorded.
#[derive(Clone, Debug)]
pub struct SandboxOp {
    /// The compiled proc-macro dylib's content key: who expanded.
    pub macro_dylib: Key,
    /// The input token stream's digest: what was expanded.
    pub input: Key,
    /// The ledger the sandbox recorded: every read it claims the macro
    /// performed, grouped the way [`crate::explain`] diffs them.
    pub recorded: ReadList,
    /// Forge's `loads_manifest_reader`: the macro reads the checkout's
    /// manifest, so its key must be checkout-local.
    pub loads_manifest_reader: bool,
    /// The checkout identity digest, folded into the key exactly when
    /// [`SandboxOp::loads_manifest_reader`] is set.
    pub checkout: Key,
    /// Planted bug: key the manifest-reading macro content-only.
    pub content_only: bool,
    /// Forge could not build this proc-macro: the §3.1 stock fallback.
    pub backend_failed: bool,
    /// The proc-macro's unit index in the build DAG, for the §2.4.5 record.
    pub unit: usize,
}

/// The oracle's findings and the keying decisions for one driven expansion.
#[derive(Clone, Debug)]
pub struct SandboxReport {
    /// The result key the expansion is stored under: content-keyed, or
    /// checkout-local when the macro reads the checkout.
    pub key: Key,
    /// The CAS key of the recorded ledger — a [`Tag::ReadList`] record, so
    /// `smelt why` can diff two runs' reads group by group.
    pub reads_key: Key,
    /// Whether the result key folds the checkout identity in.
    pub checkout_local: bool,
    /// The §2.4.5 record the honest run carries when Forge could not build
    /// the macro; `None` when the caller plants an unrecorded fallback.
    pub fallback: Option<FallbackRecord>,
    /// Every violation, in detection order.
    pub violations: Vec<SandboxViolation>,
}

/// The §3.1 result key: `BLAKE3("smelt sandbox 1", macro dylib, input,
/// recorded reads, checkout?)`. The checkout part joins exactly when
/// `checkout` is `Some` — the caller sets it precisely when the macro loads
/// a manifest reader (`checkout_local`) — and never otherwise, so a plain
/// macro's expansion stays reusable across checkouts. Each part is
/// length-prefixed ([`Key::domain`]), so the four inputs cannot alias.
#[must_use]
pub fn sandbox_key(
    macro_dylib: &Key,
    input: &Key,
    recorded: &ReadList,
    checkout: Option<&Key>,
) -> Key {
    let reads_key = recorded.key();
    match checkout {
        Some(checkout) => Key::domain(
            SANDBOX_LABEL,
            &[
                macro_dylib.as_bytes(),
                input.as_bytes(),
                reads_key.as_bytes(),
                checkout.as_bytes(),
            ],
        ),
        None => Key::domain(
            SANDBOX_LABEL,
            &[
                macro_dylib.as_bytes(),
                input.as_bytes(),
                reads_key.as_bytes(),
            ],
        ),
    }
}

/// Drive the §3.1 sandbox contract over one expansion. `op` is the
/// sandbox's claim (its recorded ledger, its manifest-reader flag, its
/// backend outcome); `served` is the ground truth the harness observed it
/// read; `stock` is the generation's fallback record, present when the
/// plugin wrote one.
///
/// The honest run keys the expansion over the recorded reads, folds the
/// checkout identity in exactly when the macro reads the manifest, and —
/// on a backend failure — reports the stock re-invocation the §2.4.5 record
/// carries. A served read the ledger missed, a manifest reader keyed
/// content-only, or a stock rerun with no record is a violation.
#[must_use]
pub fn drive_sandbox(
    op: &SandboxOp,
    served: &ReadList,
    stock: Option<&FallbackRecord>,
) -> SandboxReport {
    let checkout_local = op.loads_manifest_reader && !op.content_only;
    let checkout = checkout_local.then_some(&op.checkout);
    let key = sandbox_key(&op.macro_dylib, &op.input, &op.recorded, checkout);

    let mut violations = Vec::new();
    // §3.6 invariant 1: a key that misses an input is a bug. Per group, so
    // a read recorded under the wrong group cannot hide the miss.
    for group in Group::ALL {
        for &digest in served.group(group) {
            if !op.recorded.group(group).contains(&digest) {
                violations.push(SandboxViolation::MissedRead);
                break;
            }
        }
    }
    if op.loads_manifest_reader && op.content_only {
        violations.push(SandboxViolation::CrossCheckout);
    }
    let fallback = if op.backend_failed {
        let recorded = stock.is_some_and(|record| record.units.contains(&op.unit));
        if recorded {
            stock.cloned()
        } else {
            violations.push(SandboxViolation::UnrecordedFallback);
            None
        }
    } else {
        None
    };

    SandboxReport {
        key,
        reads_key: op.recorded.key(),
        checkout_local,
        fallback,
        violations,
    }
}

/// The §3.1 fixture: the `config-ext` derive — a manifest-reading
/// proc-macro (its sandbox read the manifest it keys on and one env value
/// it honours), its input stream, and the reads the harness served. Honest
/// run: the key folds the reads and the checkout in, and the oracle is
/// clean.
#[must_use]
pub fn sandbox_schedule() -> (SandboxOp, ReadList) {
    let mut recorded = ReadList::new();
    recorded.push(Group::Source, Key::of(b"Cargo.toml"));
    recorded.push(Group::Env, Key::of(b"SMELT_EXT_CONFIG=/ext.toml"));
    let op = SandboxOp {
        macro_dylib: Key::of(b"config-ext dylib"),
        input: Key::of(b"input tokens"),
        recorded,
        loads_manifest_reader: true,
        checkout: Key::of(b"checkout/alice"),
        content_only: false,
        backend_failed: false,
        unit: 3,
    };
    let served = op.recorded.clone();
    (op, served)
}

/// The planted-bug control for "recorded and becomes part of the result's
/// key": the fixture re-run with an env read served but never recorded. A
/// correct oracle catches [`SandboxViolation::MissedRead`].
#[must_use]
pub fn planted_missed_read() -> SandboxReport {
    let (op, mut served) = sandbox_schedule();
    served.push(Group::Env, Key::of(b"SMELT_EXT_CONFIG=/ext.toml.bak"));
    drive_sandbox(&op, &served, None)
}

/// The planted-bug control for "keyed checkout-local": the fixture re-run
/// with the manifest-reading macro keyed content-only. A correct oracle
/// catches [`SandboxViolation::CrossCheckout`].
#[must_use]
pub fn planted_cross_checkout() -> SandboxReport {
    let (mut op, served) = sandbox_schedule();
    op.content_only = true;
    drive_sandbox(&op, &served, None)
}

/// The planted-bug control for "falls back to stock rustc": the fixture
/// re-run with Forge failing on the macro and no §2.4.5 record written. A
/// correct oracle catches [`SandboxViolation::UnrecordedFallback`].
#[must_use]
pub fn planted_unrecorded_fallback() -> SandboxReport {
    let (mut op, served) = sandbox_schedule();
    op.backend_failed = true;
    drive_sandbox(&op, &served, None)
}
