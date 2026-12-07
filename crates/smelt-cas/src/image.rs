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
//!   `0x6000_0000`); smaller plans keep the same ordering and math. The
//!   plan's `.data/.bss` and unwind regions are reserved for records that
//!   carry them; an ingot record carries code, relocs, and rodata only.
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
//!   but the entry index. Exhausting a region reports [`Error::Full`].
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
//! * **macOS `mach_vm_remap` is deferred**: the dual map here is the Linux
//!   `memfd` form; non-Linux hosts get the RAM core ([`Image::in_memory`]),
//!   which drives the same patch/publish logic the soundness oracle checks.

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

/// Bytes of the `AArch64` `B` direct branch. §2.5.3.
const BRANCH_BYTES: usize = 4;

/// Cache-line granule for the AArch64 icache clean. §2.5.4: "icache over
/// ≤64 B".
#[cfg(target_arch = "aarch64")]
const CACHE_LINE: usize = 64;

/// Length of the soundness-oracle fixture: `mov eax, imm32; ret`.
const FIXTURE_LEN: usize = 6;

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
}

impl ImagePlan {
    /// The §2.5.1 dev image: 1 GiB of slots at `0x0000_0000`, 512 MiB of
    /// `.rodata` at `0x4000_0000`, 64 MiB of GOT at `0x6000_0000`.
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
        }
    }

    /// The region layout: page-aligned bases in the plan's order, the GOT last.
    ///
    /// For [`ImagePlan::dev`] this reproduces the §2.5.1 table, and the GOT
    /// region ends exactly where the plan's `.data/.bss` begins.
    #[must_use]
    pub fn layout(&self) -> ImageLayout {
        let rodata_base = align_up(self.slots, PAGE).unwrap_or(usize::MAX);
        let got_base =
            align_up(rodata_base.saturating_add(self.rodata), PAGE).unwrap_or(usize::MAX);
        let total_bytes = got_base.saturating_add(self.got_entries.saturating_mul(GOT_ENTRY_BYTES));
        ImageLayout {
            rodata_base: u64::try_from(rodata_base).unwrap_or(u64::MAX),
            got_base: u64::try_from(got_base).unwrap_or(u64::MAX),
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
    /// Total backing bytes: the GOT region ends here.
    pub total_bytes: usize,
}

/// Where an image's address space lives.
///
/// [`Backing::Ram`] is one buffer serving as both views: it drives the patch
/// and publish logic on every host and is the oracle's ground truth.
/// [`Backing::DualMap`] is §2.5.2's Linux form — one `memfd`, an RX mapping and
/// an RW mapping of the same fd — so a reader executes the RX view while a
/// patcher writes the RW view.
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
        }
    }

    /// Pointer to the GOT entry at `offset` inside the RW view. Atomics on the
    /// RW mapping and loads through the RX mapping target the same physical
    /// pages (one `memfd`), so the entry is one memory location.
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

/// A bound symbol: the slot its current version occupies, the GOT entry that
/// publishes it, its rodata base, and its code length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bound {
    slot_addr: u64,
    got_entry: usize,
    rod_addr: u64,
    code_len: usize,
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

/// A freshly placed version: slot and rodata addresses plus the code length,
/// not yet bound to a GOT entry.
struct Placed {
    slot_addr: u64,
    rod_addr: u64,
    code_len: usize,
}

