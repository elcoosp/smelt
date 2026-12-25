//! `smelt-image`: the peregrine in-memory image runtime.
//!
//! §2.5 of `docs/ARCHITECTURE.md` gives the image a fixed region layout (§2.5.1:
//! ".text slots | .rodata bump | GOT | .data/.bss | unwind/stackmap"), a dual-map
//! W^X scheme (§2.5.2: "Linux: one `memfd`, two `mmap`s — one
//! `PROT_READ|PROT_EXEC`, one `PROT_READ|PROT_WRITE`, same fd"), exact
//! relocation encodings (§2.5.3), and a publish ordering that is the
//! correctness core (§2.5.4):
//!
//! > "Write code via the RW view → `sys_icache_invalidate` (macOS) /
//! >  `__builtin___clear_cache` (Linux) over the range → **one release store**
//! >  of the GOT entry (`atomic_store_explicit(got,new,memory_order_release)`).
//! >  Consumers load-acquire. New code is reached only through the GOT, so the
//! >  release store is the single publication point; no reader sees a
//! >  half-patched function."
//!
//! This module is the runtime half of M3 that `ingot.rs` deliberately left
//! open (its doc: "they are not implemented here and do not need nightly
//! seams — `mmap`/`memfd_create` are stable `libc`"). [`Image`] links
//! [`Ingot`] records into slots, patches their relocations with the §2.5.3
//! encoders, and publishes each function's entry through its GOT entry.
//!
//! Design decisions where the plan names a mechanism but not a rule:
//!
//! * **Regions are laid out in the plan's order** at page-aligned offsets
//!   derived from the configured capacities. [`ImagePlan::dev`] reproduces the
//!   §2.5.1 dev table exactly (`.rodata` at `0x4000_0000`, GOT at
//!   `0x6000_0000`, `.data/.bss` at `0x6400_0000`, unwind/stackmap at
//!   `0x7400_0000`); smaller plans keep the same ordering and math. A link
//!   registers the ingot's unwind table and stack map in the §2.5.6 sense
//!   ("register unwind") at an address the runtime can observe; the
//!   `.data/.bss` region stays reserved — the §2.5.6 record carries no
//!   `.data/.bss` section.
//! * **Calls go through the GOT** (§2.5.1 invariant 1): a `Bl` or
//!   `AdrpLdrGot` relocation is patched as the §2.5.3 trampoline
//!   `adrp(x16,pc,got_addr) + ldr(x16,x16,(got_addr&0xFFF)/8) + br(x16)` into
//!   the target symbol's GOT entry, so a hot patch re-publishes one entry and
//!   callers are never re-patched. `B` patches a direct branch (intra-image
//!   control flow) and `RipRel` a direct `CALL rel32` — the §2.5.3 x86-64
//!   forms; a fixture enters through the GOT either way.
//! * **`LdrLit` is rejected** with [`Error::Layout`]: §2.5.3 defines no
//!   encoder for it, and inventing one here would be a second format.
//! * **Hot patches always take a fresh slot** (§2.5.5: "relocates the
//!   oversized function to a fresh slot, updates its GOT entry,
//!   re-publishes") and re-publish the same GOT entry, so callers hold nothing
//!   but the entry index. When the slots region itself is exhausted, the
//!   image **re-lays-out** around the live bindings (§3.5: "Handled by
//!   §2.5.5 relayout"): superseded versions' slots are reclaimed, live
//!   functions are relocated into fresh slots, their relocations are
//!   re-patched against the new sites, and every moved function's GOT entry
//!   is re-published in §2.5.4 order. Only beyond relayout's reach — the
//!   compacted live set itself does not fit — does a placement report
//!   [`Error::Full`], the handoff to the full peregrine release link (§2.5.5:
//!   "Beyond relayout's reach → full peregrine release link"). Because a
//!   relocation rewrites slot bytes, a reader mid-execution of a *superseded*
//!   slot races the compaction; the publication guarantee stays §2.5.4's —
//!   every acquisition of a GOT entry observes a fully written slot, old or
//!   new.
//! * **Every publish syncs the other cores' pipelines** (§2.5.4: "On Linux
//!   also `membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,...)` to
//!   sync other cores' pipelines"): the write path runs write → icache clean
//!   → sync-core membarrier → release store, and journals each publish's
//!   issue ([`Image::publish_journal`]) so the soundness oracle can hold
//!   every publish to the step. A kernel that refuses the call (pre-4.14,
//!   hardened) degrades to the `dsb ish`/`isb` the icache clean already
//!   issued — the journal records the degradation, and
//!   [`planted_sync_core_skip`] proves the oracle catches a publish that
//!   skips the step while the kernel supports it ([`sync_core_pipelines`]).
//! * **The patch dialect is a property of the link** (§2.5.3, §5 W19):
//!   every image composes its relocation bytes for one ISA
//!   ([`Isa::Aarch64`] by default, the plan's primary target; the
//!   `with_isa` builder selects [`Isa::X86_64`]). The x86-64 dialect
//!   patches the §2.5.3 `CALL rel32` form for direct calls and the
//!   `MOV r64,[RIP+disp32]` form for rodata pointers, and refuses the
//!   kinds §2.5.3 gives no x86-64 encoder for with [`Error::Layout`] —
//!   `m3_x86_64.rs` (the W19 acceptance, the Linux x86-64 lane) holds the
//!   base words and the executed answers. The §2.5.4 publish order and
//!   the §2.5.1 regions are ISA-neutral.
//! * **The macOS dual map is real (§5 W18)**: the Linux `memfd` form and the
//!   macOS `mach_vm_remap` alias + `sys_icache_invalidate` + signing steps
//!   ([`crate::macos`]) are the two §2.5.2 platform edges; other hosts get
//!   the RAM core ([`Image::in_memory`]), which drives the same patch/publish
//!   logic the soundness oracle checks.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::Error;
use crate::format::{Key, align_up};
use crate::ingot::{Ingot, IngotBuilder, Reloc, RelocKind, aarch64, x86_64};
use crate::sim::{Report, Violation};

/// Base of the `.text` slots region. §2.5.1: "`0x0000_0000`".
pub const TEXT_BASE: u64 = 0x0000_0000;

/// Page granule between regions.
const PAGE: usize = 4096;

/// Byte granule of a `.text` slot. §2.5.1: "fixed slots, 64 B granule".
const SLOT_GRANULE: usize = 64;

/// Bytes in one GOT entry. §2.5.1: "**append-only**, 8 B entries".
pub const GOT_ENTRY_BYTES: usize = 8;

/// Bytes of the `adrp + ldr + br` GOT trampoline. §2.5.3.
const TRAMPOLINE_BYTES: usize = 12;

/// Bytes of the `adrp + add` rodata reference. §2.5.3.
const ADRP_ADD_BYTES: usize = 8;

/// Bytes of the x86-64 `CALL rel32`. §2.5.3.
const CALL_BYTES: usize = 5;

/// Bytes of the x86-64 `MOV r64,[RIP+disp32]` the §2.5.3 `RodataPtr` form
/// writes in full when the site carries no pointer-form opcodes (the
/// reserved-nop spans): REX.W + 0x8B + `ModRM` + disp32.
const MOV_RIP_BYTES: usize = 7;

/// Bytes of the `AArch64` `B` direct branch. §2.5.3.
const BRANCH_BYTES: usize = 4;

/// Cache-line granule for the `AArch64` icache clean. §2.5.4: "icache over
/// ≤64 B".
#[cfg(all(target_arch = "aarch64", not(target_os = "macos")))]
const CACHE_LINE: usize = 64;

/// Length of the soundness-oracle fixture: `mov eax, imm32; ret`.
const FIXTURE_LEN: usize = 6;

/// Bytes of the x86-64 `MOV r64,[RIP+disp32]`. §2.5.3.
/// The §2.5.3 patching dialect a link composes its relocations for.
///
/// §2.5.3 states the `AArch64` encodings ("assert these base words in
/// tests") and the x86-64 RIP-relative pair ("`CALL rel32` =
/// `0xE8 || le32(target-(pc+5))`; `MOV r64,[RIP+disp32]` = `REX.W + 0x8B +
/// ModRM(00,reg,101) || le32(target-(pc+7))`"); §5 W19 owns the x86-64
/// seam ("x86-64 RIP-relative patching + lane"). The dialect only changes
/// the bytes a relocation patches: the §2.5.4 publish order and the
/// §2.5.1 regions are ISA-neutral, and a kind the chosen dialect has no
/// encoder for is refused with [`Error::Layout`] — the same honest
/// refusal the `LdrLit` rejection established.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Isa {
    /// `AArch64` (§2.5.3's primary target; the default dialect).
    #[default]
    Aarch64,
    /// x86-64 (§2.5.3's RIP-relative pair; §5 W19's lane).
    X86_64,
}

/// The region capacities of an image. §2.5.1's dev table is [`ImagePlan::dev`];
/// any capacities keep the same region ordering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImagePlan {
    /// `.text` slot region capacity in bytes.
    pub slots: usize,
    /// `.rodata` bump capacity in bytes.
    pub rodata: usize,
    /// GOT capacity in entries (8 bytes each).
    pub got_entries: usize,
    /// `.data/.bss` region capacity in bytes (§2.5.1). The §2.5.6 record
    /// carries no `.data/.bss` section, so nothing on this seam writes the
    /// region yet; the capacity reserves the plan's address space so the
    /// regions after it sit at the plan's offsets.
    pub data: usize,
    /// unwind/stackmap region capacity in bytes (§2.5.1, one append-only
    /// region for both sections).
    pub unwind: usize,
}

impl ImagePlan {
    /// The §2.5.1 dev image: 1 GiB of slots at `0x0000_0000`, 512 MiB of
    /// `.rodata` at `0x4000_0000`, 64 MiB of GOT at `0x6000_0000`, 256 MiB
    /// of `.data/.bss` at `0x6400_0000`, 64 MiB of unwind/stackmap at
    /// `0x7400_0000`.
    ///
    /// Only [`Image::dual_mapped`] reserves this lazily (a `memfd` pages in on
    /// write); [`Image::in_memory`] allocates the plan's total eagerly, so
    /// tests use smaller plans.
    #[must_use]
    pub const fn dev() -> Self {
        Self {
            slots: 1 << 30,
            rodata: 1 << 29,
            got_entries: (1 << 26) / GOT_ENTRY_BYTES,
            data: 1 << 28,
            unwind: 1 << 26,
        }
    }

    /// The region layout: page-aligned bases in the plan's order, the
    /// unwind/stackmap region last.
    ///
    /// For [`ImagePlan::dev`] this reproduces the §2.5.1 table, and the GOT
    /// region ends exactly where the plan's `.data/.bss` begins.
    #[must_use]
    pub fn layout(&self) -> ImageLayout {
        let rodata_base = align_up(self.slots, PAGE).unwrap_or(usize::MAX);
        let got_base =
            align_up(rodata_base.saturating_add(self.rodata), PAGE).unwrap_or(usize::MAX);
        let got_end = got_base.saturating_add(self.got_entries.saturating_mul(GOT_ENTRY_BYTES));
        let data_base = align_up(got_end, PAGE).unwrap_or(usize::MAX);
        let unwind_base = align_up(data_base.saturating_add(self.data), PAGE).unwrap_or(usize::MAX);
        let total_bytes = unwind_base.saturating_add(self.unwind);
        ImageLayout {
            rodata_base: u64::try_from(rodata_base).unwrap_or(u64::MAX),
            got_base: u64::try_from(got_base).unwrap_or(u64::MAX),
            data_base: u64::try_from(data_base).unwrap_or(u64::MAX),
            unwind_base: u64::try_from(unwind_base).unwrap_or(u64::MAX),
            total_bytes,
        }
    }
}

/// The region base addresses and total mapping size of a plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageLayout {
    /// Base address of the `.rodata` region.
    pub rodata_base: u64,
    /// Base address of the GOT region.
    pub got_base: u64,
    /// Base address of the `.data/.bss` region (§2.5.1). Nothing on this
    /// seam writes the region — the §2.5.6 record carries no `.data/.bss`
    /// section — but the regions after it sit at the plan's offsets.
    pub data_base: u64,
    /// Base address of the unwind/stackmap region (§2.5.1).
    pub unwind_base: u64,
    /// Total backing bytes: the unwind/stackmap region ends here.
    pub total_bytes: usize,
}

/// Where an image's address space lives.
///
/// [`Backing::Ram`] is one buffer serving as both views: it drives the patch
/// and publish logic on every host and is the oracle's ground truth.
/// [`Backing::DualMap`] is §2.5.2's Linux form — one `memfd`, an RX mapping and
/// an RW mapping of the same fd — so a reader executes the RX view while a
/// patcher writes the RW view. [`Backing::MacosAlias`] is §2.5.2's macOS form
/// (§5 W18) — the RX view plus one `mach_vm_remap` alias of the same physical
/// pages, so a reader executes the RX view while a patcher writes the RW
/// alias.
enum Backing {
    /// One RW buffer; not executable, so execution needs [`Image::dual_mapped`].
    Ram { rw: Vec<u8> },
    /// The §2.5.2 Linux dual map: `(fd, rx view, rw view, len)`.
    #[cfg(target_os = "linux")]
    DualMap {
        fd: std::os::unix::io::RawFd,
        rx: *mut u8,
        rw: *mut u8,
        len: usize,
    },
    /// The §2.5.2 macOS dual map: `(rx view, rw alias, len)`.
    #[cfg(target_os = "macos")]
    MacosAlias {
        rx: *mut u8,
        rw: *mut u8,
        len: usize,
    },
}

