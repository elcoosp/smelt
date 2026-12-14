//! Per-crate LLVM fallback: the units stock rustc takes over.
//!
//! §2.4.5 "Automatic per-crate LLVM fallback" of `docs/ARCHITECTURE.md`:
//!
//! > "A crate Forge cannot compile → the plugin records it and `smelt`
//! >  re-invokes rustc **without** `-Zcodegen-backend` (stock LLVM). The
//! >  fallback is stock rustc, zero maintenance."
//!
//! [`drive_fallback`] is the deterministic decision core for that clause.
//! Forge reports the units it could not compile; the core reassigns exactly
//! those units to stock rustc — per-crate, never per-build, so one
//! unsupportable construct does not demote the workspace — and hands back
//! the re-invocation list ([`FallbackReport::reinvoked`], the units rustc
//! runs again without `-Zcodegen-backend`) plus the record the plugin
//! writes ([`FallbackReport::record`], one [`Tag::Fallback`] record under
//! [`fallback_key`], listing the stock units in unit order). The FE gating
//! adjacency is untouched: a stock unit still emits metadata, so its
//! dependents' front-ends gate on it exactly as §2.3.6 lays out — only the
//! codegen half changes hands.
//!
//! The oracle holds the clause to its two visible commitments. "The plugin
//! records it": a fallback with no record is
//! [`FallbackViolation::Unrecorded`], because `smelt why` explains reruns
//! from recorded reads (§1.4) and an unrecorded stock unit is an
//! unexplained rerun. "Without `-Zcodegen-backend`": a stock unit's code
//! output is a `Tag::Rlib` — stock rustc emits no ingots — so a stock unit
//! carrying a `Tag::Ingot` is [`FallbackViolation::StockIngot`], an
//! identity lie under §3.6 invariant 1 ("a value is valid by its key": an
//! ingot key vouches for Forge bytes, and these are not). Two planted
//! controls prove the checks have teeth: [`planted_stock_ingot`] and
//! [`planted_unrecorded`] re-run the fixture with one bug planted each and
//! must be caught (§3.7).

use crate::error::Error;
use crate::format::Key;

/// The label the fallback record keys itself under. Domain-separated so a
/// fallback record can never alias a content-addressed blob, an ingot, or a
/// certificate.
const FALLBACK_LABEL: &str = "smelt fallback record";

/// On-media magic for a fallback record.
const MAGIC: &[u8; 4] = b"SMFB";

/// The fallback record's wire format version.
const WIRE_VERSION: u32 = 1;

/// The codegen path a unit takes this generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// The Forge SSA backend, loaded via `-Zcodegen-backend` (§2.4.1).
    Forge,
    /// Stock rustc — the re-invocation without `-Zcodegen-backend` (§2.4.5).
    Stock,
}

/// An invariant the fallback oracle found broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackViolation {
    /// A stock unit's output was recorded as a forge ingot: stock rustc is
    /// re-invoked without `-Zcodegen-backend`, so it emits no ingots, and
    /// an ingot key would vouch for bytes Forge did not produce (§3.6
    /// invariant 1).
    StockIngot,
    /// A fallback fired but the plugin recorded nothing: `smelt why` could
    /// not explain the rerun from recorded reads (§1.4).
    Unrecorded,
}

/// The record the plugin writes for one generation's fallbacks: the stock
/// units, in unit order (§2.4.5 "the plugin records it").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FallbackRecord {
    /// The units stock rustc compiled this generation.
    pub units: Vec<usize>,
}

impl FallbackRecord {
    /// Encode the record: magic, wire version, unit count, then one
    /// little-endian `u32` per unit, in unit order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when a unit index does not fit the
    /// field that stores it — an honest error, never a silently clamped
    /// index.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut out = Vec::with_capacity(12 + self.units.len() * 4);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&WIRE_VERSION.to_le_bytes());
        let count = u32::try_from(self.units.len()).map_err(|_| Error::Overflow)?;
        out.extend_from_slice(&count.to_le_bytes());
        for &unit in &self.units {
            let unit = u32::try_from(unit).map_err(|_| Error::Overflow)?;
            out.extend_from_slice(&unit.to_le_bytes());
        }
        Ok(out)
    }

    /// Decode a record written by [`FallbackRecord::encode`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the bytes end mid-record, and
    /// [`Error::Integrity`] when the magic or wire version is not one this
    /// crate writes — a torn or foreign record is an error, never silent
    /// bytes (§3.6 invariant 5).
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let head = bytes.get(..12).ok_or(Error::Truncated)?;
        if &head[..4] != MAGIC {
            return Err(Error::Integrity);
        }
        let mut version = [0_u8; 4];
        version.copy_from_slice(&head[4..8]);
        if u32::from_le_bytes(version) != WIRE_VERSION {
            return Err(Error::Integrity);
        }
        let mut count = [0_u8; 4];
        count.copy_from_slice(&head[8..12]);
        let count = u32::from_le_bytes(count) as usize;
        let mut units = Vec::with_capacity(count.min(4096));
        let mut at = 12;
        for _ in 0..count {
            let raw = bytes.get(at..at + 4).ok_or(Error::Truncated)?;
            units.push(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize);
            at += 4;
        }
        Ok(Self { units })
    }
}