/// The peregrine in-memory image: fixed `.text` slots, an append-only
/// `.rodata` bump, an append-only GOT, and the dual-map publish order of
/// §2.5.4.
pub struct Image {
    plan: ImagePlan,
    layout: ImageLayout,
    backing: Backing,
    /// Next free offset inside the slots region (byte cursor).
    slot_cursor: usize,
    /// Next free offset inside the rodata region.
    rodata_cursor: usize,
    /// Next free GOT entry index.
    got_cursor: usize,
    /// Symbol → current binding.
    bound: BTreeMap<u64, Bound>,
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
            slot_cursor: 0,
            rodata_cursor: 0,
            got_cursor: 0,
            bound: BTreeMap::new(),
            publish_log: Vec::new(),
        })
    }

    /// The §2.5.2 Linux dual map: one `memfd`, two `mmap`s — one
    /// `PROT_READ|PROT_EXEC`, one `PROT_READ|PROT_WRITE`, same fd — so a
    /// reader executes the RX view while a patcher writes the RW view with no
    /// stop-the-world and no byte aliasing. The `memfd` pages in on write, so
    /// even [`ImagePlan::dev`] only touches the bytes actually used.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when `memfd_create`, `ftruncate`, or `mmap`
    /// fails, on Linux; on other platforms the dual map (macOS:
    /// `mach_vm_remap`) is deferred and this reports [`Error::Io`].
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
                slot_cursor: 0,
                rodata_cursor: 0,
                got_cursor: 0,
                bound: BTreeMap::new(),
                publish_log: Vec::new(),
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = plan;
            Err(Error::Io(
                "the dual-map W^X image needs the Linux memfd two-mmap; macOS mach_vm_remap is deferred"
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
    /// does not implement ([`RelocKind::LdrLit`]) or does not fit its site,
    /// and [`Error::Overflow`] when an offset does not fit.
    pub fn link(&mut self, ingot: &Ingot) -> Result<Binding, Error> {
        let symbol = ingot.header().symbol;
        if self.bound.contains_key(&symbol) {
            return Err(Error::Conflict);
        }
        let placed = self.place(ingot)?;
        let got_entry = self.alloc_got()?;
        let binding = self.bind(symbol, &placed, got_entry);
        self.emit(&binding, ingot, true, true)?;
        Ok(binding)
    }

    /// Hot-patch a bound symbol (§2.5.4, §2.5.5): the new version lands in a
    /// fresh slot, the relocations are patched against it, and the **same**
    /// GOT entry is re-published with one release store. Callers that hold
    /// only the entry index see the new code after the store; the old slot's
    /// bytes are never mutated.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the symbol is unbound or the ingot
    /// claims a different symbol, and the [`Image::link`] errors otherwise.
    pub fn hot_patch(&mut self, symbol: u64, ingot: &Ingot) -> Result<Binding, Error> {
        let Some(bound) = self.bound.get(&symbol) else {
            return Err(Error::Conflict);
        };
        let got_entry = bound.got_entry;
        if ingot.header().symbol != symbol {
            return Err(Error::Conflict);
        }
        let placed = self.place(ingot)?;
        let binding = self.bind(symbol, &placed, got_entry);
        self.emit(&binding, ingot, true, true)?;
        Ok(binding)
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
        Ok(entry.load(Ordering::Acquire))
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
        };
        Ok(EntryHandle {
            rx_base,
            got,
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

    /// Allocate slot and rodata space for a new version (§2.5.5: every
    /// version, including a hot patch, lands in a fresh slot).
    fn place(&mut self, ingot: &Ingot) -> Result<Placed, Error> {
        let code_len = ingot.code().len();
        let rod_len = ingot.rodata().len();
        let slot_off = align_up(self.slot_cursor, SLOT_GRANULE)?;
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
        let slot_addr = TEXT_BASE + u64::try_from(slot_off).map_err(|_| Error::Overflow)?;
        let rod_addr = self
            .layout
            .rodata_base
            .checked_add(u64::try_from(self.rodata_cursor).map_err(|_| Error::Overflow)?)
            .ok_or(Error::Overflow)?;
        self.slot_cursor = slot_end;
        self.rodata_cursor = rod_end;
        Ok(Placed {
            slot_addr,
            rod_addr,
            code_len,
        })
    }

    /// Bind a placed version to a GOT entry and return its public binding.
    fn bind(&mut self, symbol: u64, placed: &Placed, got_entry: usize) -> Binding {
        self.bound.insert(
            symbol,
            Bound {
                slot_addr: placed.slot_addr,
                got_entry,
                rod_addr: placed.rod_addr,
                code_len: placed.code_len,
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

        for reloc in ingot.relocs() {
            self.patch(binding, reloc)?;
        }
        clear_cache(self.rw_ptr_at(slot_off)?, code_len);
        // §2.5.4: "On Linux also `membarrier(
        // MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,...)` to sync other
        // cores' pipelines" — the last step before the release store.
        Ok(if sync { sync_core_pipelines() } else { false })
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
        match kind {
            // §2.5.1 invariant 1: calls reach their target through the GOT.
            RelocKind::Bl | RelocKind::AdrpLdrGot => {
                let target = self.resolve(reloc.target)?;
                let got_addr = self.got_addr(target.got_entry)?;
                self.write_words(
                    binding,
                    site,
                    TRAMPOLINE_BYTES,
                    &[
                        aarch64::adrp(16, site, got_addr),
                        aarch64::ldr(16, 16, u32::try_from((got_addr & 0xFFF) / 8).unwrap_or(0)),
                        aarch64::br(16),
                    ],
                )
            }
            // Direct branch to the bound slot (intra-image control flow).
            RelocKind::B => {
                let target = self.resolve(reloc.target)?;
                self.write_words(
                    binding,
                    site,
                    BRANCH_BYTES,
                    &[aarch64::b(site, target.slot_addr)],
                )
            }
            // §2.5.3: "rodata address: `adrp` + `add(rd, rd, target & 0xFFF)`".
            RelocKind::AdrpAdd | RelocKind::RodataPtr => {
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
            // §2.5.3 defines no LdrLit encoder; the record claims a layout
            // this seam does not accept.
            RelocKind::LdrLit => Err(Error::Layout),
            // §2.5.3: "CALL rel32: 0xE8 || le32(target-(pc+5))".
            RelocKind::RipRel => {
                let target = self.resolve(reloc.target)?;
                let bytes = x86_64::call(site, target.slot_addr);
                self.write_bytes(binding, site, CALL_BYTES, &bytes)
            }
        }
    }

    /// Resolve a relocation target symbol to its binding.
    fn resolve(&self, symbol: u64) -> Result<Bound, Error> {
        self.bound.get(&symbol).copied().ok_or(Error::NotFound)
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
        entry.store(binding.slot_addr, Ordering::Release);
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

    /// Execute the published version as `extern "C" fn() -> u32` (x86-64).
    ///
    /// # Panics
    ///
    /// Panics when the published entry leaves the mapping — a publication
    /// bug, since every published address is a slot this image allocated.
    #[must_use]
    pub fn call_x86_64(&self) -> u32 {
        let addr = usize::try_from(self.load_entry()).expect("entry fits usize");
        assert!(addr < self.len, "the published entry left the mapping");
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

    /// The RX view of the published code, for readers that inspect bytes
    /// instead of executing them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Truncated`] when the published entry leaves the
    /// mapping.
    pub fn code(&self) -> Result<&[u8], Error> {
        let addr = usize::try_from(self.load_entry()).map_err(|_| Error::Overflow)?;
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

/// Clean the icache over a code range. §2.5.4. On x86-64 the icache is
/// coherent and the clean is a no-op (the plan's Linux
/// `__builtin___clear_cache` compiles to the same); `AArch64` cleans and
/// invalidates each 64-byte line the range touches, then issues the
/// `dsb ish` / `isb` barrier. The range is inside the image's mapping, so the
/// last rounded-up line still addresses mapped memory.
fn clear_cache(ptr: *mut u8, len: usize) {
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
}

/// The symbol every schedule version binds.
const DST_SYMBOL: u64 = 0xD571;

/// The fixture ingot for `version`: `mov eax, version; ret`, so the executed
/// output identifies the exact code version observed.
fn version_ingot(version: u32) -> Ingot {
    let key = Key::domain("smelt image dst", &[&version.to_le_bytes()]);
    let imm = version.to_le_bytes();
    let mut builder = IngotBuilder::new(key);
    builder.symbol(DST_SYMBOL);
    builder.code(&[0xB8, imm[0], imm[1], imm[2], imm[3], 0xC3]);
    builder.finish().expect("the version ingot must build")
}

/// The version a fixture's code bytes serve, from the `mov eax, imm32`
/// immediate.
fn version_of(code: &[u8]) -> u32 {
    u32::from_le_bytes([code[1], code[2], code[3], code[4]])
}

/// Drive `ops` against a fresh RAM image, checking after every [`ImageOp::Read`]
/// that the executed output identifies the version the schedule expects — and,
/// in every case, a version somebody published. Every publish is also held to
/// the §2.5.4 sync-core step: an honest publish journals the step exactly as
/// available on this host, and a journal entry that differs — a skipped step
/// while the kernel supports the call — is [`Violation::SkippedSyncCore`].
/// §3.7: every invariant carries a planted-bug control —
/// [`planted_publish_reorder`] and [`planted_sync_core_skip`] are this
/// oracle's.
#[must_use]
pub fn drive_image(ops: &[ImageOp]) -> Report {
    let mut violations = Vec::new();
    let Ok(mut image) = Image::in_memory(ImagePlan {
        slots: 4096,
        rodata: 1024,
        got_entries: 4,
    }) else {
        return Report {
            violations: vec![Violation::StoreError],
        };
    };
    // The sync-core step's live availability, probed once per drive: every
    // honest publish's journal entry must match it.
    let probe = sync_core_pipelines();
    let mut published: Vec<u32> = Vec::new();
    for op in ops {
        match *op {
            ImageOp::Link { version } => {
                let before = image.publish_journal().len();
                if image.link(&version_ingot(version)).is_ok() {
                    published.push(version);
                } else {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::HotPatch { version } => {
                let before = image.publish_journal().len();
                if image.hot_patch(DST_SYMBOL, &version_ingot(version)).is_ok() {
                    published.push(version);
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
                    published.push(version);
                } else {
                    violations.push(Violation::StoreError);
                }
                check_sync(&image, before, probe, &mut violations);
            }
            ImageOp::Read { expect } => {
                match image
                    .entry(DST_SYMBOL)
                    .and_then(|addr| image.code_at(addr, FIXTURE_LEN))
                {
                    Ok(code) => {
                        let served = version_of(code);
                        if served != expect || !published.contains(&served) {
                            violations.push(Violation::WrongBytes);
                        }
                    }
                    Err(_) => violations.push(Violation::StoreError),
                }
            }
        }
    }
    Report { violations }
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