impl Backing {
    /// The RW view of `len` bytes at `offset`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the range leaves the mapping.
    fn rw_slice(&self, offset: usize, len: usize) -> Result<&[u8], Error> {
        match self {
            Self::Ram { rw } => rw.get(offset..offset + len).ok_or(Error::Truncated),
            #[cfg(target_os = "linux")]
            Self::DualMap { rw, len: total, .. } => {
                if offset.checked_add(len).is_none_or(|end| end > *total) {
                    return Err(Error::Truncated);
                }
                // SAFETY: the range is inside the RW mapping and the mapping
                // outlives the borrow (the Image owns it).
                Ok(unsafe { std::slice::from_raw_parts(rw.add(offset), len) })
            }
            #[cfg(target_os = "macos")]
            Self::MacosAlias { rw, len: total, .. } => {
                if offset.checked_add(len).is_none_or(|end| end > *total) {
                    return Err(Error::Truncated);
                }
                // SAFETY: the range is inside the RW alias and the alias
                // outlives the borrow (the Image owns it).
                Ok(unsafe { std::slice::from_raw_parts(rw.add(offset), len) })
            }
        }
    }

    /// The mutable RW view of `len` bytes at `offset`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the range leaves the mapping.
    fn rw_slice_mut(&mut self, offset: usize, len: usize) -> Result<&mut [u8], Error> {
        match self {
            Self::Ram { rw } => rw.get_mut(offset..offset + len).ok_or(Error::Truncated),
            #[cfg(target_os = "linux")]
            Self::DualMap { rw, len: total, .. } => {
                if offset.checked_add(len).is_none_or(|end| end > *total) {
                    return Err(Error::Truncated);
                }
                // SAFETY: the range is inside the RW mapping, which is only
                // reachable through the exclusive `&mut Image`.
                Ok(unsafe { std::slice::from_raw_parts_mut(rw.add(offset), len) })
            }
            #[cfg(target_os = "macos")]
            Self::MacosAlias { rw, len: total, .. } => {
                if offset.checked_add(len).is_none_or(|end| end > *total) {
                    return Err(Error::Truncated);
                }
                // SAFETY: the range is inside the RW alias, which is only
                // reachable through the exclusive `&mut Image`.
                Ok(unsafe { std::slice::from_raw_parts_mut(rw.add(offset), len) })
            }
        }
    }

    /// Pointer to the GOT entry at `offset` inside the RW view. Atomics on the
    /// RW view and loads through the RX view target the same physical pages
    /// (one `memfd`, or the §2.5.2 macOS alias of the same pages), so the
    /// entry is one memory location.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the entry leaves the mapping.
    fn got_ptr(&self, offset: usize) -> Result<*mut u64, Error> {
        match self {
            Self::Ram { rw } => {
                let base = rw.as_ptr().cast_mut();
                Self::checked_got(base, rw.len(), offset)
            }
            #[cfg(target_os = "linux")]
            Self::DualMap { rw, len, .. } => Self::checked_got(*rw, *len, offset),
            #[cfg(target_os = "macos")]
            Self::MacosAlias { rw, len, .. } => Self::checked_got(*rw, *len, offset),
        }
    }

    /// Bounds-checked GOT pointer math shared by the backings.
    fn checked_got(base: *mut u8, total: usize, offset: usize) -> Result<*mut u64, Error> {
        let end = offset.checked_add(GOT_ENTRY_BYTES).ok_or(Error::Overflow)?;
        if end > total {
            return Err(Error::Truncated);
        }
        // The address is 8-aligned by construction (GOT bases are page-aligned
        // and entries are 8 bytes apart); the strict-provenance round trip
        // keeps that fact explicit instead of widening the pointer's alignment.
        let addr = base
            .expose_provenance()
            .checked_add(offset)
            .ok_or(Error::Overflow)?;
        debug_assert_eq!(addr % core::mem::align_of::<u64>(), 0);
        Ok(std::ptr::with_exposed_provenance_mut::<u64>(addr))
    }
}

#[cfg(target_os = "linux")]
impl Drop for Backing {
    fn drop(&mut self) {
        if let Self::DualMap { fd, rx, rw, len } = self {
            // SAFETY: both pointers are the mappings this Backing created over
            // `len` bytes, and Drop runs at most once.
            unsafe {
                libc::munmap(rx.cast(), *len);
                libc::munmap(rw.cast(), *len);
                libc::close(*fd);
            }
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for Backing {
    fn drop(&mut self) {
        if let Self::MacosAlias { rx, rw, len } = self {
            crate::macos::deallocate_alias(*rx, *rw, *len);
        }
    }
}

/// A bound symbol: the slot its current version occupies, the GOT entry that
/// publishes it, its rodata base, its unwind/stackmap registrations, and its
/// code length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bound {
    slot_addr: u64,
    got_entry: usize,
    rod_addr: u64,
    /// Address of this version's unwind-table bytes in the append-only
    /// unwind/stackmap region (§2.5.6 "register unwind"); the bytes may be
    /// empty, in which case the address still names the (zero-length) slot
    /// the version reserved.
    unwind_addr: u64,
    /// Address of this version's stack-map bytes, as `unwind_addr`.
    stackmap_addr: u64,
    code_len: usize,
    /// The W53 foreign-symbol marker: the entry was reserved for a symbol
    /// the EXECUTING process binds (`bind_extern`) — the stock
    /// `core::panicking` body. A pending bound carries no code (the GOT
    /// entry sits unfilled until the executor publishes the address), and
    /// only the `GotIndirectCall` relocation resolves through it.
    pending: bool,
    /// Whether `slot_addr` is already an address in the executing process
    /// (a foreign symbol bound by [`Image::bind_extern`]) rather than an
    /// image-relative slot the publish must relocate by the mapping base.
    foreign: bool,
}

/// The public view of a successful [`Image::link`] or [`Image::hot_patch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    /// The ingot's stable symbol id.
    pub symbol: u64,
    /// Address of the slot holding this version's code.
    pub slot_addr: u64,
    /// GOT entry index that publishes this symbol. Callers keep only this.
    pub got_entry: usize,
    /// Code length in bytes.
    pub code_len: usize,
}

/// A freshly placed version: slot, rodata, and unwind/stackmap addresses
/// plus the code length, not yet bound to a GOT entry.
struct Placed {
    slot_addr: u64,
    rod_addr: u64,
    unwind_addr: u64,
    stackmap_addr: u64,
    code_len: usize,
}

/// The bookkeeping a §2.5.5 relayout starts from (W78): the bindings, the
/// writer cursors, and the publish-journal length a failed patch restores.
struct RelayoutCheckpoint {
    bound: BTreeMap<u64, Bound>,
    cursors: (usize, usize, usize),
    journal_len: usize,
}

/// A completed §2.5.5 relayout's undo record (W78): the checkpoint to
/// restore and the `(symbol, old_offset, new_offset)` slots it moved.
struct RelayoutUndo {
    checkpoint: RelayoutCheckpoint,
    moves: Vec<(u64, usize, usize)>,
}

/// The peregrine in-memory image: fixed `.text` slots, an append-only
/// `.rodata` bump, an append-only GOT, and the dual-map publish order of
/// §2.5.4.
pub struct Image {
    plan: ImagePlan,
    layout: ImageLayout,
    backing: Backing,
    /// The §2.5.3 dialect the relocation patches compose for (W19). The
    /// default is the plan's primary target (`AArch64`); the dialect only
    /// changes the bytes a patch writes, never the publish order.
    isa: Isa,
    /// Next free offset inside the slots region (byte cursor).
    slot_cursor: usize,
    /// Next free offset inside the rodata region.
    rodata_cursor: usize,
    /// Next free GOT entry index.
    got_cursor: usize,
    /// Next free offset inside the unwind/stackmap region.
    unwind_cursor: usize,
    /// Symbol → current binding.
    bound: BTreeMap<u64, Bound>,
    /// Symbol → the compile identity (`IngotHeader::key`) of the version
    /// currently bound. W52: two crates' mono-item sets share foreign
    /// items (the checked-arithmetic panic shim the corpus's default-flags
    /// bodies instantiate), so a crate's emit index names a symbol this
    /// image already bound from an earlier crate's set — the re-link is
    /// IDEMPOTENT when the key matches (the same body; the live binding
    /// serves it) and the honest [`Error::Conflict`] when it does not
    /// (two bodies claiming one symbol).
    bound_keys: BTreeMap<u64, [u8; 32]>,
    /// Symbol → the relocation table the current version was patched with.
    /// A §2.5.5 relayout moves a function's slot, which changes every
    /// PC-relative site's address, so the table is retained to re-patch the
    /// moved bytes against their new sites.
    live_relocs: BTreeMap<u64, Vec<Reloc>>,
    /// One entry per publish (§2.5.4): whether the sync-core membarrier was
    /// issued between the icache clean and the release store. A `false`
    /// under an available kernel is the skipped step
    /// [`Violation::SkippedSyncCore`] flags.
    publish_log: Vec<bool>,
}

impl Image {
    /// An image backed by one RAM buffer: both views are the same bytes, so
    /// link, patch, and publish run on every host. The buffer is allocated
    /// eagerly at the plan's total size, so tests use small plans; execution
    /// requires [`Image::dual_mapped`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Overflow`] when the plan's total exceeds a `usize`.
    pub fn in_memory(plan: ImagePlan) -> Result<Self, Error> {
        let layout = plan.layout();
        Ok(Self {
            backing: Backing::Ram {
                rw: vec![0; layout.total_bytes],
            },
            plan,
            layout,
            isa: Isa::default(),
            slot_cursor: 0,
            rodata_cursor: 0,
            got_cursor: 0,
            unwind_cursor: 0,
            bound: BTreeMap::new(),
            bound_keys: BTreeMap::new(),
            live_relocs: BTreeMap::new(),
            publish_log: Vec::new(),
        })
    }