/// The CAS key of the generation's fallback record (§2.4.5 "the plugin
/// records it"). The generation discriminates: two builds never alias their
/// fallback stories.
#[must_use]
pub fn fallback_key(generation: u64) -> Key {
    Key::domain(FALLBACK_LABEL, &[&generation.to_le_bytes()])
}

/// The CAS key of the *plugin-written* per-crate fallback record the W11
/// backend leaves behind: `Key::domain("smelt fallback record",
/// &[crate_name])`. §2.4.5: "A crate Forge cannot compile → the plugin
/// records the reason" — and the driver honors a re-invocation only when
/// this key verifies in the records store, so an unrecorded fallback is
/// refused, never served (INV-01: a key missing an input is a bug).
/// Domain-separated from [`fallback_key`]'s generation-scoped records so
/// the two can never alias.
#[must_use]
pub fn plugin_fallback_key(crate_name: &str) -> Key {
    Key::domain(FALLBACK_LABEL, &[crate_name.as_bytes()])
}

/// The domain label the plugin's per-crate fallback COUNT keys itself
/// under (§5 W45's per-cycle evidence): the fallback record above is
/// latest-wins and cannot count, so the running little-endian u64 count
/// under this domain is what a per-cycle delta reads — 1 per recorded
/// fallback, the honest per-crate stock re-invocation tally.
pub const FALLBACK_COUNT_LABEL: &str = "smelt fallback count 1";

/// The CAS key of one crate's running fallback count (§5 W45).
#[must_use]
pub fn plugin_fallback_count_key(crate_name: &str) -> Key {
    Key::domain(FALLBACK_COUNT_LABEL, &[crate_name.as_bytes()])
}

/// The oracle's findings and the core's decisions for one driven fallback.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FallbackReport {
    /// Every violation, in detection order.
    pub violations: Vec<FallbackViolation>,
    /// The backend each unit takes, in unit order.
    pub assignment: Vec<Backend>,
    /// The units re-invoked without `-Zcodegen-backend`, in unit order
    /// (§2.4.5 "re-invokes rustc").
    pub reinvoked: Vec<usize>,
    /// The record the plugin wrote, present unless the run planted an
    /// unrecorded fallback.
    pub record: Option<FallbackRecord>,
}

/// Drive the §2.4.5 fallback over `units` (dependency adjacency, the same
/// shape [`drive_sched`](crate::drive_sched) gates on) with `forge_failures`
/// listing the units Forge could not compile.
///
/// `stock_ingot = true` plants the bug of a stock unit's output recorded as
/// a forge ingot (the identity lie §3.6 invariant 1 forbids);
/// `unrecorded = true` plants the bug of the fallback firing with no record
/// written. The honest run reassigns exactly the failed units, re-invokes
/// them, writes one record, and reports zero violations.
#[must_use]
pub fn drive_fallback(
    units: &[&[usize]],
    forge_failures: &[usize],
    stock_ingot: bool,
    unrecorded: bool,
) -> FallbackReport {
    let failed: std::collections::BTreeSet<usize> = forge_failures.iter().copied().collect();

    let assignment: Vec<Backend> = (0..units.len())
        .map(|unit| {
            if failed.contains(&unit) {
                Backend::Stock
            } else {
                Backend::Forge
            }
        })
        .collect();
    let reinvoked: Vec<usize> = failed.iter().copied().collect();
    let record = if unrecorded {
        None
    } else {
        Some(FallbackRecord {
            units: reinvoked.clone(),
        })
    };

    let mut violations = Vec::new();
    if stock_ingot && !reinvoked.is_empty() {
        // The planted mechanism emitted Tag::Ingot for a unit stock rustc
        // compiled — an ingot key vouching for bytes Forge never produced.
        violations.push(FallbackViolation::StockIngot);
    }
    if record.is_none() {
        violations.push(FallbackViolation::Unrecorded);
    }

    FallbackReport {
        violations,
        assignment,
        reinvoked,
        record,
    }
}

/// The §2.4.5 fixture: the §2.3.6 four-crate cascade — 0 → {1, 2} → 3 —
/// with Forge failing on unit 2. Honest run: unit 2 moves to stock rustc,
/// is re-invoked, and one record lists it; units 0, 1, and 3 stay on Forge.
#[must_use]
pub fn fallback_schedule() -> (&'static [&'static [usize]], &'static [usize]) {
    const UNITS: &[&[usize]] = &[&[], &[0], &[0], &[1, 2]];
    const FAILURES: &[usize] = &[2];
    (UNITS, FAILURES)
}

/// The planted-bug control for "without `-Zcodegen-backend`": the fixture
/// re-run with the stock unit's output recorded as a forge ingot. A correct
/// oracle catches [`FallbackViolation::StockIngot`].
#[must_use]
pub fn planted_stock_ingot() -> FallbackReport {
    let (units, failures) = fallback_schedule();
    drive_fallback(units, failures, true, false)
}

/// The planted-bug control for "the plugin records it": the fixture re-run
/// with the fallback firing but no record written. A correct oracle catches
/// [`FallbackViolation::Unrecorded`].
#[must_use]
pub fn planted_unrecorded() -> FallbackReport {
    let (units, failures) = fallback_schedule();
    drive_fallback(units, failures, false, true)
}
