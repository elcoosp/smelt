//! The reload edge of the §1.4 hot-reload loop (§5 W20).
//!
//! The loop's image step re-probes a crate's `Tag::IngotIndex` after the
//! driver re-ran the edited units (the W12 emit replaces the derivation:
//! "one `Tag::Ingot` record per emitted body … A new derivation replaces
//! the index"), and partitions the re-emitted set against what the
//! session's image already binds:
//!
//! * a key the session never saw whose symbol is unbound **links**
//!   (§2.5.6's zero-copy link — a new monomorphization joins the image);
//! * a key the session never saw whose symbol is already bound is a
//!   **changed body**: the §2.4.2 compile identity moved, the §2.5.6
//!   stable symbol did not — the new version hot-patches through the
//!   symbol's existing GOT entry (§2.5.4's one release store, the child's
//!   entry never re-binds);
//! * a key the session already bound is re-served **unchanged** — except
//!   when its body calls a callee this cycle moved: the §2.5.3 x86-64
//!   dialect patches direct `CALL rel32` sites against the callee's slot
//!   address at patch time (the `AArch64` dialect reaches the callee
//!   through the GOT, where the republished entry alone delivers the new
//!   code), so the reload re-publishes such callers against the new
//!   slots — to a fixpoint, so a caller of a re-published caller follows.
//!
//! Every record is fetched and vouched before anything mutates (INV-01:
//! "a key missing an input is a bug" — a half-served derivation refuses,
//! it never shortens the image), and every mutation ends in the §2.5.4
//! publish order the cas core journals (write → icache clean → sync-core
//! membarrier → one release store).

use std::collections::HashMap;
use std::fmt;

use smelt_cas::{CrateIngotIndex, FileStore, Image, Ingot, Key, Store, Tag, crate_ingot_index_key};

use crate::link::{IngotBinding, LinkError, fetch_vouched, is_control_kind};

/// What this session already linked: the §2.4.2 compile keys it fetched,
/// each mapped to the symbol its record vouches for. The reload reads it;
/// the caller extends it with the reload's own answers.
pub type LinkedKeys = HashMap<Key, u64>;

/// One crate's reload: the partition the re-emitted index forced, in
/// deterministic key order (INV-03).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrateReload {
    /// The crate name the index was published under.
    pub crate_name: String,
    /// New symbols bound: the §2.5.6 link's fresh bindings.
    pub linked: Vec<IngotBinding>,
    /// Changed bodies hot-patched: a new compile key for a bound symbol,
    /// republished through the symbol's existing GOT entry.
    pub patched: Vec<IngotBinding>,
    /// Unchanged records re-emitted anyway because a callee they call
    /// moved: re-published against the new slots, same keys, same
    /// records.
    pub republished: Vec<IngotBinding>,
    /// Records re-served under keys the session already bound whose
    /// bodies reached nothing that moved — untouched.
    pub unchanged: usize,
}

/// The kind of failure a reload's outcome names: the [`LinkError`] variant
/// the patch returned, distinguishable without discarding its reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReloadFailureKind {
    /// The crate carries no ingot index in the store.
    Missing,
    /// A record did not vouch for its key or the re-emitted set disagreed
    /// with the session's known bindings.
    Integrity,
    /// A store probe or the image patch failed.
    Store,
}

impl ReloadFailureKind {
    /// The kind's name for an outcome row.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Integrity => "integrity",
            Self::Store => "store",
        }
    }

    /// The kind of a [`LinkError`].
    #[must_use]
    pub fn of(error: &LinkError) -> Self {
        match error {
            LinkError::Missing(_) => Self::Missing,
            LinkError::Integrity(_) => Self::Integrity,
            LinkError::Store(_) => Self::Store,
        }
    }
}

impl fmt::Display for ReloadFailureKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One crate's reload outcome row: the partition the reload forced, or the
/// failure that refused it — never both, never neither.
///
/// A failed reload leaves the image on its previous version (the W74/W78
/// per-patch atomicity guarantee), so the loop can continue to the next
/// save. The failure is never swallowed: the row names the error's kind
/// and carries the full [`LinkError`] reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadOutcome {
    /// The crate name the index was published under.
    pub crate_name: String,
    /// The reload's record: the partition, or the error that refused it.
    pub result: Result<CrateReload, LinkError>,
}