    /// The §2.5.2 dual map, per platform: on Linux one `memfd`, two `mmap`s —
    /// one `PROT_READ|PROT_EXEC`, one `PROT_READ|PROT_WRITE`, same fd; on
    /// macOS (§5 W18) the RX view plus one `mach_vm_remap` RW alias of the
    /// same physical pages — so a reader executes the RX view while a patcher
    /// writes the RW view with no stop-the-world and no byte aliasing. The
    /// `memfd` pages in on write and the Mach region grows by page, so even
    /// [`ImagePlan::dev`] only touches the bytes actually used.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when `memfd_create`, `ftruncate`, or `mmap`
    /// fails on Linux, when any Mach call fails on macOS, and on other
    /// platforms the dual map is deferred and this reports [`Error::Io`].
    pub fn dual_mapped(plan: ImagePlan) -> Result<Self, Error> {
        #[cfg(target_os = "linux")]
        {
            let layout = plan.layout();
            let (fd, rx, rw) = dual_map(layout.total_bytes)?;
            Ok(Self {
                backing: Backing::DualMap {
                    fd,
                    rx,
                    rw,
                    len: layout.total_bytes,
                },
                plan,
                layout,
                isa: Isa::default(),
                slot_cursor: 0,
                rodata_cursor: 0,
                got_cursor: 0,
                unwind_cursor: 0,
                bound: BTreeMap::new(),
                bound_keys: BTreeMap::new(),
                live_relocs: BTreeMap::new(),
                publish_log: Vec::new(),
            })
        }
        #[cfg(target_os = "macos")]
        {
            let layout = plan.layout();
            let (rx, rw) = crate::macos::dual_alias(layout.total_bytes)?;
            Ok(Self {
                backing: Backing::MacosAlias {
                    rx,
                    rw,
                    len: layout.total_bytes,
                },
                plan,
                layout,
                isa: Isa::default(),
                slot_cursor: 0,
                rodata_cursor: 0,
                got_cursor: 0,
                unwind_cursor: 0,
                bound: BTreeMap::new(),
                bound_keys: BTreeMap::new(),
                live_relocs: BTreeMap::new(),
                publish_log: Vec::new(),
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = plan;
            Err(Error::Io(
                "the dual-map W^X image needs the Linux memfd two-mmap or the \
                 macOS mach_vm_remap alias; this platform defers"
                    .to_string(),
            ))
        }
    }

    /// The GOT base address of `plan` — the address a relocation patches
    /// against for entry `entry` is `got_base_of(plan) + entry * 8`.
    #[must_use]
    pub fn got_base_of(plan: &ImagePlan) -> u64 {
        plan.layout().got_base
    }

    /// The region layout of this image.
    #[must_use]
    pub fn layout(&self) -> ImageLayout {
        self.layout
    }

    /// The image's §2.5.3 patching dialect — the ISA the relocation bytes
    /// compose for (§5 W19: "x86-64 RIP-relative patching + lane"). Set at
    /// construction through [`Image::with_isa`]; the default is the plan's
    /// primary target ([`Isa::Aarch64`]).
    #[must_use]
    pub fn isa(&self) -> Isa {
        self.isa
    }

    /// Select the §2.5.3 patching dialect: every relocation this image
    /// patches — at link, hot-patch, and relayout time — composes the
    /// chosen ISA's encodings, and a kind the dialect has no encoder for
    /// is refused with [`Error::Layout`]. The §2.5.4 publish order and the
    /// §2.5.1 regions are ISA-neutral.
    #[must_use]
    pub fn with_isa(mut self, isa: Isa) -> Self {
        self.isa = isa;
        self
    }

    /// Link an ingot: allocate a fresh slot and GOT entry, copy the code into
    /// the slot through the RW view, append the rodata, patch the relocations
    /// with the §2.5.3 encoders, clean the icache over the slot, and publish
    /// the entry with one release store (§2.5.4). Re-linking an already bound
    /// symbol is [`Error::Conflict`]; [`Image::hot_patch`] is the re-link path.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the symbol is already bound,
    /// [`Error::Full`] when the slots, rodata, or GOT region is exhausted,
    /// [`Error::NotFound`] when a relocation names a symbol this image has not
    /// bound, [`Error::Layout`] when a relocation claims an encoding this seam
    /// does not implement ([`RelocKind::LdrLit`], and every kind the image's
    /// [`Isa`] dialect has no §2.5.3 encoder for) or does not fit its site,
    /// and [`Error::Overflow`] when an offset does not fit.
    pub fn link(&mut self, ingot: &Ingot) -> Result<Binding, Error> {
        let symbol = ingot.header().symbol;
        if let Some(bound) = self.bound.get(&symbol) {
            // W52: the shared foreign mono item's idempotent re-link — the
            // same compile identity already binds this symbol from an
            // earlier crate's set, and the live binding serves the new
            // index's relocations. A different identity under one symbol
            // is the honest conflict (two bodies claiming one symbol).
            let same_body = self
                .bound_keys
                .get(&symbol)
                .is_some_and(|key| *key == ingot.header().key);
            if !same_body {
                return Err(Error::Conflict);
            }
            return Ok(Binding {
                symbol,
                slot_addr: bound.slot_addr,
                got_entry: bound.got_entry,
                code_len: bound.code_len,
            });
        }
        let placed = self.place(ingot)?;
        let got_entry = self.alloc_got()?;
        let binding = self.bind(symbol, &placed, got_entry);
        self.bound_keys.insert(symbol, ingot.header().key);
        self.emit(&binding, ingot, true, true)?;
        // The table is retained for §2.5.5: a relayout that moves this slot
        // re-patches the sites against their new addresses.
        self.live_relocs.insert(symbol, ingot.relocs().to_vec());
        Ok(binding)
    }

    /// Hot-patch a bound symbol (§2.5.4, §2.5.5): the new version lands in a
    /// fresh slot, the relocations are patched against it, and the **same**
    /// GOT entry is re-published with one release store. Callers that hold
    /// only the entry index see the new code after the store; the old slot's
    /// bytes are never mutated. A placement that exhausts the slots region
    /// triggers the §2.5.5 relayout.
    ///
    /// A failed patch is atomic in observable state (W74, W78): when any
    /// step fails — before or after a §2.5.5 relayout moved the live set —
    /// the previous binding, its GOT entry, its compile identity, its
    /// relocation table, the writer cursors, and the publish journal are
    /// exactly as before the patch, and the previous version executes from
    /// its original address.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the symbol is unbound or the ingot
    /// claims a different symbol, and the [`Image::link`] errors otherwise.
    pub fn hot_patch(&mut self, symbol: u64, ingot: &Ingot) -> Result<Binding, Error> {
        self.hot_patch_with(symbol, ingot, true)
    }

    /// The [`Image::hot_patch`] body with the §2.5.5 relayout's publication
    /// honesty as a lever: `republish = false` moves and re-patches the
    /// relocated functions but skips their GOT re-publish — the planted
    /// control the soundness oracle must catch. Private; the public
    /// [`Image::hot_patch`] always re-publishes.
    ///
    /// W78: a failure after the §2.5.5 relayout has moved the live set is
    /// rolled back rather than merely restoring the symbol's map entry. The
    /// relayout moves each live function down (`new <= old`); the undo
    /// moves every moved function back in descending old-offset order,
    /// re-patches its retained relocation table against the restored slot,
    /// cleans the icache, re-publishes the restored GOT entry, and restores
    /// the pre-relayout bindings, cursors, and publish-journal length. That
    /// makes the post-failure image observably identical to the pre-patch
    /// image — the old version executes from its original address.
    fn hot_patch_with(
        &mut self,
        symbol: u64,
        ingot: &Ingot,
        republish: bool,
    ) -> Result<Binding, Error> {
        let Some(bound) = self.bound.get(&symbol) else {
            return Err(Error::Conflict);
        };
        let got_entry = bound.got_entry;
        if ingot.header().symbol != symbol {
            return Err(Error::Conflict);
        }
        // W74/W78: publish is atomic per patch. Snapshot the bookkeeping
        // before placement so a failure after placement (an unencodable
        // relocation, a missing target, a truncated site) restores the
        // previous binding instead of leaving the symbol pointing at a
        // half-patched slot; a placement that triggered the §2.5.5 relayout
        // carries the undo record that also moves the live set back.
        let before_place = self.bound.clone();
        let before_cursors = (self.slot_cursor, self.rodata_cursor, self.unwind_cursor);
        let previous_key = self.bound_keys.get(&symbol).copied();
        let previous_relocs = self.live_relocs.get(&symbol).cloned();
        let previous_journal = self.publish_log.len();
        let (placed, relayout) = self.place_with(ingot, republish)?;
        let binding = self.bind(symbol, &placed, got_entry);
        // The patched version carries its own compile identity: the map's
        // entry moves with it, so a subsequent link's idempotency check
        // compares against the LIVE body, never the patched-over one.
        self.bound_keys.insert(symbol, ingot.header().key);
        self.live_relocs.insert(symbol, ingot.relocs().to_vec());
        if let Err(err) = self.emit(&binding, ingot, true, true) {
            match previous_key {
                Some(key) => {
                    self.bound_keys.insert(symbol, key);
                }
                None => {
                    self.bound_keys.remove(&symbol);
                }
            }
            match previous_relocs {
                Some(relocs) => {
                    self.live_relocs.insert(symbol, relocs);
                }
                None => {
                    self.live_relocs.remove(&symbol);
                }
            }
            if let Some(undo) = relayout {
                // W78: the relayout moved the live set; move it back and
                // re-publish the restored bindings so the previous
                // version executes from its original addresses.
                self.restore_relayout(&undo.checkpoint, &undo.moves, republish)?;
            } else {
                // No relayout moved the live set: the failed placement's
                // reserved cursors are dead space and are reclaimed too.
                self.bound = before_place;
                (self.slot_cursor, self.rodata_cursor, self.unwind_cursor) = before_cursors;
                self.publish_log.truncate(previous_journal);
            }
            return Err(err);
        }
        Ok(binding)
    }

    /// Reserve a GOT entry for a FOREIGN symbol the executing process
    /// binds later (`Image::bind_extern`): the W53 panic edge's call sites
    /// relocate through this entry, so a covered crate links before any
    /// stock address is known. Idempotent — a reserved symbol returns its
    /// existing binding. The entry stays unfilled (zero) until the
    /// executor publishes; only the `GotIndirectCall` relocation resolves
    /// through a pending reserve.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Full`] when the GOT region is exhausted.
    pub fn reserve_extern(&mut self, symbol: u64) -> Result<Binding, Error> {
        if let Some(bound) = self.bound.get(&symbol) {
            return Ok(Binding {
                symbol,
                slot_addr: bound.slot_addr,
                got_entry: bound.got_entry,
                code_len: bound.code_len,
            });
        }
        let got_entry = self.alloc_got()?;
        self.bound.insert(
            symbol,
            Bound {
                slot_addr: 0,
                got_entry,
                rod_addr: 0,
                unwind_addr: 0,
                stackmap_addr: 0,
                code_len: 0,
                pending: true,
                foreign: true,
            },
        );
        Ok(Binding {
            symbol,
            slot_addr: 0,
            got_entry,
            code_len: 0,
        })
    }

    /// The W58 per-function backend mixing reserve: every call target this
    /// ingot names that the image has not bound is reserved as a pending
    /// foreign symbol, so a covered Forge body can call an LLVM-tier body
    /// the mixed executor binds later through [`Image::bind_extern`]. The
    /// qualifying kinds are the compiler's call relocations — `Bl`,
    /// `AdrpLdrGot`, `GotIndirectCall`, and x86-64's `RipRel` — all of
    /// which a pending target patches through its GOT entry (the x86-64
    /// direct-call form becomes the `CALL [RIP+disp32]` indirect form for
    /// a pending symbol, since a pending symbol has no slot address). A
    /// rodata/branch/pointer relocation never reserves a symbol: those
    /// name offsets or in-image slots, and stay the honest
    /// [`Error::NotFound`] the link has always reported.
    ///
    /// Returns the symbols this call newly reserved, sorted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Integrity`] on an unknown relocation kind and
    /// [`Error::Full`] when the GOT region is exhausted.
    pub fn reserve_extern_targets(&mut self, ingot: &Ingot) -> Result<Vec<u64>, Error> {
        let mut added = Vec::new();
        for reloc in ingot.relocs() {
            let Some(kind) = reloc.kind_enum() else {
                return Err(Error::Integrity);
            };
            if !kind.is_got_call() || self.bound.contains_key(&reloc.target) {
                continue;
            }
            self.reserve_extern(reloc.target)?;
            added.push(reloc.target);
        }
        added.sort_unstable();
        added.dedup();
        Ok(added)
    }

    /// Publish the executing process's address for a reserved foreign
    /// symbol into its GOT entry (one release store — the §2.5.4 publish
    /// order). The W53 covered overflow edge's indirect call reaches the
    /// stock panic body through exactly this entry; the binding is
    /// process-local by construction (never baked into CAS bytes, never
    /// into an artifact).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the symbol carries a real in-image
    /// binding (two bodies claiming one symbol's slot semantics).
    pub fn bind_extern(&mut self, symbol: u64, address: u64) -> Result<Binding, Error> {
        if !self.bound.contains_key(&symbol) {
            self.reserve_extern(symbol)?;
        }
        let bound = self.bound.get_mut(&symbol).ok_or(Error::NotFound)?;
        if !bound.pending && bound.code_len != 0 {
            return Err(Error::Conflict);
        }
        bound.slot_addr = address;
        bound.pending = false;
        let binding = Binding {
            symbol,
            slot_addr: address,
            got_entry: bound.got_entry,
            code_len: 0,
        };
        self.publish(&binding);
        Ok(binding)
    }

    /// The current binding of `symbol` — the slot its latest version occupies
    /// and the GOT entry that publishes it. A `Binding` handed out by an
    /// earlier [`Image::link`] or [`Image::hot_patch`] can go stale when a
    /// §2.5.5 relayout relocates the slot; this answers with the live one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the symbol is unbound.
    pub fn binding(&self, symbol: u64) -> Result<Binding, Error> {
        let bound = self.bound.get(&symbol).ok_or(Error::NotFound)?;
        Ok(Binding {
            symbol,
            slot_addr: bound.slot_addr,
            got_entry: bound.got_entry,
            code_len: bound.code_len,
        })
    }

    /// The GOT entry address for `symbol`, load-acquired (§2.5.4: "Consumers
    /// load-acquire").
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the symbol is unbound.
    pub fn entry(&self, symbol: u64) -> Result<u64, Error> {
        let bound = self.bound.get(&symbol).ok_or(Error::NotFound)?;
        let got_off = self.got_offset(bound.got_entry)?;
        // SAFETY: the pointer is bounds-checked and 8-aligned, and the atomic
        // covers exactly one GOT entry.
        let entry = unsafe { AtomicU64::from_ptr(self.backing.got_ptr(got_off)?) };
        let loaded = entry.load(Ordering::Acquire);
        // The GOT holds the loaded address at execution time; the public view
        // stays image-relative (a foreign binding already names an address in
        // the executing process and is answered as-is).
        Ok(if bound.foreign {
            loaded
        } else {
            loaded.saturating_sub(self.loaded_base())
        })
    }

    /// A handle to execute a bound symbol through its GOT entry, for callers
    /// that must not hold a borrow of the image (a reader thread racing a
    /// patcher, §2.5.4's lock-free reader). The handle copies raw pointers
    /// into the mapping; it stays valid until the image is dropped, and must
    /// not outlive it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the symbol is unbound.
    pub fn entry_handle(&self, symbol: u64) -> Result<EntryHandle, Error> {
        let bound = self.bound.get(&symbol).ok_or(Error::NotFound)?;
        let got_off = self.got_offset(bound.got_entry)?;
        let got = self.backing.got_ptr(got_off)?;
        let (rx_base, len) = match &self.backing {
            Backing::Ram { rw } => (rw.as_ptr(), rw.len()),
            #[cfg(target_os = "linux")]
            Backing::DualMap { rx, len, .. } => (rx.cast_const(), *len),
            #[cfg(target_os = "macos")]
            Backing::MacosAlias { rx, len, .. } => (rx.cast_const(), *len),
        };
        Ok(EntryHandle {
            rx_base,
            got,
            base: self.loaded_base(),
            len,
            code_len: bound.code_len,
        })
    }

    /// The code bytes currently in the slot at `addr`, through the RW view.
    /// Linked slots hold the ingot's code verbatim, so this is the
    /// byte-identity check for a link.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the range leaves the mapping.
    pub fn code_at(&self, addr: u64, len: usize) -> Result<&[u8], Error> {
        let offset = Self::offset_of(addr)?;
        self.backing.rw_slice(offset, len)
    }

    /// The per-publish record of the §2.5.4 sync-core step: one entry per
    /// publish (link and hot-patch alike), `true` when the membarrier was
    /// issued between the icache clean and the release store. An entry that
    /// reads `false` while the kernel supports the call
    /// ([`sync_core_pipelines`]) is the skipped step
    /// [`Violation::SkippedSyncCore`] flags.
    #[must_use]
    pub fn publish_journal(&self) -> &[bool] {
        &self.publish_log
    }

    /// The rodata address `offset` bytes into the rodata the binding's ingot
    /// contributed — the address a `RodataPtr` or `AdrpAdd` relocation patches
    /// against.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the symbol is unbound and
    /// [`Error::Overflow`] when the offset leaves the region.
    pub fn rodata_addr_of(&self, binding: &Binding, offset: u64) -> Result<u64, Error> {
        let bound = self.bound.get(&binding.symbol).ok_or(Error::NotFound)?;
        bound.rod_addr.checked_add(offset).ok_or(Error::Overflow)
    }

    /// The address of the binding's version's unwind-table bytes in the
    /// unwind/stackmap region (§2.5.6 "register unwind"). The bytes may be
    /// empty — the address names the zero-length slot the version reserved.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the symbol is unbound.
    pub fn unwind_addr_of(&self, binding: &Binding) -> Result<u64, Error> {
        let bound = self.bound.get(&binding.symbol).ok_or(Error::NotFound)?;
        Ok(bound.unwind_addr)
    }

    /// The address of the binding's version's stack-map bytes, as
    /// [`Image::unwind_addr_of`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the symbol is unbound.
    pub fn stackmap_addr_of(&self, binding: &Binding) -> Result<u64, Error> {
        let bound = self.bound.get(&binding.symbol).ok_or(Error::NotFound)?;
        Ok(bound.stackmap_addr)
    }

    /// Allocate slot and rodata space for a new version (§2.5.5: every
    /// version, including a hot patch, lands in a fresh slot).
    fn place(&mut self, ingot: &Ingot) -> Result<Placed, Error> {
        self.place_with(ingot, true).map(|(placed, _)| placed)
    }

    /// The [`Image::place`] body with the §2.5.5 relayout's publication
    /// honesty as a lever: `republish = false` relocates the live functions
    /// but skips their GOT re-publish — the planted control the soundness
    /// oracle must catch. Private; the public placement always re-publishes.
    ///
    /// Returns the undo record of a §2.5.5 relayout this placement
    /// triggered (W78), so a caller whose later publish fails can move the
    /// live set back. A failure of the placement itself after the relayout
    /// is rolled back here before the error is returned.
    fn place_with(
        &mut self,
        ingot: &Ingot,
        republish: bool,
    ) -> Result<(Placed, Option<RelayoutUndo>), Error> {
        let code_len = ingot.code().len();
        let rod_len = ingot.rodata().len();
        let unwind_len = ingot.unwind().len();
        let stackmap_len = ingot.stackmap().len();
        let slot_off = align_up(self.slot_cursor, SLOT_GRANULE)?;
        if slot_off
            .checked_add(code_len)
            .is_none_or(|end| end > self.plan.slots)
        {
            // §3.5: "Slot overflows: Handled by §2.5.5 relayout". The region
            // is exhausted, so the image re-lays-out around the live
            // bindings; beyond relayout's reach this reports the honest
            // [`Error::Full`] — the handoff to the full peregrine release
            // link (§2.5.5).
            let checkpoint = self.relayout_checkpoint();
            let moves = self.relayout(republish)?;
            let undo = RelayoutUndo { checkpoint, moves };
            let retry = align_up(self.slot_cursor, SLOT_GRANULE)?;
            if retry
                .checked_add(code_len)
                .is_none_or(|end| end > self.plan.slots)
            {
                self.restore_relayout(&undo.checkpoint, &undo.moves, republish)?;
                return Err(Error::Full);
            }
            return match self.finish_place(code_len, rod_len, unwind_len, stackmap_len, retry) {
                Ok(placed) => Ok((placed, Some(undo))),
                Err(err) => {
                    self.restore_relayout(&undo.checkpoint, &undo.moves, republish)?;
                    Err(err)
                }
            };
        }
        Ok((
            self.finish_place(code_len, rod_len, unwind_len, stackmap_len, slot_off)?,
            None,
        ))
    }

    /// Complete a placement whose slot offset is settled: bound-check the
    /// rodata and unwind/stackmap regions, advance the cursors, and return
    /// the addresses.
    fn finish_place(
        &mut self,
        code_len: usize,
        rod_len: usize,
        unwind_len: usize,
        stackmap_len: usize,
        slot_off: usize,
    ) -> Result<Placed, Error> {
        let slot_end = slot_off.checked_add(code_len).ok_or(Error::Overflow)?;
        if slot_end > self.plan.slots {
            return Err(Error::Full);
        }
        let rod_end = self
            .rodata_cursor
            .checked_add(rod_len)
            .ok_or(Error::Overflow)?;
        if rod_end > self.plan.rodata {
            return Err(Error::Full);
        }
        let unwind_off = align_up(self.unwind_cursor, 8)?;
        let unwind_end = unwind_off.checked_add(unwind_len).ok_or(Error::Overflow)?;
        if unwind_end > self.plan.unwind {
            return Err(Error::Full);
        }
        let stackmap_off = unwind_end;
        let stackmap_end = stackmap_off
            .checked_add(stackmap_len)
            .ok_or(Error::Overflow)?;
        if stackmap_end > self.plan.unwind {
            return Err(Error::Full);
        }
        let slot_addr = TEXT_BASE + u64::try_from(slot_off).map_err(|_| Error::Overflow)?;
        let rod_addr = self
            .layout
            .rodata_base
            .checked_add(u64::try_from(self.rodata_cursor).map_err(|_| Error::Overflow)?)
            .ok_or(Error::Overflow)?;
        let unwind_addr = self
            .layout
            .unwind_base
            .checked_add(u64::try_from(unwind_off).map_err(|_| Error::Overflow)?)
            .ok_or(Error::Overflow)?;
        let stackmap_addr = self
            .layout
            .unwind_base
            .checked_add(u64::try_from(stackmap_off).map_err(|_| Error::Overflow)?)
            .ok_or(Error::Overflow)?;
        self.slot_cursor = slot_end;
        self.rodata_cursor = rod_end;
        self.unwind_cursor = stackmap_end;
        Ok(Placed {
            slot_addr,
            rod_addr,
            unwind_addr,
            stackmap_addr,
            code_len,
        })
    }

    /// The §2.5.5 relayout: re-locate the live bindings into compact fresh
    /// slots, reclaiming every superseded version's slot, and re-publish the
    /// moved functions' GOT entries in §2.5.4 order.
    ///
    /// The passes run in this order, each proved not to clobber a published
    /// slot:
    ///
    /// 1. **Placement.** Live bindings in ascending slot order are walked
    ///    against a granule-aligned cursor. Compaction only ever moves a
    ///    function down (`new ≤ old`), because the old placements were laid
    ///    out by the same cursor and dead slots only add space between them.
    ///    When the compacted live set does not fit the region — beyond
    ///    relayout's reach (§2.5.5) — this reports [`Error::Full`] and leaves
    ///    the image untouched.
    /// 2. **Binding update.** Every moved symbol's [`Bound`] records its
    ///    final slot address before any byte moves, so a re-patch resolves a
    ///    relocation target to its post-relayout address even when that
    ///    target moves later in the same pass.
    /// 3. **Move + re-patch + publish, per function in ascending order.** The
    ///    bytes are `memmove`d to the new slot, the retained relocation table
    ///    is re-patched against the new sites, the icache is cleaned, the
    ///    sync-core membarrier is issued, and the GOT entry is release-stored
    ///    — unless `republish` is `false`, the planted lever. Ascending order
    ///    keeps every write inside `[0, old_end)` of the function being
    ///    moved: already-moved functions live below the cursor, and a later
    ///    live function's old slot begins at or above the current one's end,
    ///    so no store ever lands in a slot a published entry still names.
    ///
    /// The `.rodata`, GOT, and unwind/stackmap regions are append-only by
    /// plan invariant (§2.5.1: "existing literals never move"; entries are
    /// never re-used), so only `.text` slots move and every rodata address,
    /// GOT entry index, and unwind/stackmap registration stays valid.
    ///
    /// W78: the relayout is undoable. It returns the `(symbol, old, new)`
    /// slot moves, and a failure inside pass 3 restores the checkpoint and
    /// moves the completed functions back before returning the error.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Full`] beyond relayout's reach and [`Error::Overflow`]
    /// when an offset does not fit.
    fn relayout(&mut self, republish: bool) -> Result<Vec<(u64, usize, usize)>, Error> {
        let checkpoint = self.relayout_checkpoint();
        let mut live: Vec<(u64, usize, usize)> = self
            .bound
            .iter()
            .map(|(&symbol, bound)| {
                let offset = Self::offset_of(bound.slot_addr)?;
                Ok((symbol, offset, bound.code_len))
            })
            .collect::<Result<Vec<_>, Error>>()?;
        live.sort_by_key(|&(_, offset, _)| offset);

        // Pass 1: compact placements. `moves` holds (symbol, old, new) for
        // the bindings that actually change address.
        let mut moves: Vec<(u64, usize, usize)> = Vec::new();
        let mut cursor = 0_usize;
        for (symbol, old_off, code_len) in live {
            let new_off = align_up(cursor, SLOT_GRANULE)?;
            let end = new_off.checked_add(code_len).ok_or(Error::Overflow)?;
            if end > self.plan.slots {
                // §2.5.5: "Beyond relayout's reach → full peregrine release
                // link" — the honest handoff, with the image untouched.
                return Err(Error::Full);
            }
            cursor = end;
            if new_off != old_off {
                moves.push((symbol, old_off, new_off));
            }
        }
        if moves.is_empty() {
            // Nothing to reclaim: the caller's own [`Error::Full`] stands.
            return Err(Error::Full);
        }

        // Pass 2: final addresses first, so a re-patch resolves a target to
        // its post-relayout slot even when that target moves later.
        for &(symbol, _, new_off) in &moves {
            let slot_addr = TEXT_BASE + u64::try_from(new_off).map_err(|_| Error::Overflow)?;
            self.bound
                .get_mut(&symbol)
                .expect("a live binding collected in pass 1")
                .slot_addr = slot_addr;
        }

        // Pass 3: move, re-patch, clean, sync, publish — per function.
        let mut done: Vec<(u64, usize, usize)> = Vec::new();
        for &(symbol, old_off, new_off) in &moves {
            let bound = self
                .bound
                .get(&symbol)
                .expect("a live binding collected in pass 1");
            let code_len = bound.code_len;
            let got_entry = bound.got_entry;
            let lo = old_off.min(new_off);
            let span = old_off
                .max(new_off)
                .checked_add(code_len)
                .ok_or(Error::Overflow)?
                - lo;
            if let Err(err) = (|| -> Result<(), Error> {
                let rw = self.backing.rw_slice_mut(lo, span)?;
                rw.copy_within(old_off - lo..old_off - lo + code_len, new_off - lo);
                Ok(())
            })() {
                self.restore_relayout(&checkpoint, &done, republish)?;
                return Err(err);
            }
            done.push((symbol, old_off, new_off));

            if let Err(err) = (|| -> Result<(), Error> {
                let slot_addr = TEXT_BASE + u64::try_from(new_off).map_err(|_| Error::Overflow)?;
                let binding = Binding {
                    symbol,
                    slot_addr,
                    got_entry,
                    code_len,
                };
                let relocs = self.live_relocs.get(&symbol).cloned().unwrap_or_default();
                for reloc in &relocs {
                    self.patch(&binding, reloc)?;
                }
                clear_cache(self.rw_ptr_at(new_off)?, code_len);
                // §2.5.4 order: write → icache clean → sync-core membarrier
                // → one release store. The plant lever skips only the store.
                let issued = sync_core_pipelines();
                self.publish_log.push(issued);
                if republish {
                    self.publish(&binding);
                }
                Ok(())
            })() {
                self.restore_relayout(&checkpoint, &done, republish)?;
                return Err(err);
            }
        }
        self.slot_cursor = cursor;
        Ok(moves)
    }

    /// Snapshot the bookkeeping a §2.5.5 relayout starts from (W78).
    fn relayout_checkpoint(&self) -> RelayoutCheckpoint {
        RelayoutCheckpoint {
            bound: self.bound.clone(),
            cursors: (self.slot_cursor, self.rodata_cursor, self.unwind_cursor),
            journal_len: self.publish_log.len(),
        }
    }

    /// Undo a §2.5.5 relayout (W78): restore the checkpoint's bindings,
    /// cursors, and publish-journal length, then move every relocated
    /// function back to its pre-relayout slot in descending old-offset
    /// order, re-patch its retained relocation table against the restored
    /// slot, clean the icache, and re-publish the restored GOT entry.
    ///
    /// The forward passes only move functions down, so descending order
    /// moves the highest-address function first; its old slot is above
    /// every remaining moved slot, and each restored old slot is disjoint
    /// from the ones still waiting below it.
    fn restore_relayout(
        &mut self,
        checkpoint: &RelayoutCheckpoint,
        moves: &[(u64, usize, usize)],
        republish: bool,
    ) -> Result<(), Error> {
        self.bound = checkpoint.bound.clone();
        (self.slot_cursor, self.rodata_cursor, self.unwind_cursor) = checkpoint.cursors;
        self.publish_log.truncate(checkpoint.journal_len);
        let mut ordered = moves.to_vec();
        ordered.sort_by_key(|&(_, old_off, _)| old_off);
        for &(symbol, old_off, new_off) in ordered.iter().rev() {
            let bound = *self.bound.get(&symbol).ok_or(Error::NotFound)?;
            let code_len = bound.code_len;
            let lo = old_off.min(new_off);
            let span = old_off
                .max(new_off)
                .checked_add(code_len)
                .ok_or(Error::Overflow)?
                - lo;
            let rw = self.backing.rw_slice_mut(lo, span)?;
            rw.copy_within(new_off - lo..new_off - lo + code_len, old_off - lo);
            let binding = Binding {
                symbol,
                slot_addr: TEXT_BASE + u64::try_from(old_off).map_err(|_| Error::Overflow)?,
                got_entry: bound.got_entry,
                code_len,
            };
            let relocs = self.live_relocs.get(&symbol).cloned().unwrap_or_default();
            for reloc in &relocs {
                self.patch(&binding, reloc)?;
            }
            clear_cache(self.rw_ptr_at(old_off)?, code_len);
            // The rollback re-publishes the pre-patch entries; the journal
            // was truncated to the checkpoint so a failed patch leaves its
            // per-publish record exactly as before.
            let _issued = sync_core_pipelines();
            if republish {
                self.publish(&binding);
            }
        }
        Ok(())
    }

    /// Bind a placed version to a GOT entry and return its public binding.
    fn bind(&mut self, symbol: u64, placed: &Placed, got_entry: usize) -> Binding {
        self.bound.insert(
            symbol,
            Bound {
                slot_addr: placed.slot_addr,
                got_entry,
                rod_addr: placed.rod_addr,
                unwind_addr: placed.unwind_addr,
                stackmap_addr: placed.stackmap_addr,
                code_len: placed.code_len,
                pending: false,
                foreign: false,
            },
        );
        Binding {
            symbol,
            slot_addr: placed.slot_addr,
            got_entry,
            code_len: placed.code_len,
        }
    }

    /// Allocate the next GOT entry.
    fn alloc_got(&mut self) -> Result<usize, Error> {
        if self.got_cursor >= self.plan.got_entries {
            return Err(Error::Full);
        }
        self.got_cursor += 1;
        Ok(self.got_cursor - 1)
    }

    /// Copy code and rodata, patch the relocations, and publish. With
    /// `ordered = false` the release store lands **before** the write — the
    /// planted §2.5.4 reorder the soundness oracle must catch. With
    /// `sync = false` the §2.5.4 sync-core membarrier is skipped — the
    /// planted unsynced lever the soundness oracle must catch while the
    /// kernel supports it. Every publish appends one journal entry to
    /// [`Image::publish_journal`].
    fn emit(
        &mut self,
        binding: &Binding,
        ingot: &Ingot,
        ordered: bool,
        sync: bool,
    ) -> Result<(), Error> {
        if ordered {
            let issued = self.write_code_and_patch(binding, ingot, sync)?;
            self.publish_log.push(issued);
        }
        self.publish(binding);
        if !ordered {
            let issued = self.write_code_and_patch(binding, ingot, sync)?;
            self.publish_log.push(issued);
        }
        Ok(())
    }

    /// RW-view write of the code bytes and rodata, relocation patching, the
    /// icache clean, and — while `sync` asks for it and the kernel supports
    /// the call — the §2.5.4 sync-core membarrier: everything that must
    /// happen before the release store. Returns whether the membarrier was
    /// issued, for the publish journal.
    fn write_code_and_patch(
        &mut self,
        binding: &Binding,
        ingot: &Ingot,
        sync: bool,
    ) -> Result<bool, Error> {
        let slot_off = Self::offset_of(binding.slot_addr)?;
        let code_len = ingot.code().len();
        let rw = self.backing.rw_slice_mut(slot_off, code_len)?;
        rw.copy_from_slice(ingot.code());

        let rod_addr = self
            .bound
            .get(&binding.symbol)
            .ok_or(Error::NotFound)?
            .rod_addr;
        let rod_off = Self::offset_of(rod_addr)?;
        let rod_len = ingot.rodata().len();
        let rw_rodata = self.backing.rw_slice_mut(rod_off, rod_len)?;
        rw_rodata.copy_from_slice(ingot.rodata());

        // §2.5.6 dev link: "register unwind" — the version's unwind table and
        // stack map land in the append-only region at the addresses the
        // placement reserved; opaque to the patcher, addressable by the
        // runtime.
        let bound = self.bound.get(&binding.symbol).ok_or(Error::NotFound)?;
        let unwind_off = Self::offset_of(bound.unwind_addr)?;
        let rw_unwind = self
            .backing
            .rw_slice_mut(unwind_off, ingot.unwind().len())?;
        rw_unwind.copy_from_slice(ingot.unwind());
        let stackmap_off = Self::offset_of(bound.stackmap_addr)?;
        let rw_stackmap = self
            .backing
            .rw_slice_mut(stackmap_off, ingot.stackmap().len())?;
        rw_stackmap.copy_from_slice(ingot.stackmap());

        for reloc in ingot.relocs() {
            self.patch(binding, reloc)?;
        }
        clear_cache(self.rw_ptr_at(slot_off)?, code_len);
        // §2.5.4: "On Linux also `membarrier(
        // MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,...)` to sync other
        // cores' pipelines" — the last step before the release store.
        Ok(sync && sync_core_pipelines())
    }

    /// The x86-64 GOT-indirect call the W53 panic edge and the W58 mixed
    /// backend share: `CALL [RIP+disp32]` (6 B) with the disp patching to
    /// the symbol's GOT entry — the entry names a foreign or pending
    /// address the executing process publishes (the stock panic body, an
    /// LLVM-tier body).
    fn write_x86_64_got_call(
        &mut self,
        binding: &Binding,
        site: u64,
        got_entry: usize,
    ) -> Result<(), Error> {
        let got_addr = self.got_addr(got_entry)?;
        let disp = i32::try_from(got_addr.cast_signed() - (site.cast_signed() + 6))
            .map_err(|_| Error::Layout)?;
        let mut bytes = vec![0xFF_u8, 0x15]; // CALL [RIP+disp32]
        bytes.extend_from_slice(&disp.to_le_bytes());
        self.write_bytes(binding, site, 6, &bytes)
    }

    /// Patch one relocation at its site with the §2.5.3 encodings.
    fn patch(&mut self, binding: &Binding, reloc: &Reloc) -> Result<(), Error> {
        let code_off = usize::try_from(reloc.code_off).map_err(|_| Error::Overflow)?;
        let Some(kind) = reloc.kind_enum() else {
            return Err(Error::Integrity);
        };
        let site = binding
            .slot_addr
            .checked_add(u64::try_from(code_off).map_err(|_| Error::Overflow)?)
            .ok_or(Error::Overflow)?;
        match (self.isa, kind) {
            // x86-64 dialect (§2.5.3's RIP-relative pair, §5 W19): both
            // direct-call kinds patch the plan's "CALL rel32 =
            // `0xE8 || le32(target-(pc+5))`" — the x86-64 form is a direct
            // call, so the record's GOT-indirect `AdrpLdrGot` trampoline
            // has no x86-64 encoder (refused below).
            (Isa::Aarch64, RelocKind::RipRel)
            | (Isa::X86_64, RelocKind::Bl | RelocKind::RipRel) => {
                let target = self.resolve(reloc.target)?;
                // W58 mixed backend: a pending foreign symbol has no slot
                // address (its code is the LLVM tier's, bound later) —
                // the call routes through the symbol's GOT entry instead
                // (`CALL [RIP+disp32]`, the GotIndirectCall form), so one
                // `bind_extern` publishes the LLVM-tier address to it.
                if target.pending {
                    return self.write_x86_64_got_call(binding, site, target.got_entry);
                }
                let bytes = x86_64::call(site, target.slot_addr);
                self.write_bytes(binding, site, CALL_BYTES, &bytes)
            }
            // §2.5.3: "rodata address: `adrp` + `add(rd, rd, target & 0xFFF)`"
            // (AArch64); the x86-64 dialect patches the same §2.5.6
            // `RodataPtr` record as the plan's "MOV r64,[RIP+disp32] =
            // `REX.W + 0x8B + ModRM(00,reg,101) || le32(target-(pc+7))`" —
            // the pointer lands in register 0 (RAX), the encoding's reg
            // index.
            (Isa::X86_64, RelocKind::RodataPtr) => {
                let bound = self.bound.get(&binding.symbol).ok_or(Error::NotFound)?;
                let addr = bound
                    .rod_addr
                    .checked_add(reloc.target)
                    .ok_or(Error::Overflow)?;
                self.patch_rodata_ptr_x86_64(binding, site, addr)
            }
            // The W53 panic edge's call: indirect THROUGH the GOT entry,
            // so the entry can carry a FOREIGN address (the stock panic
            // body the executor binds). The x86-64 form is the plan's
            // `CALL [RIP+disp32]` (6 B) with disp patched to the entry's
            // address; the `AArch64` form is the §2.5.3 ADRP+LDR+BR
            // trampoline (the AdrpLdrGot shape) loading the same entry.
            (Isa::X86_64, RelocKind::GotIndirectCall) => {
                let target = self.resolve(reloc.target)?;
                self.write_x86_64_got_call(binding, site, target.got_entry)
            }
            // The W53 Location record's file pointer: an 8-byte word inside
            // the ingot's RODATA patched to another rodata offset of the
            // same ingot. `code_off` names the RODATA offset of the word —
            // the site arithmetic runs on the binding's rodata base, not
            // the slot.
            (_, RelocKind::DataPtr) => {
                let bound = self.bound.get(&binding.symbol).ok_or(Error::NotFound)?;
                let rod_site = bound
                    .rod_addr
                    .checked_add(u64::try_from(code_off).map_err(|_| Error::Overflow)?)
                    .ok_or(Error::Overflow)?;
                let offset = Self::offset_of(rod_site)?;
                // W53: the record's pointer word is DEREFERENCED by its
                // consumer (the stock panic body reads the Location's file
                // pointer as an address), so the word must carry the
                // target bytes' REAL mapped address in this process — not
                // the image's region offset, which no code can read. The
                // RW view names the same memfd pages the RX view serves,
                // and the binding is process-local by construction (never
                // CAS bytes, never an artifact).
                let target_offset = Self::offset_of(
                    bound
                        .rod_addr
                        .checked_add(reloc.target)
                        .ok_or(Error::Overflow)?,
                )?;
                let real = u64::try_from(self.rw_ptr_at(target_offset)? as usize)
                    .map_err(|_| Error::Overflow)?;
                let rw = self
                    .backing
                    .rw_slice_mut(offset, 8)
                    .map_err(|_| Error::Layout)?;
                rw.copy_from_slice(&real.to_le_bytes());
                Ok(())
            }
            // §2.5.3 gives the x86-64 dialect only the two RIP-relative
            // forms above; the direct branch and the ADRP+ADD pair are
            // `AArch64` encodings, and `LdrLit` has no encoder at all
            // (either dialect). Refusing with [`Error::Layout`] keeps the
            // plan's "never invent a second format" honesty on the new
            // dialect.
            (Isa::X86_64, RelocKind::AdrpLdrGot | RelocKind::B | RelocKind::AdrpAdd)
            | (_, RelocKind::LdrLit) => Err(Error::Layout),
            // §2.5.1 invariant 1: calls reach their target through the GOT
            // (the W53 panic edge's GotIndirectCall included — the same
            // §2.5.3 trampoline span the direct calls compose).
            (Isa::Aarch64, RelocKind::Bl | RelocKind::AdrpLdrGot | RelocKind::GotIndirectCall) => {
                let target = self.resolve(reloc.target)?;
                let got_addr = self.got_addr(target.got_entry)?;
                self.write_words(
                    binding,
                    site,
                    TRAMPOLINE_BYTES,
                    &[
                        aarch64::adrp(16, site, got_addr),
                        aarch64::ldr(16, 16, u32::try_from((got_addr & 0xFFF) / 8).unwrap_or(0)),
                        aarch64::blr(16),
                    ],
                )
            }
            // Direct branch to the bound slot (intra-image control flow).
            (Isa::Aarch64, RelocKind::B) => {
                let target = self.resolve(reloc.target)?;
                self.write_words(
                    binding,
                    site,
                    BRANCH_BYTES,
                    &[aarch64::b(site, target.slot_addr)],
                )
            }
            // §2.5.3: "rodata address: `adrp` + `add(rd, rd, target & 0xFFF)`".
            (Isa::Aarch64, RelocKind::AdrpAdd | RelocKind::RodataPtr) => {
                let bound = self.bound.get(&binding.symbol).ok_or(Error::NotFound)?;
                let addr = bound
                    .rod_addr
                    .checked_add(reloc.target)
                    .ok_or(Error::Overflow)?;
                self.write_words(
                    binding,
                    site,
                    ADRP_ADD_BYTES,
                    &[
                        aarch64::adrp(8, site, addr),
                        aarch64::add(8, 8, u32::try_from(addr & 0xFFF).unwrap_or(0)),
                    ],
                )
            }
        }
    }

    /// Resolve a relocation target symbol to its binding.
    fn resolve(&self, symbol: u64) -> Result<Bound, Error> {
        self.bound.get(&symbol).copied().ok_or(Error::NotFound)
    }

    /// The x86-64 `RodataPtr` completion: the site's own bytes name the
    /// shape the patch serves. An emitter body carries the pointer-form
    /// opcodes already (the W53 panic path's `LEA r64,[RIP+disp]` — the
    /// emitter's dst sits in the `ModRM` reg field), so the disp32 patches
    /// in place and the full rewrite would clobber the emitter's
    /// register. A reserved span (the W19 fixtures' 7-byte canonical nop)
    /// carries no opcode bytes, so the patch writes the §2.5.3 form IN
    /// FULL — `REX.W + 0x8B + ModRM(00,reg,101) || le32(target-(pc+7))`,
    /// register 0 (RAX), the encoding's reg index — the bytes the W19
    /// fixture's acceptance reads. The in-place regression (the W53
    /// change dropped the full rewrite for BOTH shapes) left the reserved
    /// span's opcode bytes unwritten, the W19 rodata leg red since; the
    /// read-back names which shape the patch completes, never a guessed
    /// layout.
    fn patch_rodata_ptr_x86_64(
        &mut self,
        binding: &Binding,
        site: u64,
        addr: u64,
    ) -> Result<(), Error> {
        let disp = i32::try_from(addr.cast_signed() - (site.cast_signed() + 7))
            .map_err(|_| Error::Layout)?;
        let opcodes = self.code_at(site, 3)?;
        let pointer_form = opcodes.len() == 3
            && (opcodes[0] & 0xF8) == 0x48 // REX.W (the w bit set)
            && matches!(opcodes[1], 0x8B | 0x8D) // MOV/LEA r64, r/m64
            && (opcodes[2] & 0xC7) == 0x05; // mod=00, rm=101: RIP-relative
        if pointer_form {
            self.write_bytes(binding, site + 3, 4, &disp.to_le_bytes())
        } else {
            let mut bytes = Vec::with_capacity(MOV_RIP_BYTES);
            bytes.extend_from_slice(&[0x48, 0x8B, 0x05]); // REX.W + 0x8B + ModRM(00,0,101)
            bytes.extend_from_slice(&disp.to_le_bytes());
            self.write_bytes(binding, site, MOV_RIP_BYTES, &bytes)
        }
    }

    /// Write `words.len() * 4` bytes of little-endian words at `site`, after
    /// checking the patch fits inside its slot's code.
    fn write_words(
        &mut self,
        binding: &Binding,
        site: u64,
        span: usize,
        words: &[u32],
    ) -> Result<(), Error> {
        let mut bytes = Vec::with_capacity(words.len() * 4);
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        self.write_bytes(binding, site, span, &bytes)
    }

    /// Bytes writer shared by the encoders; `span` is the encoding's length
    /// the site must reserve inside its slot's code.
    fn write_bytes(
        &mut self,
        binding: &Binding,
        site: u64,
        span: usize,
        bytes: &[u8],
    ) -> Result<(), Error> {
        let bound = self.bound.get(&binding.symbol).ok_or(Error::NotFound)?;
        let code_off = usize::try_from(site - bound.slot_addr).map_err(|_| Error::Overflow)?;
        if code_off.saturating_add(span) > bound.code_len {
            return Err(Error::Layout);
        }
        let offset = Self::offset_of(site)?;
        let rw = self.backing.rw_slice_mut(offset, bytes.len())?;
        rw.copy_from_slice(bytes);
        Ok(())
    }

    /// Publish the binding's slot address with one release store (§2.5.4).
    fn publish(&self, binding: &Binding) {
        let got_off = self
            .got_offset(binding.got_entry)
            .expect("the entry was allocated for this binding");
        // SAFETY: the pointer is bounds-checked and 8-aligned; the release
        // store is the single publication point.
        let entry = unsafe {
            AtomicU64::from_ptr(
                self.backing
                    .got_ptr(got_off)
                    .expect("the entry was allocated for this binding"),
            )
        };
        // The GOT is the only pointer the JIT code dereferences: a consumer
        // in the image branches through it without knowing the mapping base,
        // so an in-image binding publishes as the LOADED address. A foreign
        // binding already names an address in the executing process (the
        // stock panic body) and is stored as-is. On the RAM oracle the base
        // is zero, so the published value stays the image-relative slot the
        // determinism tests read.
        let foreign = self
            .bound
            .get(&binding.symbol)
            .is_some_and(|bound| bound.foreign);
        let value = if foreign {
            binding.slot_addr
        } else {
            self.loaded_base()
                .checked_add(binding.slot_addr)
                .expect("the slot lies inside the mapping")
        };
        entry.store(value, Ordering::Release);
    }

    /// The address the image's zero-based layout starts at in this process:
    /// zero for the RAM oracle, the RX mapping's address for a real backing.
    fn loaded_base(&self) -> u64 {
        match &self.backing {
            Backing::Ram { .. } => 0,
            #[cfg(target_os = "linux")]
            Backing::DualMap { rx, .. } => u64::try_from(*rx as usize).unwrap_or(0),
            #[cfg(target_os = "macos")]
            Backing::MacosAlias { rx, .. } => u64::try_from(*rx as usize).unwrap_or(0),
        }
    }

    /// Absolute address of a GOT entry.
    fn got_addr(&self, entry: usize) -> Result<u64, Error> {
        let step = u64::try_from(GOT_ENTRY_BYTES).map_err(|_| Error::Overflow)?;
        let offset = u64::try_from(entry)
            .map_err(|_| Error::Overflow)?
            .checked_mul(step)
            .ok_or(Error::Overflow)?;
        self.layout
            .got_base
            .checked_add(offset)
            .ok_or(Error::Overflow)
    }

    /// Byte offset of a GOT entry inside the mapping.
    fn got_offset(&self, entry: usize) -> Result<usize, Error> {
        Self::offset_of(self.got_addr(entry)?)
    }

    /// Byte offset of an absolute image address inside the backing.
    fn offset_of(addr: u64) -> Result<usize, Error> {
        let offset = addr.checked_sub(TEXT_BASE).ok_or(Error::Overflow)?;
        usize::try_from(offset).map_err(|_| Error::Overflow)
    }

    /// Raw RW pointer at `offset`, for the icache clean.
    fn rw_ptr_at(&self, offset: usize) -> Result<*mut u8, Error> {
        match &self.backing {
            Backing::Ram { rw } => {
                if offset > rw.len() {
                    return Err(Error::Truncated);
                }
                // SAFETY: the offset is inside the buffer, which is never
                // reallocated after construction.
                Ok(unsafe { rw.as_ptr().cast_mut().add(offset) })
            }
            #[cfg(target_os = "linux")]
            Backing::DualMap { rw, len, .. } => {
                if offset > *len {
                    return Err(Error::Truncated);
                }
                // SAFETY: the offset is inside the RW mapping.
                Ok(unsafe { rw.add(offset) })
            }
            #[cfg(target_os = "macos")]
            Backing::MacosAlias { rw, len, .. } => {
                if offset > *len {
                    return Err(Error::Truncated);
                }
                // SAFETY: the offset is inside the RW alias.
                Ok(unsafe { rw.add(offset) })
            }
        }
    }

    /// The unordered hot patch the planted control drives: the release store
    /// lands before the code bytes are written. Private; the public
    /// [`Image::hot_patch`] always follows §2.5.4's order.
    fn hot_patch_unordered(&mut self, symbol: u64, ingot: &Ingot) -> Result<Binding, Error> {
        let Some(bound) = self.bound.get(&symbol) else {
            return Err(Error::Conflict);
        };
        let got_entry = bound.got_entry;
        if ingot.header().symbol != symbol {
            return Err(Error::Conflict);
        }
        let placed = self.place(ingot)?;
        let binding = self.bind(symbol, &placed, got_entry);
        self.emit(&binding, ingot, false, true)?;
        self.live_relocs.insert(symbol, ingot.relocs().to_vec());
        Ok(binding)
    }

    /// The §2.5.4 planted lever: hot-patch in the honest write → publish
    /// order but skip the sync-core membarrier between the icache clean and
    /// the release store. Private; the public [`Image::hot_patch`] always
    /// issues the step while the kernel supports it.
    fn hot_patch_unsynced(&mut self, symbol: u64, ingot: &Ingot) -> Result<Binding, Error> {
        let Some(bound) = self.bound.get(&symbol) else {
            return Err(Error::Conflict);
        };
        let got_entry = bound.got_entry;
        if ingot.header().symbol != symbol {
            return Err(Error::Conflict);
        }
        let placed = self.place(ingot)?;
        let binding = self.bind(symbol, &placed, got_entry);
        self.emit(&binding, ingot, true, false)?;
        self.live_relocs.insert(symbol, ingot.relocs().to_vec());
        Ok(binding)
    }
}

/// A handle to one bound symbol's GOT entry, for readers that must not hold a
/// borrow of the image while a patcher works (§2.5.4's lock-free reader). The
/// handle copies raw pointers into the image's mapping; it must not outlive
/// the image.
pub struct EntryHandle {
    rx_base: *const u8,
    got: *mut u64,
    /// The mapping's address for the image's zero-based layout: the GOT
    /// carries loaded addresses on a real mapping, offsets on the RAM oracle.
    base: u64,
    len: usize,
    code_len: usize,
}

// SAFETY: the pointers alias the image's mapping, which outlives every handle
// (callers join their threads before dropping the image). The GOT pointer is
// only used through atomics; the RX pointer is only read.
unsafe impl Send for EntryHandle {}
unsafe impl Sync for EntryHandle {}

impl EntryHandle {
    /// Load-acquire the entry's GOT slot (§2.5.4: "Consumers load-acquire").
    #[must_use]
    pub fn load_entry(&self) -> u64 {
        // SAFETY: the pointer is the 8-aligned GOT entry copied at creation.
        unsafe { AtomicU64::from_ptr(self.got).load(Ordering::Acquire) }
    }

    /// The published entry as an offset into this image's mapping: the GOT
    /// holds the loaded address on a real backing and the offset itself on
    /// the RAM oracle, so the mapping base is subtracted here.
    fn entry_offset(&self) -> Result<usize, Error> {
        let offset = self
            .load_entry()
            .checked_sub(self.base)
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or(Error::Overflow)?;
        if offset >= self.len {
            return Err(Error::Truncated);
        }
        Ok(offset)
    }

    /// Execute the published version as `extern "C" fn() -> u32` (x86-64).
    ///
    /// # Panics
    ///
    /// Panics when the published entry leaves the mapping — a publication
    /// bug, since every published address is a slot this image allocated.
    #[must_use]
    pub fn call_x86_64(&self) -> u32 {
        let addr = self
            .entry_offset()
            .expect("the published entry lies in the mapping");
        // SAFETY: the address is inside the mapping and holds a complete
        // function (the release store publishes only fully written slots).
        let code =
            unsafe { std::slice::from_raw_parts(self.rx_base.add(addr), self.code_len.max(1)) };
        let entry: extern "C" fn() -> u32 = unsafe {
            // SAFETY: the bytes are executable machine code published through
            // the GOT; the fixture's calling convention is `extern "C"`.
            core::mem::transmute::<*const u8, extern "C" fn() -> u32>(code.as_ptr())
        };
        entry()
    }

    /// Execute the published version as `extern "C" fn() -> u32` on the
    /// `AArch64` lane — the §5 W18 macOS leg's execute helper, where the
    /// W16 fixture's execution assertions were reported not-run (the
    /// machine code a macOS arm64 image serves is the `AArch64` dialect's).
    /// The call form is host-neutral: the GOT entry names the slot and the
    /// calling convention is `extern "C"`.
    ///
    /// # Panics
    ///
    /// Panics when the published entry leaves the mapping — a publication
    /// bug, since every published address is a slot this image allocated.
    #[must_use]
    pub fn call_aarch64(&self) -> u32 {
        let addr = self
            .entry_offset()
            .expect("the published entry lies in the mapping");
        // SAFETY: the address is inside the mapping and holds a complete
        // function (the release store publishes only fully written slots).
        let code =
            unsafe { std::slice::from_raw_parts(self.rx_base.add(addr), self.code_len.max(1)) };
        let entry: extern "C" fn() -> u32 = unsafe {
            // SAFETY: the bytes are executable machine code published through
            // the GOT; the fixture's calling convention is `extern "C"`.
            core::mem::transmute::<*const u8, extern "C" fn() -> u32>(code.as_ptr())
        };
        entry()
    }

    /// Execute the published version with the mini-ABI's two arriving word
    /// arguments and the 64-bit return word (x86-64): the `SysV` convention
    /// passes the two words in rdi/rsi, exactly the arrival registers the
    /// emitter's prologue moves out of, and returns in rax. The W51
    /// differential edge: the
    /// checked-arithmetic acceptance executes forged bodies with runtime
    /// operands and compares the words against stock semantics.
    ///
    /// # Panics
    ///
    /// Panics when the published entry leaves the mapping — a publication
    /// bug, since every published address is a slot this image allocated.
    #[must_use]
    pub fn call_x86_64_words(&self, a: u64, b: u64) -> u64 {
        let addr = self
            .entry_offset()
            .expect("the published entry lies in the mapping");
        // SAFETY: the address is inside the mapping and holds a complete
        // function (the release store publishes only fully written slots).
        let code =
            unsafe { std::slice::from_raw_parts(self.rx_base.add(addr), self.code_len.max(1)) };
        let entry: extern "C" fn(u64, u64) -> u64 = unsafe {
            // SAFETY: the bytes are executable machine code published
            // through the GOT; the mini-ABI's calling convention is
            // `extern "C"` with the two word args in rdi/rsi and the return
            // word in rax.
            core::mem::transmute::<*const u8, extern "C" fn(u64, u64) -> u64>(code.as_ptr())
        };
        entry(a, b)
    }

    /// Execute the published version with the two arriving word arguments
    /// and the 64-bit return word on the `AArch64` lane: `extern "C"
    /// fn(u64, u64) -> u64` — x0/x1 carry the args (the arrival registers
    /// the prologue moves out of), x0 the return word. The macOS-lane twin
    /// of [`call_x86_64_words`](Self::call_x86_64_words), reported not-run
    /// on hosts the arm lane cannot execute (W18's standing not-run).
    ///
    /// # Panics
    ///
    /// Panics when the published entry leaves the mapping — a publication
    /// bug, since every published address is a slot this image allocated.
    #[must_use]
    pub fn call_aarch64_words(&self, a: u64, b: u64) -> u64 {
        let addr = self
            .entry_offset()
            .expect("the published entry lies in the mapping");
        // SAFETY: the address is inside the mapping and holds a complete
        // function (the release store publishes only fully written slots).
        let code =
            unsafe { std::slice::from_raw_parts(self.rx_base.add(addr), self.code_len.max(1)) };
        let entry: extern "C" fn(u64, u64) -> u64 = unsafe {
            // SAFETY: the bytes are executable machine code published
            // through the GOT; the mini-ABI's calling convention is
            // `extern "C"` with the two word args in x0/x1 and the return
            // word in x0.
            core::mem::transmute::<*const u8, extern "C" fn(u64, u64) -> u64>(code.as_ptr())
        };
        entry(a, b)
    }

    /// The RX view of the published code, for readers that inspect bytes
    /// instead of executing them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the published entry leaves the
    /// mapping.
    pub fn code(&self) -> Result<&[u8], Error> {
        let addr = self.entry_offset()?;
        if addr
            .checked_add(self.code_len)
            .is_none_or(|end| end > self.len)
        {
            return Err(Error::Truncated);
        }
        // SAFETY: the range is inside the mapping, which outlives the handle.
        Ok(unsafe { std::slice::from_raw_parts(self.rx_base.add(addr), self.code_len) })
    }
}

/// Clean the icache over a code range. §2.5.4. On macOS the clean is
/// `sys_icache_invalidate` over the range (§5 W18's real edge); on Linux
/// x86-64 the icache is coherent and the clean is a no-op (the plan's
/// `__builtin___clear_cache` compiles to the same); on Linux `AArch64` the
/// asm cleans and invalidates each 64-byte line the range touches, then
/// issues the `dsb ish` / `isb` barrier. The range is inside the image's
/// mapping, so the last rounded-up line still addresses mapped memory.
fn clear_cache(ptr: *mut u8, len: usize) {
    #[cfg(target_os = "macos")]
    {
        crate::macos::invalidate_icache(ptr, len);
    }
    #[cfg(not(target_os = "macos"))]
    {
        #[cfg(target_arch = "aarch64")]
        {
            use core::arch::asm;
            let mut line = ptr;
            let lines = len.div_ceil(CACHE_LINE);
            // SAFETY: the range is inside the image's mapping; the asm cleans the
            // data cache to the point of unification and invalidates the
            // instruction cache for each 64-byte line, then orders the
            // maintenance before any fetch.
            unsafe {
                for _ in 0..lines {
                    asm!(
                        "dc cvau, {0}",
                        "ic ivau, {0}",
                        in(reg) line,
                        options(nostack, preserves_flags),
                    );
                    line = line.add(CACHE_LINE);
                }
                asm!("dsb ish", "isb", options(nostack, preserves_flags));
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            // x86-64 (and every other host this crate targets) has a coherent
            // icache: stores are visible to fetch without explicit maintenance.
            let _ = ptr;
            let _ = len;
        }
    }
}

/// Linux uapi `membarrier` command (uapi `1 << 5`): sync other cores'
/// pipelines that entered the calling process. §2.5.4.
pub const MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE: libc::c_long = 32;

/// Linux uapi `membarrier` command (uapi `1 << 6`): register the calling
/// process for [`MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE`]. §2.5.4.
pub const MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE: libc::c_long = 64;

/// The §2.5.4 sync-core seam, Linux-only: `membarrier(
/// MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE)` state.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod sync_core {
    use std::sync::atomic::{AtomicU8, Ordering};

    /// The `membarrier` syscall number for the plan's Linux targets (uapi
    /// `sys_membarrier`): x86-64 = 324, arm64 = 283.
    #[cfg(target_arch = "x86_64")]
    pub(super) const SYS_MEMBARRIER: libc::c_long = 324;
    #[cfg(target_arch = "aarch64")]
    pub(super) const SYS_MEMBARRIER: libc::c_long = 283;

    /// Registration state: `0` unknown, `1` registered, `2` unavailable.
    static STATE: AtomicU8 = AtomicU8::new(0);

    /// Issue one raw `membarrier` syscall; `true` when the kernel accepted
    /// it (rc 0).
    pub(super) fn call(cmd: libc::c_long) -> bool {
        // SAFETY: `membarrier` takes the command, flags (0), and cpu id (0 —
        // unused for the non-targeted commands); the syscall reads and
        // writes no caller memory, so it cannot violate memory safety.
        unsafe { libc::syscall(SYS_MEMBARRIER, cmd, 0, 0) == 0 }
    }

    /// Register once per process, then issue one sync-core barrier. `true`
    /// when the barrier was issued; `false` when the kernel refuses the
    /// mode (pre-4.14, hardened) — the honest degradation.
    pub(super) fn issue() -> bool {
        match STATE.load(Ordering::Relaxed) {
            1 => call(super::MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE),
            2 => false,
            _ => {
                let registered = call(super::MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE);
                STATE.store(if registered { 1 } else { 2 }, Ordering::Relaxed);
                registered && call(super::MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE)
            }
        }
    }
}

/// The §2.5.4 sync-core step: `membarrier(
/// MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE)` to sync other cores'
/// pipelines, issued between the icache clean and the GOT release store of
/// every publish.
///
/// The first call registers the process for the mode (one uapi
/// `REGISTER_PRIVATE_EXPEDITED_SYNC_CORE` call); every later call issues one
/// barrier. The call is best-effort: a kernel without the mode (pre-4.14, or
/// a hardened host that refuses the registration) reports `false` and the
/// publish proceeds on the `dsb ish`/`isb` the icache clean already issued —
/// the publish journal ([`Image::publish_journal`]) records the
/// degradation. Non-Linux hosts report `false`: the plan's membarrier
/// sentence is Linux-only, and macOS orders through `sys_icache_invalidate`
/// instead.
///
/// Returns whether the barrier was issued.
#[must_use]
pub fn sync_core_pipelines() -> bool {
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        sync_core::issue()
    }
    #[cfg(not(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
/// Create the §2.5.2 dual map: one `memfd`, an RX and an RW mapping.
///
/// # Errors
///
/// Returns [`Error::Io`] when `memfd_create`, `ftruncate`, or `mmap` fails,
/// and [`Error::Overflow`] when the total exceeds an `off_t`.
fn dual_map(total: usize) -> Result<(std::os::unix::io::RawFd, *mut u8, *mut u8), Error> {
    let name = c"smelt-image";
    // SAFETY: memfd_create takes a nul-terminated name and flags; the fd is
    // checked before use and owned by the caller.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(Error::Io(std::io::Error::last_os_error().to_string()));
    }
    let Ok(size) = libc::off_t::try_from(total) else {
        // SAFETY: closing the fd this function owns prevents the leak.
        unsafe { libc::close(fd) };
        return Err(Error::Overflow);
    };
    // SAFETY: ftruncate sizes the memfd the fd refers to; failure is checked.
    if unsafe { libc::ftruncate(fd, size) } != 0 {
        // SAFETY: closing the fd this function owns prevents the leak.
        unsafe { libc::close(fd) };
        return Err(Error::Io(std::io::Error::last_os_error().to_string()));
    }
    // SAFETY: each mmap maps `total` bytes of the memfd fd; MAP_FAILED is
    // checked and the RX mapping is cleaned up if the RW mapping fails.
    let rx = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            total,
            libc::PROT_READ | libc::PROT_EXEC,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if rx == libc::MAP_FAILED {
        // SAFETY: closing the fd this function owns prevents the leak.
        unsafe { libc::close(fd) };
        return Err(Error::Io(std::io::Error::last_os_error().to_string()));
    }
    let rw = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            total,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        )
    };
    if rw == libc::MAP_FAILED {
        // SAFETY: unmapping the RX view this function created and closing the
        // fd it owns prevents the leak.
        unsafe {
            libc::munmap(rx, total);
            libc::close(fd);
        }
        return Err(Error::Io(std::io::Error::last_os_error().to_string()));
    }
    Ok((fd, rx.cast::<u8>(), rw.cast::<u8>()))
}

