//! The real CAS→image link edge (§2.5.6, §5 W16).
//!
//! §5 W16 assigns the `smelt-image` crate the "zero-copy link of real CAS
//! ingots (`cast_ref`, reloc stream, rodata/GOT append)": the records the
//! W12 emit left in the store — one `Tag::Ingot` per §2.4.2 compile key
//! plus the crate's `Tag::IngotIndex` — are the source, and a caller-owned
//! [`Image`] (the §2.5.1 reservation backed by §2.5.2's Linux memfd
//! dual map) is the sink. The loader:
//!
//! 1. probes the store for the crate's index (the W12 emit's publication
//!    point, INV-01: "a key missing an input is a bug");
//! 2. fetches every indexed record and vouches the record's tag *and* its
//!    header key against the key it is stored under — a record served at
//!    the wrong key is [`LinkError::Integrity`], never linked;
//! 3. casts the §2.5.6 layout in place (`Ingot::from_bytes`'s
//!    `try_pod_read_unaligned` — no deserialize);
//! 4. links each ingot in the index's deterministic order, callees first
//!    (the same discipline the W12 acceptance's interim link keeps:
//!    `Image::link` refuses a relocation naming an unbound symbol), so the
//!    reloc stream patches against already-published GOT entries and every
//!    link ends in the §2.5.4 release store.
//!
//! The loader reads; it never writes the store — the CAS mapping stays
//! read-only on the hot path (§1.3: "Workers open the mapping read-only").

use smelt_cas::{
    Binding, CrateIngotIndex, Error, FileStore, Image, ImagePlan, Ingot, Isa, Key, RelocKind,
    Store, Tag, crate_ingot_index_key,
};

/// The §2.5.1 dev image: the plan's full 2 GiB reservation (1 GiB of
/// `.text` slots at `0x0000_0000`, `.rodata` at `0x4000_0000`, GOT at
/// `0x6000_0000`, `.data`/`.bss` at `0x6400_0000`, unwind/stackmap at
/// `0x7400_0000`) under §2.5.2's Linux memfd dual map. The `memfd` pages
/// in on write, so the reservation costs only the bytes actually linked.
///
/// Non-Linux hosts defer the dual map (§2.5.2: macOS `mach_vm_remap` is
/// W18) and this reports the same honest [`Error::Io`] the cas core does.
///
/// # Errors
///
/// Returns the cas core's [`Error::Io`] when `memfd_create`, `ftruncate`,
/// or `mmap` fails.
pub fn dev_image() -> Result<Image, Error> {
    Image::dual_mapped(ImagePlan::dev())
}

/// The [`dev_image`] reservation with the link's §2.5.3 patching dialect
/// set to `isa` (§5 W19: "x86-64 RIP-relative patching + lane"): every
/// relocation the link patches — direct calls as `CALL rel32`, rodata
/// pointers as `MOV r64,[RIP+disp32]` — composes the chosen ISA's
/// encodings, and the kinds the dialect has no §2.5.3 encoder for are
/// refused at link time. The publish order and regions are ISA-neutral.
///
/// # Errors
///
/// Returns the cas core's [`Error::Io`] under the same conditions as
/// [`dev_image`].
pub fn dev_image_for(isa: Isa) -> Result<Image, Error> {
    Ok(Image::dual_mapped(ImagePlan::dev())?.with_isa(isa))
}

/// One linked record's public facts: the compile key the record was stored
/// and vouched under, the [`Binding`] the image published, and whether the
/// body reaches other functions (a code-control relocation the image
/// routes through the GOT or a direct branch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IngotBinding {
    /// The §2.4.2 compile key the record is stored — and vouched — under.
    pub key: Key,
    /// The image's published binding: symbol, slot, GOT entry, code length.
    pub binding: Binding,
    /// The body carries a code-control relocation (§2.5.6's
    /// `AdrpLdrGot|Bl|B|RipRel`), so it reaches another bound body.
    pub cross_function: bool,
}

/// One crate's linked ingot set: every indexed record bound in the
/// index's deterministic order (callees first, then increasing key).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrateLink {
    /// The crate name the index was published under.
    pub crate_name: String,
    /// One entry per indexed record, in link order.
    pub bindings: Vec<IngotBinding>,
}

