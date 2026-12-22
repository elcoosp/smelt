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

/// Register every linked body of one crate's ingot set with the D-08
/// unwinder (the crate-scale form of [`register_ingot_unwind`]): the
/// index's records are fetched and vouched exactly like
/// [`link_crate_ingots`] fetches them, and each body's CFI chain lands at
/// its REAL mapped slot address, so any covered panic edge the executing
/// process takes unwinds through its forged frame. Returns the registered
/// body count.
///
/// # Errors
///
/// Returns the same [`LinkError`] classes [`link_crate_ingots`] and
/// [`register_ingot_unwind`] report: a missing or unvouched index, and a
/// body whose unwind region carries no FDE head.
pub fn register_crate_unwind(
    store: &FileStore,
    image: &Image,
    crate_name: &str,
) -> Result<usize, LinkError> {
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
    let index = CrateIngotIndex::decode(&index_bytes).map_err(|error| {
        LinkError::Integrity(format!("the crate index does not decode: {error}"))
    })?;
    let mut registered = 0_usize;
    for key in index.keys() {
        let ingot = fetch_vouched(store, key, crate_name)?;
        register_ingot_unwind(image, &ingot)?;
        registered += 1;
    }
    Ok(registered)
}

/// The stock panic body's binding for the EXECUTING process (the W53
/// executor seam's completion — the link's reserve stays pending, and the
/// pending entry is "bound by the EXECUTING process via
/// `Image::bind_extern`; the binding is process-local, never CAS bytes"):
/// the reserved foreign symbol's GOT entry is published with the address
/// the executing process's own linkage carries for `core::panicking::panic`
/// (the pinned nightly's v0-mangled stock symbol), so a covered overflow
/// edge that takes its panic call panics with the STOCK message class —
/// the `#[should_panic]` / `catch_unwind` equivalence the W53 acceptance
/// names — instead of jumping into an unfilled entry.
///
/// The stock linkage rides the x86-64 Linux lane (the W18 `AArch64` lanes
/// stay feature-gated, CI-laned, and not-run on this host); a lane without
/// the linkage reports the honest [`LinkError::Missing`].
///
/// # Errors
///
/// Returns [`LinkError::Missing`] on a lane whose stock panic linkage this
/// crate does not carry, and the image's own error when the symbol was
/// never reserved or the binding conflicts with a real in-image body.
pub fn bind_stock_panic(image: &mut Image) -> Result<(), LinkError> {
    let Some(address) = stock_panic_address() else {
        return Err(LinkError::Missing(
            "the stock panic body has no binding linkage on this lane (the W18 lanes \
             stay feature-gated)"
                .to_owned(),
        ));
    };
    image
        .bind_extern(smelt_cas::panic_extern_symbol(), address)
        .map_err(LinkError::from)?;
    Ok(())
}

/// Register one linked body's D-08 CFI chain with the unwinder, at the
/// body's REAL mapped address: the FDE's `pc_begin` placeholder is patched
/// with the slot's executing-process VA (the address the frames' return
/// addresses carry — the image's region offsets are not process VAs), and
/// the chain lands in a leak-held registration buffer (`__register_frame`
/// keeps the bytes). The unwind through the forged frame — the stock
/// panic's walk back to the caller's `catch_unwind` — rides exactly this
/// registration.
///
/// # Errors
///
/// Returns [`LinkError::Missing`] on a lane whose frame registration this
/// crate does not carry, [`LinkError::Integrity`] when the linked body's
/// unwind region is shorter than the FDE head the registration patches,
/// and the image's own error when the symbol is unbound.
pub fn register_ingot_unwind(image: &Image, ingot: &Ingot) -> Result<(), LinkError> {
    let Some(register) = frame_registrar() else {
        return Err(LinkError::Missing(
            "the D-08 frame registration has no linkage on this lane (the W18 lanes \
             stay feature-gated)"
                .to_owned(),
        ));
    };
    let handle = image
        .entry_handle(ingot.header().symbol)
        .map_err(LinkError::from)?;
    let real_slot = u64::try_from(handle.code().map_err(LinkError::from)?.as_ptr() as usize)
        .map_err(|_| LinkError::Integrity("the slot address exceeds a u64".to_owned()))?;
    let mut chain = ingot.unwind().to_vec();
    // The FDE head the registration patches: length(4) + CIE pointer(4)
    // + pc_begin(8) — the placeholder the composer reserves at [24..32].
    if chain.len() < 32 {
        return Err(LinkError::Integrity(
            "the linked body's unwind region carries no FDE head to register".to_owned(),
        ));
    }
    chain[24..32].copy_from_slice(&real_slot.to_le_bytes());
    // The registration buffer must outlive every unwind through the frame:
    // leaked by design (the image's own reservation is the same lifetime).
    let words = chain.len().div_ceil(8);
    let mut storage = vec![0_u8; words * 8];
    storage[..chain.len()].copy_from_slice(&chain);
    let leaked: &'static [u8] = Box::leak(storage.into_boxed_slice());
    // SAFETY: `leaked` is the composed chain's exact bytes, live for the
    // process's lifetime; `__register_frame` reads one FDE/CIE chain
    // beginning at the pointer and stores the frame into the unwinder's
    // global table.
    unsafe { register(leaked.as_ptr()) };
    Ok(())
}