/// One step of the hot-patch soundness schedule (§3.7 DST over §2.5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageOp {
    /// Link `version` of the fixture under the schedule's symbol.
    Link {
        /// The fixture version; the version byte is the code's identity.
        version: u32,
    },
    /// Hot-patch the symbol to `version` in §2.5.4 order (write → publish).
    HotPatch {
        /// The fixture version to publish.
        version: u32,
    },
    /// Hot-patch the symbol with the §2.5.4 ordering inverted (publish →
    /// write) — the planted lever the oracle must catch.
    HotPatchReordered {
        /// The fixture version whose bytes are published late.
        version: u32,
    },
    /// Hot-patch the symbol in the honest §2.5.4 write → publish order but
    /// **without** the sync-core membarrier — the planted lever the oracle
    /// must catch while the kernel supports the call.
    HotPatchUnsynced {
        /// The fixture version to publish unsynced.
        version: u32,
    },
    /// Execute the symbol through the GOT and require the served version to
    /// be `expect` — and, in every case, a version somebody published.
    Read {
        /// The version an honest image must serve here.
        expect: u32,
    },
    /// Link `version` of the fixture under `symbol` — the multi-symbol op the
    /// §2.5.5 relayout schedule uses to fill the slots region.
    LinkSym {
        /// The symbol to bind.
        symbol: u64,
        /// The fixture version; the version word is the code's identity.
        version: u32,
    },
    /// Hot-patch `symbol` to `version` in §2.5.4 order (write → publish). A
    /// placement that exhausts the slots region triggers the §2.5.5 relayout.
    HotPatchSym {
        /// The symbol to re-publish.
        symbol: u64,
        /// The fixture version to publish.
        version: u32,
    },
    /// Hot-patch `symbol` to `version`, but a §2.5.5 relayout triggered by
    /// the placement skips the GOT re-publish of the functions it relocates —
    /// the planted lever the oracle must catch.
    HotPatchSymStaleRelayout {
        /// The symbol to re-publish.
        symbol: u64,
        /// The fixture version to publish.
        version: u32,
    },
    /// Serve `symbol` through its GOT entry and require the version to be
    /// `expect` — and, in every case, a version somebody published.
    ReadSym {
        /// The symbol to observe.
        symbol: u64,
        /// The version an honest image must serve here.
        expect: u32,
    },
}