/// The loader's failures: every variant names the step and the subject,
/// so a missing index is distinguishable from a vouched-records violation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The store has no `Tag::IngotIndex` for the crate (the W12 emit
    /// never ran, or the crate name is wrong); the string names the crate.
    Missing(String),
    /// A record arrived under a key that does not vouch for it, or with
    /// the wrong tag — INV-01's "never serve wrong bytes", at the loader's
    /// edge. The string names the key.
    Integrity(String),
    /// A store probe or the image link failed; the string carries the
    /// cas error's context.
    Store(String),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(message) => write!(formatter, "ingot index missing: {message}"),
            Self::Integrity(message) => {
                write!(formatter, "record does not vouch for its key: {message}")
            }
            Self::Store(message) => write!(formatter, "the CAS→image link failed: {message}"),
        }
    }
}

impl std::error::Error for LinkError {}

impl From<Error> for LinkError {
    fn from(error: Error) -> Self {
        Self::Store(error.to_string())
    }
}

/// The code-control relocation kinds §2.5.6 routes through the GOT or a
/// direct branch — the kinds a `cross_function` body carries.
pub(crate) fn is_control_kind(kind: Option<RelocKind>) -> bool {
    matches!(
        kind,
        Some(RelocKind::Bl | RelocKind::AdrpLdrGot | RelocKind::B | RelocKind::RipRel)
    )
}

/// Fetch and vouch one ingot record (INV-01): the record must exist under
/// `key`, carry the `Tag::Ingot` tag, and vouch for the key it is stored
/// under — a record served at the wrong key is never linked. Shared by the
/// W16 link and the W20 reload (the reload edge probes the replaced
/// derivation with the same discipline).
///
/// # Errors
///
/// Returns [`LinkError::Integrity`] for a missing record, a wrong tag, or
/// a header key that disagrees with `key`, and [`LinkError::Store`] when
/// the probe itself fails.
pub(crate) fn fetch_vouched(
    store: &FileStore,
    key: &Key,
    crate_name: &str,
) -> Result<Ingot, LinkError> {
    let Some((tag, bytes)) = store.get(key)? else {
        return Err(LinkError::Integrity(format!(
            "an indexed ingot of `{crate_name}` is missing from the store: {key:?}"
        )));
    };
    if !matches!(Tag::unpack(tag), Some((Tag::Ingot, _))) {
        return Err(LinkError::Integrity(format!(
            "the record at {key:?} is not an ingot"
        )));
    }
    let ingot = Ingot::from_bytes(&bytes)?;
    if ingot.header().key != *key.as_bytes() {
        return Err(LinkError::Integrity(format!(
            "the ingot served at {key:?} vouches for a different key"
        )));
    }
    Ok(ingot)
}

/// Link one crate's emitted ingot set from the real store into `image`.
///
/// The crate's `Tag::IngotIndex` record names the emitted set (§2.4.4);
/// every indexed `Tag::Ingot` record is fetched, vouched, cast in place,
/// and linked — callees first so a caller's §2.5.3 patch lands on an
/// already-published GOT entry, then in increasing key order (INV-03: the
/// link order is a pure function of the record set).
///
/// # Errors
///
/// Returns [`LinkError::Missing`] when the crate has no index,
/// [`LinkError::Integrity`] when a record does not vouch for its key, and
/// [`LinkError::Store`] when a probe or the image link fails.
pub fn link_crate_ingots(
    store: &FileStore,
    image: &mut Image,
    crate_name: &str,
) -> Result<CrateLink, LinkError> {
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

    // Fetch and vouch every indexed record before any link: the set is
    // complete or nothing links (a half-served index is INV-01's missing
    // input, not a shorter image).
    let mut ingots = Vec::with_capacity(index.keys().len());
    for key in index.keys() {
        let ingot = fetch_vouched(store, key, crate_name)?;
        ingots.push((*key, ingot));
    }

    // Link callees first (a leaf carries no code-control relocation, a
    // caller's patch names a bound symbol), then increasing key order.
    ingots.sort_by(|(left_key, left), (right_key, right)| {
        let left_calls = left
            .relocs()
            .iter()
            .any(|reloc| is_control_kind(reloc.kind_enum()));
        let right_calls = right
            .relocs()
            .iter()
            .any(|reloc| is_control_kind(reloc.kind_enum()));
        left_calls.cmp(&right_calls).then(left_key.cmp(right_key))
    });

    let mut bindings = Vec::with_capacity(ingots.len());
    for (key, ingot) in &ingots {
        let binding = image.link(ingot)?;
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
    Ok(CrateLink {
        crate_name: crate_name.to_owned(),
        bindings,
    })
}