/// The stock panic body's address in this process (the mangled-name
/// linkage the W53 executor seam derives; the signature is the stock
/// `core::panicking::panic`'s — message pointer, message length, and the
/// `Location` record the emitter's `.data.rel.ro` layout mirrors).
fn stock_panic_address() -> Option<u64> {
    // The lane const keeps the None return syntactically live on every
    // lane (the linkage itself is lane-pinned, §6's honesty): a lane that
    // carries the stock linkage answers its address, every other lane the
    // honest miss the caller degrades on.
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return None;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        #[repr(C)]
        struct StockLocation {
            file_ptr: *const u8,
            file_len: u64,
            line: u32,
            col: u32,
        }
        unsafe extern "Rust" {
            #[link_name = "_RNvNtCshASGq61UpBG_4core9panicking5panic"]
            fn stock_panic(msg_ptr: *const u8, msg_len: usize, location: *const StockLocation)
            -> !;
        }
        let pointer: unsafe extern "Rust" fn(*const u8, usize, *const StockLocation) -> ! =
            stock_panic;
        Some(pointer as *const () as usize as u64)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        None
    }
}

/// The D-08 host seam: the unwinder's frame registration entry point, as
/// the executing process's own linkage carries it.
fn frame_registrar() -> Option<unsafe extern "C" fn(*const u8)> {
    // The same lane const as `stock_panic_address`: the D-08 registration
    // entry is the executing process's own linkage, present on the Linux
    // x86-64 lane, the honest miss elsewhere.
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return None;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        unsafe extern "C" {
            fn __register_frame(begin: *const u8);
        }
        Some(__register_frame)
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    {
        None
    }
}

/// The §2.5.3 patching dialect this host executes (§6's lane honesty, the
/// same detection the run session performs): the image serves the machine
/// code its lane runs.
#[must_use]
pub fn host_isa() -> Isa {
    if cfg!(target_arch = "x86_64") {
        Isa::X86_64
    } else {
        Isa::Aarch64
    }
}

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

/// The ingot-link artifact of record's magic: the binding table a
/// covered unit's build exports (W46 — the §2.4.5 clause "the stock rlib
/// remains the artifact of record until W16 links ingots", superseded for
/// covered units). The file is the link's record, not a supply: the ingot
/// records stay the CAS's own content-addressed truth, and a consumer
/// re-links from the store through [`link_crate_ingots`].
pub const INGOT_LINK_MAGIC: [u8; 4] = *b"SMIL";

/// The artifact format version this crate writes and accepts.
pub const INGOT_LINK_VERSION: u32 = 1;