impl ReloadOutcome {
    /// Whether the reload patched the crate (including a no-op reload whose
    /// records were all unchanged).
    #[must_use]
    pub fn is_patched(&self) -> bool {
        self.result.is_ok()
    }

    /// The error a failed reload returned, for a caller that wants it.
    #[must_use]
    pub fn error(&self) -> Option<&LinkError> {
        self.result.as_ref().err()
    }

    /// The kind of error a failed reload returned.
    #[must_use]
    pub fn failure_kind(&self) -> Option<ReloadFailureKind> {
        self.error().map(ReloadFailureKind::of)
    }

    /// The partition, or the refusal error.
    ///
    /// # Errors
    ///
    /// Returns the [`LinkError`] the reload refused with.
    pub fn into_result(self) -> Result<CrateReload, LinkError> {
        self.result
    }
}

impl fmt::Display for ReloadOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.result {
            Ok(reload) => write!(
                formatter,
                "{}: patched ({} linked, {} patched, {} republished, {} unchanged)",
                self.crate_name,
                reload.linked.len(),
                reload.patched.len(),
                reload.republished.len(),
                reload.unchanged
            ),
            Err(error) => write!(
                formatter,
                "{}: failed ({}): {error}",
                self.crate_name,
                ReloadFailureKind::of(error)
            ),
        }
    }
}

/// Reload one crate and keep the failure as an outcome row instead of
/// returning it: a failed patch leaves the image on its previous version
/// and reports `failed-with-reason`, so the loop can continue to the next
/// save.
///
/// The failure is recorded, not hidden: [`ReloadOutcome::error`] and
/// [`ReloadOutcome::failure_kind`] expose the [`LinkError`] and its kind.
/// `moved` is truncated to its pre-reload length on failure, so a refused
/// reload never leaves spurious relocations for the next crate to follow.
#[must_use]
pub fn reload_crate_ingots_outcome(
    store: &FileStore,
    image: &mut Image,
    crate_name: &str,
    known: &LinkedKeys,
    moved: &mut Vec<u64>,
) -> ReloadOutcome {
    let moved_before = moved.len();
    match reload_crate_ingots(store, image, crate_name, known, moved) {
        Ok(reload) => ReloadOutcome {
            crate_name: crate_name.to_owned(),
            result: Ok(reload),
        },
        Err(error) => {
            moved.truncate(moved_before);
            ReloadOutcome {
                crate_name: crate_name.to_owned(),
                result: Err(error),
            }
        }
    }
}