/// The symbol every schedule version binds.
const DST_SYMBOL: u64 = 0xD571;

/// The fixture ingot for `(symbol, version)`: `mov eax, version; ret`, so the
/// served immediate identifies the exact code version observed.
fn symbol_ingot(symbol: u64, version: u32) -> Ingot {
    let key = Key::domain(
        "smelt image dst",
        &[&symbol.to_le_bytes(), &version.to_le_bytes()],
    );
    let imm = version.to_le_bytes();
    let mut builder = IngotBuilder::new(key);
    builder.symbol(symbol);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.unwind(&version.to_le_bytes());
    builder.stackmap(&version.to_le_bytes()[..2]);
    builder.finish().expect("the version ingot must build")
}

/// The fixture ingot for the schedule's symbol and `version`.
fn version_ingot(version: u32) -> Ingot {
    symbol_ingot(DST_SYMBOL, version)
}

/// The version a fixture's code bytes serve, from the `mov eax, imm32`
/// immediate.
fn version_of(code: &[u8]) -> u32 {
    u32::from_le_bytes([code[1], code[2], code[3], code[4]])
}

/// Drive `ops` against a fresh RAM image with the default soundness plan.
///
/// See [`drive_image_in`] for the oracle's contract.
#[must_use]
pub fn drive_image(ops: &[ImageOp]) -> Report {
    drive_image_in(
        &ImagePlan {
            slots: 4096,
            rodata: 1024,
            got_entries: 4,
            data: 64,
            unwind: 4096,
        },
        ops,
    )
}