/// Encode one crate's linked binding table as the artifact-of-record
/// bytes a covered unit's build writes beside its outputs. The encoding
/// is a pure function of the link (the deterministic link order, the
/// fixed layout bases), so two checkouts of one fixture derive
/// byte-identical artifacts (the W37/W41 identity precedent).
#[must_use]
pub fn encode_crate_link(link: &CrateLink) -> Vec<u8> {
    let mut wire = Vec::new();
    wire.extend_from_slice(&INGOT_LINK_MAGIC);
    wire.extend_from_slice(&INGOT_LINK_VERSION.to_le_bytes());
    wire.extend_from_slice(
        &u32::try_from(link.crate_name.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    wire.extend_from_slice(link.crate_name.as_bytes());
    wire.extend_from_slice(
        &u32::try_from(link.bindings.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    for bound in &link.bindings {
        wire.extend_from_slice(bound.key.as_bytes());
        wire.extend_from_slice(&bound.binding.symbol.to_le_bytes());
        wire.extend_from_slice(&bound.binding.slot_addr.to_le_bytes());
        wire.extend_from_slice(&(bound.binding.got_entry as u64).to_le_bytes());
        wire.extend_from_slice(&(bound.binding.code_len as u64).to_le_bytes());
        wire.push(u8::from(bound.cross_function));
    }
    wire
}

/// Decode an ingot-link artifact's binding table — the downstream
/// consumer's read edge. Every structural fault (magic, version, truncation)
/// is a [`LinkError::Integrity`]; the decoded [`CrateLink`] mirrors the
/// link that produced the artifact.
///
/// # Panics
///
/// Never on any input: the fixed-size slices the decoder indexes are
/// length-checked before every `try_into`, and the final consumed-length
/// check is a `debug_assert` (a release build skips it).
///
/// # Errors
///
/// Returns [`LinkError::Integrity`] when the bytes are not an ingot-link
/// artifact of this crate's version, or end mid-field.
pub fn decode_crate_link(bytes: &[u8]) -> Result<CrateLink, LinkError> {
    let integrity = |why: String| LinkError::Integrity(format!("the ingot link artifact: {why}"));
    if bytes.len() < 12 || bytes[..4] != INGOT_LINK_MAGIC {
        return Err(integrity("the magic does not open the file".to_owned()));
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().expect("the slice is 4 bytes"));
    if version != INGOT_LINK_VERSION {
        return Err(integrity(format!(
            "the version {version} is not {INGOT_LINK_VERSION}"
        )));
    }
    let mut cursor = 8_usize;
    let read_u32 = |cursor: &mut usize| -> Result<u32, LinkError> {
        let end = cursor
            .checked_add(4)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| integrity("the file ends mid-count".to_owned()))?;
        let value = u32::from_le_bytes(
            bytes[*cursor..end]
                .try_into()
                .expect("the slice is 4 bytes"),
        );
        *cursor = end;
        Ok(value)
    };
    let name_len = read_u32(&mut cursor)? as usize;
    let name_end = cursor
        .checked_add(name_len)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| integrity("the file ends mid-name".to_owned()))?;
    let crate_name = String::from_utf8(bytes[cursor..name_end].to_vec())
        .map_err(|error| integrity(format!("the crate name is not UTF-8: {error}")))?;
    cursor = name_end;
    let count = read_u32(&mut cursor)? as usize;
    let entry_len = 32 + 8 + 8 + 8 + 8 + 1;
    let entries_end = cursor
        .checked_add(
            count
                .checked_mul(entry_len)
                .ok_or_else(|| integrity("the entry count overflows the file".to_owned()))?,
        )
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| integrity("the file ends mid-bindings".to_owned()))?;
    let mut bindings = Vec::with_capacity(count);
    for _ in 0..count {
        let key = Key::from_bytes(
            bytes[cursor..cursor + 32]
                .try_into()
                .expect("the slice is 32"),
        );
        cursor += 32;
        let read_u64 = |cursor: &mut usize| -> u64 {
            let value = u64::from_le_bytes(
                bytes[*cursor..*cursor + 8]
                    .try_into()
                    .expect("the slice is 8"),
            );
            *cursor += 8;
            value
        };
        let symbol = read_u64(&mut cursor);
        let slot_addr = read_u64(&mut cursor);
        let got_entry = read_u64(&mut cursor);
        let code_len = read_u64(&mut cursor);
        let cross_function = bytes[cursor] == 1;
        cursor += 1;
        bindings.push(IngotBinding {
            key,
            binding: Binding {
                symbol,
                slot_addr,
                got_entry: usize::try_from(got_entry).unwrap_or(usize::MAX),
                code_len: usize::try_from(code_len).unwrap_or(usize::MAX),
            },
            cross_function,
        });
    }
    debug_assert_eq!(
        cursor, entries_end,
        "the decoder consumed exactly the bindings"
    );
    Ok(CrateLink {
        crate_name,
        bindings,
    })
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
    link_indexed_ingots(store, image, crate_name, false)
}

/// Link one crate's emitted ingot set from the real store into `image`,
/// the W55 covered warm ride's version-move form: an ingot whose symbol
/// the image already binds under an OLDER compile identity hot-patches
/// (§2.5.4 — the fresh emit is the live version, the same GOT entry
/// re-publishes), so a resident image (the build session's cycle-to-cycle
/// ride) takes the crate's current set without a Conflict. Every other
/// refusal is the honest error [`link_crate_ingots`] reports.
///
/// # Errors
///
/// The same classes as [`link_crate_ingots`].
pub fn link_crate_ingots_ride(
    store: &FileStore,
    image: &mut Image,
    crate_name: &str,
) -> Result<CrateLink, LinkError> {
    link_indexed_ingots(store, image, crate_name, true)
}

/// The shared link body: fetch + vouch the index's set, reserve the panic
/// extern, link callees first, and report the bindings. `version_moves`
/// selects the Conflict lever (see [`link_crate_ingots_ride`]).
///
/// # Errors
///
/// [`LinkError::Missing`] when the crate has no index,
/// [`LinkError::Integrity`] when a record does not vouch for its key, and
/// [`LinkError::Store`] when a probe or the image link fails.
fn link_indexed_ingots(
    store: &FileStore,
    image: &mut Image,
    crate_name: &str,
    version_moves: bool,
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

    // The W53 panic seam: every covered crate's overflow edges call the
    // stock panic body through the foreign symbol's GOT entry — the entry
    // reserves before any link, so a covered call reloc resolves against
    // it (pending until the EXECUTING process binds the stock address via
    // `Image::bind_extern`; the binding is process-local, never CAS
    // bytes). Idempotent: one entry per image, shared by every crate.
    image
        .reserve_extern(smelt_cas::panic_extern_symbol())
        .map_err(LinkError::from)?;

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
        let symbol = ingot.header().symbol;
        let binding = match image.link(ingot) {
            Ok(binding) => binding,
            Err(Error::Conflict) if version_moves => image.hot_patch(symbol, ingot)?,
            Err(error) => return Err(error.into()),
        };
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
