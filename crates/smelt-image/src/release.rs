//! The release artifact's execution edge (§2.5.6, §5 W22).
//!
//! §5 W22 assigns the release export its executable deliverable:
//!
//! > "Deliverables: content-hash-order compact layout; one-kernel-pass
//! >  cold write; executable produced from real ingots.
//! >  Acceptance: `m4_release.rs` — `smelt build --release` binary
//! >  executes; build-twice byte-identity (INV-03)."
//!
//! The exported artifact is the §2.5.6 release image the cas [`Release`]
//! core builds — ingot records in content-hash order under a deterministic
//! content UUID. This module is the edge that turns those bytes back into
//! executing code: the body is parsed record by record (`ingots_of`), each
//! record is vouched for by the compile key its header carries (the key
//! the release build emitted it under — INV-01), and the set is linked
//! into a caller-owned [`Image`] in **callee-first order** — the same
//! discipline the W16 store→image link keeps (`Image::link` refuses a
//! relocation naming an unbound symbol), derived here from the artifact
//! itself: a body's dependency symbols are its code-control relocations'
//! targets (`Bl|AdrpLdrGot|B|RipRel` — the §2.5.6 kinds the image resolves
//! through the GOT or a direct branch), and a deterministic topological
//! walk (Kahn's algorithm, ties broken by compile key) never links a
//! caller before its callee. Every link ends in the §2.5.4 release store;
//! the order is a pure function of the record set (INV-03).
//!
//! The module reads; it never touches the emit store — the artifact's
//! bytes are the only code source, which is what makes the release export
//! "executable produced from real ingots" rather than a pointer back into
//! the CAS.

use std::collections::BTreeMap;

use smelt_cas::{Image, Ingot, Key, Release, ingots_of};

use crate::link::{IngotBinding, LinkError, is_control_kind};

/// One crate-sized release link's outcome: every artifact record bound in
/// the deterministic callee-first order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseLink {
    /// One entry per record in the artifact, in link order.
    pub bindings: Vec<IngotBinding>,
}

/// Link every record the exported [`Release`] carries into `image`.
///
/// The artifact is parsed once, vouched, and walked in the deterministic
/// callee-first order the call graph induces; a record whose relocation
/// names a symbol the artifact does not carry is an integrity failure
/// (the release is a closed set — INV-01), and so is a call cycle the
/// order cannot linearize.
///
/// # Errors
///
/// Returns [`LinkError::Integrity`] when the body does not parse as ingot
/// records, a record's call target is missing from the artifact, or the
/// call graph cycles; [`LinkError::Store`] when the image link itself
/// fails.
pub fn link_release(release: &Release, image: &mut Image) -> Result<ReleaseLink, LinkError> {
    let ingots = ingots_of(release).map_err(|error| {
        LinkError::Integrity(format!(
            "the release body does not parse as ingots: {error}"
        ))
    })?;

    // The dependency view: each record's symbol and the symbols its
    // code-control relocations reach. `Image::link` refuses a relocation
    // naming an unbound symbol, so a caller must link after every callee
    // its record names.
    let mut by_symbol: BTreeMap<u64, Key> = BTreeMap::new();
    let mut by_key: BTreeMap<Key, Ingot> = BTreeMap::new();
    for (key, ingot) in &ingots {
        let previous = by_symbol.insert(ingot.header().symbol, *key);
        if previous.is_some() {
            return Err(LinkError::Integrity(format!(
                "the release carries two records under symbol {} (ICF dedup is the \
                 emit's business, not the artifact's)",
                ingot.header().symbol
            )));
        }
        by_key.insert(*key, ingot.clone());
    }

    // Callers depend on their callees; a target outside the artifact is a
    // torn release, and a record calling itself is recursion, not a
    // dependency (the image refuses an unbound self-target honestly if the
    // emit ever produces one).
    let mut dependents: BTreeMap<u64, Vec<Key>> = BTreeMap::new();
    let mut indegree: BTreeMap<Key, usize> = BTreeMap::new();
    for (key, ingot) in &ingots {
        let mut count = 0_usize;
        for reloc in ingot.relocs() {
            if !is_control_kind(reloc.kind_enum()) {
                continue;
            }
            if reloc.target == ingot.header().symbol {
                continue;
            }
            if !by_symbol.contains_key(&reloc.target) {
                return Err(LinkError::Integrity(format!(
                    "the release does not carry the callee symbol {} that the \
                     record at {key:?} calls",
                    reloc.target
                )));
            }
            dependents.entry(reloc.target).or_default().push(*key);
            count += 1;
        }
        indegree.insert(*key, count);
    }

    // Kahn's algorithm, ties broken by compile key: the order is a pure
    // function of the record set (INV-03).
    let mut ready: std::collections::BTreeSet<Key> = indegree
        .iter()
        .filter(|&(_, &count)| count == 0)
        .map(|(key, _)| *key)
        .collect();
    let mut ordered: Vec<Key> = Vec::with_capacity(ingots.len());
    while let Some(key) = ready.pop_first() {
        let ingot = &by_key[&key];
        ordered.push(key);
        for dependent in dependents.get(&ingot.header().symbol).into_iter().flatten() {
            let Some(count) = indegree.get_mut(dependent) else {
                continue;
            };
            *count -= 1;
            if *count == 0 {
                ready.insert(*dependent);
            }
        }
    }
    if ordered.len() != ingots.len() {
        let stuck: Vec<String> = ingots
            .iter()
            .map(|(key, _)| format!("{key:?}"))
            .take(4)
            .collect();
        return Err(LinkError::Integrity(format!(
            "the release's call graph does not linearize (a call cycle): {}",
            stuck.join(", ")
        )));
    }

    let mut bindings = Vec::with_capacity(ordered.len());
    for key in &ordered {
        let ingot = &by_key[key];
        let binding = image
            .link(ingot)
            .map_err(|error| LinkError::Store(error.to_string()))?;
        let cross_function = ingot
            .relocs()
            .iter()
            .any(|reloc| is_control_kind(reloc.kind_enum()));
        bindings.push(IngotBinding {
            key: *key,
            binding,
            cross_function,
        });
    }
    Ok(ReleaseLink { bindings })
}