/// Drive `ops` against a fresh RAM image of `plan`, checking after every
/// [`ImageOp::Read`] and [`ImageOp::ReadSym`] that the served bytes identify
/// the version the schedule expects — and, in every case, a version somebody
/// published. After every op the oracle also audits the §2.5.5 structural
/// invariant: live slots are granule-aligned and disjoint, and every GOT
/// entry names its binding's current slot. Every publish is held to the
/// §2.5.4 sync-core step: an honest publish journals the step exactly as
/// available on this host, and a journal entry that differs — a skipped step
/// while the kernel supports the call — is [`Violation::SkippedSyncCore`].
/// §3.7: every invariant carries a planted-bug control —
/// [`planted_publish_reorder`], [`planted_sync_core_skip`], and
/// [`planted_relayout_stale_publish`] are this oracle's.
///
/// # Panics
///
/// Panics when `plan` cannot back an image — a caller bug, since every plan
/// this oracle takes fits a `usize`.
#[must_use]
pub fn drive_image_in(plan: &ImagePlan, ops: &[ImageOp]) -> Report {
    let mut violations = Vec::new();
    let Ok(mut image) = Image::in_memory(*plan) else {
        return Report {
            violations: vec![Violation::StoreError],
        };
    };
    // The sync-core step's live availability, probed once per drive: every
    // honest publish's journal entry must match it.
    let probe = sync_core_pipelines();
    let mut published: Vec<(u64, u32)> = Vec::new();
    for op in ops {
        match *op {
            ImageOp::Link { version } => {
                let before = image.publish_journal().len();
                if image.link(&version_ingot(version)).is_ok() {
                    published.push((DST_SYMBOL, version));
                } else {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::LinkSym { symbol, version } => {
                let before = image.publish_journal().len();
                if image.link(&symbol_ingot(symbol, version)).is_ok() {
                    published.push((symbol, version));
                } else {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::HotPatch { version } => {
                let before = image.publish_journal().len();
                if image.hot_patch(DST_SYMBOL, &version_ingot(version)).is_ok() {
                    published.push((DST_SYMBOL, version));
                } else {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::HotPatchSym { symbol, version } => {
                let before = image.publish_journal().len();
                if image
                    .hot_patch(symbol, &symbol_ingot(symbol, version))
                    .is_ok()
                {
                    published.push((symbol, version));
                } else {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::HotPatchSymStaleRelayout { symbol, version } => {
                let before = image.publish_journal().len();
                if image
                    .hot_patch_with(symbol, &symbol_ingot(symbol, version), false)
                    .is_ok()
                {
                    published.push((symbol, version));
                } else {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::HotPatchReordered { version } => {
                let before = image.publish_journal().len();
                if image
                    .hot_patch_unordered(DST_SYMBOL, &version_ingot(version))
                    .is_err()
                {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::HotPatchUnsynced { version } => {
                let before = image.publish_journal().len();
                if image
                    .hot_patch_unsynced(DST_SYMBOL, &version_ingot(version))
                    .is_ok()
                {
                    published.push((DST_SYMBOL, version));
                } else {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::Read { expect } => {
                check_served(&image, DST_SYMBOL, expect, &published, &mut violations);
            }
            ImageOp::ReadSym { symbol, expect } => {
                check_served(&image, symbol, expect, &published, &mut violations);
            }
        }
        audit_bindings(&image, &mut violations);
    }
    Report { violations }
}

/// Compare the version `symbol` serves through its GOT entry against `expect`
/// and the schedule's published set.
fn check_served(
    image: &Image,
    symbol: u64,
    expect: u32,
    published: &[(u64, u32)],
    violations: &mut Vec<Violation>,
) {
    match image
        .entry(symbol)
        .and_then(|addr| image.code_at(addr, FIXTURE_LEN))
    {
        Ok(code) => {
            let served = version_of(code);
            if served != expect || !published.contains(&(symbol, served)) {
                violations.push(Violation::WrongBytes);
            }
        }
        Err(_) => violations.push(Violation::StoreError),
    }
}

/// Audit the image's structural invariants after one op: live slots are
/// granule-aligned and disjoint, and every GOT entry names its binding's
/// current slot (§2.5.5: a relayout "updates its GOT entry, re-publishes").
fn audit_bindings(image: &Image, violations: &mut Vec<Violation>) {
    let mut ranges: Vec<(u64, u64)> = image
        .bound
        .values()
        .map(|bound| {
            let len = u64::try_from(bound.code_len).unwrap_or(u64::MAX);
            (bound.slot_addr, bound.slot_addr.saturating_add(len))
        })
        .collect();
    ranges.sort_unstable();
    for pair in ranges.windows(2) {
        if pair[0].1 > pair[1].0 || pair[0].0 % u64::try_from(SLOT_GRANULE).unwrap_or(1) != 0 {
            violations.push(Violation::WrongBytes);
        }
    }
    for (&symbol, bound) in &image.bound {
        if image.entry(symbol) != Ok(bound.slot_addr) {
            violations.push(Violation::StaleBinding);
        }
    }
}

/// Flag a publish whose journal entries disagree with the sync-core step's
/// live availability: a skipped step while the kernel supports the call is
/// [`Violation::SkippedSyncCore`]; a degradation the kernel forced is not.
fn check_sync(image: &Image, before: usize, available: bool, violations: &mut Vec<Violation>) {
    if image.publish_journal()[before..]
        .iter()
        .any(|issued| *issued != available)
    {
        violations.push(Violation::SkippedSyncCore);
    }
}

/// The §2.5.4 soundness schedule: link, read, and two honest hot patches, a
/// read after each. An image whose publish ordering holds reports zero
/// violations.
#[must_use]
pub fn hot_patch_schedule() -> Vec<ImageOp> {
    vec![
        ImageOp::Link { version: 1 },
        ImageOp::Read { expect: 1 },
        ImageOp::HotPatch { version: 2 },
        ImageOp::Read { expect: 2 },
        ImageOp::HotPatch { version: 1 },
        ImageOp::Read { expect: 1 },
        ImageOp::HotPatch { version: 2 },
        ImageOp::Read { expect: 2 },
    ]
}

/// The planted control: one reordered hot patch (publish before write). The
/// reader then observes a GOT entry whose slot holds no published version —
/// at least one [`Violation::WrongBytes`].
#[must_use]
pub fn planted_publish_reorder() -> Report {
    drive_image(&[
        ImageOp::Link { version: 1 },
        ImageOp::Read { expect: 1 },
        ImageOp::HotPatchReordered { version: 2 },
        ImageOp::Read { expect: 2 },
    ])
}

/// The planted control for the §2.5.4 sync-core step: one hot patch in the
/// honest write → publish order but without the membarrier
/// ([`ImageOp::HotPatchUnsynced`]). While the kernel supports the call, the
/// reader still observes the new version — the ordering held — but the
/// oracle flags [`Violation::SkippedSyncCore`]: other cores' pipelines may
/// hold the stale instructions for the entry the release store just
/// published.
#[must_use]
pub fn planted_sync_core_skip() -> Report {
    drive_image(&[
        ImageOp::Link { version: 1 },
        ImageOp::Read { expect: 1 },
        ImageOp::HotPatchUnsynced { version: 2 },
        ImageOp::Read { expect: 2 },
    ])
}

/// The fixture version a §2.5.5 schedule binds for `(symbol, generation)`:
/// the symbol for the first version, the symbol's high nibble bumped for the
/// second, so every served immediate identifies both the symbol and the
/// generation it came from.
fn relayout_version(symbol: u64, generation: u8) -> u32 {
    let base = u32::try_from(symbol & 0xFF).unwrap_or(0);
    if generation == 0 {
        base
    } else {
        base + 0x10 * u32::from(generation)
    }
}

/// The §2.5.5 relayout schedule: eight one-granule symbols fill the slots
/// region while two hot patches retire their first versions, so the seventh
/// symbol's link exhausts the region and the image re-lays-out around the six
/// live bindings — reclaiming the two dead slots, relocating every function
/// above them, and re-publishing each moved entry. An honest image serves
/// every symbol's published version through its entry afterwards.
#[must_use]
pub fn relayout_schedule() -> Vec<ImageOp> {
    const A: u64 = 0xA1;
    const B: u64 = 0xA2;
    const C: u64 = 0xA3;
    const D: u64 = 0xA4;
    const E: u64 = 0xA5;
    const F: u64 = 0xA6;
    const G: u64 = 0xA7;
    vec![
        ImageOp::LinkSym {
            symbol: A,
            version: relayout_version(A, 0),
        },
        ImageOp::HotPatchSym {
            symbol: A,
            version: relayout_version(A, 1),
        },
        ImageOp::LinkSym {
            symbol: B,
            version: relayout_version(B, 0),
        },
        ImageOp::HotPatchSym {
            symbol: B,
            version: relayout_version(B, 1),
        },
        ImageOp::LinkSym {
            symbol: C,
            version: relayout_version(C, 0),
        },
        ImageOp::LinkSym {
            symbol: D,
            version: relayout_version(D, 0),
        },
        ImageOp::LinkSym {
            symbol: E,
            version: relayout_version(E, 0),
        },
        ImageOp::LinkSym {
            symbol: F,
            version: relayout_version(F, 0),
        },
        // The region is exhausted: this placement relayouts around the live
        // set and reclaims the two dead slots.
        ImageOp::LinkSym {
            symbol: G,
            version: relayout_version(G, 0),
        },
        ImageOp::ReadSym {
            symbol: A,
            expect: relayout_version(A, 1),
        },
        ImageOp::ReadSym {
            symbol: B,
            expect: relayout_version(B, 1),
        },
        ImageOp::ReadSym {
            symbol: C,
            expect: relayout_version(C, 0),
        },
        ImageOp::ReadSym {
            symbol: D,
            expect: relayout_version(D, 0),
        },
        ImageOp::ReadSym {
            symbol: E,
            expect: relayout_version(E, 0),
        },
        ImageOp::ReadSym {
            symbol: F,
            expect: relayout_version(F, 0),
        },
        ImageOp::ReadSym {
            symbol: G,
            expect: relayout_version(G, 0),
        },
    ]
}

/// Drive `ops` against the §2.5.5 relayout plan: eight one-granule slots, so
/// a schedule of eight symbols exhausts the region exactly where the
/// relayout must fire.
///
/// # Panics
///
/// Panics when the relayout plan cannot back an image — a caller bug, since
/// the plan fits a `usize`.
#[must_use]
pub fn drive_relayout(ops: &[ImageOp]) -> Report {
    drive_image_in(
        &ImagePlan {
            slots: 512,
            rodata: 256,
            got_entries: 16,
            data: 64,
            unwind: 4096,
        },
        ops,
    )
}

/// The planted control for the §2.5.5 relayout: the exhausted-region hot
/// patch whose relayout relocates the live functions but skips their GOT
/// re-publish. The entries still name the superseded slots — bytes another
/// function now occupies — so the oracle reports at least one
/// [`Violation::StaleBinding`] and, through the stale entries, at least one
/// [`Violation::WrongBytes`].
#[must_use]
pub fn planted_relayout_stale_publish() -> Report {
    const A: u64 = 0xA1;
    const B: u64 = 0xA2;
    const C: u64 = 0xA3;
    const D: u64 = 0xA4;
    const E: u64 = 0xA5;
    const F: u64 = 0xA6;
    drive_relayout(&[
        ImageOp::LinkSym {
            symbol: A,
            version: relayout_version(A, 0),
        },
        ImageOp::HotPatchSym {
            symbol: A,
            version: relayout_version(A, 1),
        },
        ImageOp::LinkSym {
            symbol: B,
            version: relayout_version(B, 0),
        },
        ImageOp::HotPatchSym {
            symbol: B,
            version: relayout_version(B, 1),
        },
        ImageOp::LinkSym {
            symbol: C,
            version: relayout_version(C, 0),
        },
        ImageOp::LinkSym {
            symbol: D,
            version: relayout_version(D, 0),
        },
        ImageOp::LinkSym {
            symbol: E,
            version: relayout_version(E, 0),
        },
        ImageOp::LinkSym {
            symbol: F,
            version: relayout_version(F, 0),
        },
        // The region is exhausted: this hot patch relayouts, and under the
        // plant the relocated functions' entries are never re-published.
        ImageOp::HotPatchSymStaleRelayout {
            symbol: C,
            version: relayout_version(C, 1),
        },
        ImageOp::ReadSym {
            symbol: A,
            expect: relayout_version(A, 1),
        },
        ImageOp::ReadSym {
            symbol: B,
            expect: relayout_version(B, 1),
        },
        ImageOp::ReadSym {
            symbol: C,
            expect: relayout_version(C, 1),
        },
        ImageOp::ReadSym {
            symbol: D,
            expect: relayout_version(D, 0),
        },
        ImageOp::ReadSym {
            symbol: E,
            expect: relayout_version(E, 0),
        },
        ImageOp::ReadSym {
            symbol: F,
            expect: relayout_version(F, 0),
        },
    ])
}