/// Reload one crate's re-emitted ingot set from the real store into
/// `image`, against the keys the session already linked.
///
/// The crate's replaced `Tag::IngotIndex` names the new derivation; every
/// named record is fetched and vouched (INV-01) before any mutation, then
/// partitioned — links, hot patches, caller re-publications, unchanged —
/// in key order.
///
/// `moved` carries the symbols whose slots this *cycle* relocated, across
/// every crate the session reloads in it: a caller in crate B whose
/// callee moved in crate A must follow (the §2.5.3 x86-64 dialect's
/// direct-call sites resolve at patch time), and a re-published caller's
/// own callers follow it — to a fixpoint over the shared set. The session
/// starts each cycle with an empty set; the reloads append to it.
///
/// # Errors
///
/// Returns [`LinkError::Missing`] when the crate has no index,
/// [`LinkError::Integrity`] when a record does not vouch for its key or
/// names a symbol the session bound under a different key, and
/// [`LinkError::Store`] when a probe or an image mutation fails.
pub fn reload_crate_ingots(
    store: &FileStore,
    image: &mut Image,
    crate_name: &str,
    known: &LinkedKeys,
    moved: &mut Vec<u64>,
) -> Result<CrateReload, LinkError> {
    let index_key = crate_ingot_index_key(crate_name);
    let Some((index_tag, index_bytes)) = store.get(&index_key)? else {
        return Err(LinkError::Missing(format!(
            "`{crate_name}` carries no ingot index in the store"
        )));
    };
    if !matches!(Tag::unpack(index_tag), Some((Tag::IngotIndex, _))) {
        return Err(LinkError::Integrity(format!(
            "the record at the `{crate_name}` index key is not an ingot index"
        )));
    }
    let index = CrateIngotIndex::decode(&index_bytes)?;

    // Fetch and vouch every named record before any mutation: the set is
    // complete or nothing happens (INV-01).
    let mut ingots = Vec::with_capacity(index.keys().len());
    for key in index.keys() {
        let ingot = fetch_vouched(store, key, crate_name)?;
        ingots.push((*key, ingot));
    }
    ingots.sort_by_key(|(key, _)| *key);

    let mut reload = CrateReload {
        crate_name: crate_name.to_owned(),
        linked: Vec::new(),
        patched: Vec::new(),
        republished: Vec::new(),
        unchanged: 0,
    };
    // The keys re-served under a binding the session already had and whose
    // body reached nothing that moved — the unchanged count at the end.
    let mut untouched: Vec<Key> = Vec::new();

    // Pass 1 — the partition the keys force (deterministic order, INV-03).
    for (key, ingot) in &ingots {
        let symbol = ingot.header().symbol;
        if let Some(&bound) = known.get(key) {
            if bound != symbol {
                return Err(LinkError::Integrity(format!(
                    "the re-emitted record at {key:?} vouches symbol {symbol}, \
                     the session bound {bound} under that key"
                )));
            }
            untouched.push(*key);
            continue;
        }
        let (binding, patched) = if image.binding(symbol).is_ok() {
            let binding = image.hot_patch(symbol, ingot).map_err(LinkError::from)?;
            moved.push(symbol);
            (binding, true)
        } else {
            (image.link(ingot).map_err(LinkError::from)?, false)
        };
        let entry = IngotBinding {
            key: *key,
            binding,
            cross_function: reaches_other_body(ingot),
        };
        if patched {
            reload.patched.push(entry);
        } else {
            reload.linked.push(entry);
        }
    }

    // Pass 2 — the callers of every moved symbol follow, to a fixpoint: a
    // re-published caller's own callers must follow it too, and a §2.5.5
    // relayout relocates slots the partition never named. The loop's two
    // detectors are the same set: symbols moved by a hot patch (pushed
    // above) and symbols the relayout relocated (their slot changed under
    // the cycle's feet, detected against the entry snapshot).
    let before: HashMap<u64, u64> = known
        .values()
        .filter_map(|symbol| image.binding(*symbol).ok().map(|b| (*symbol, b.slot_addr)))
        .collect();
    loop {
        let mut followed = relocated_since(&before, image, moved);
        for (key, ingot) in &ingots {
            let symbol = ingot.header().symbol;
            if moved.contains(&symbol) {
                continue;
            }
            let calls_moved = ingot
                .relocs()
                .iter()
                .any(|reloc| is_control_kind(reloc.kind_enum()) && moved.contains(&reloc.target));
            if !calls_moved {
                continue;
            }
            let binding = image.hot_patch(symbol, ingot).map_err(LinkError::from)?;
            moved.push(symbol);
            untouched.retain(|untouched_key| untouched_key != key);
            reload.republished.push(IngotBinding {
                key: *key,
                binding,
                cross_function: reaches_other_body(ingot),
            });
            followed = true;
        }
        if !followed {
            break;
        }
    }
    reload.unchanged = untouched.len();

    Ok(reload)
}

/// Whether the body reaches another bound body (a code-control relocation
/// the image routes through the GOT or a direct branch) — the same fact
/// the W16 link records.
fn reaches_other_body(ingot: &Ingot) -> bool {
    ingot
        .relocs()
        .iter()
        .any(|reloc| is_control_kind(reloc.kind_enum()))
}

/// The symbols whose slots the §2.5.5 relayout relocated under the
/// cycle's feet: a live slot that no longer matches the entry snapshot
/// moved without the partition naming it. Appends every relocation to
/// `moved` and reports whether any was found.
fn relocated_since(before: &HashMap<u64, u64>, image: &Image, moved: &mut Vec<u64>) -> bool {
    let mut found = false;
    for (symbol, slot) in before {
        if moved.contains(symbol) {
            continue;
        }
        if let Ok(binding) = image.binding(*symbol)
            && binding.slot_addr != *slot
        {
            moved.push(*symbol);
            found = true;
        }
    }
    found
}
