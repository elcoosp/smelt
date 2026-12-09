//! `smelt-image` — the peregrine image runtime crate (§5 W16).
//!
//! W16 owns the crate edge of §2.5: the real image process turns CAS
//! ingot records into executing code. The cas `Image` core (§2.5.1–§2.5.4)
//! links and publishes; this crate owns the *real* path the plan assigns
//! to the `smelt-image` deliverable:
//!
//! > "**W16 · `smelt-image` crate: Linux dual-map + real ingot load +
//! >  GOT execution · L · deps: W12.**
//! >  Deliverables: new crate `crates/smelt-image`; 2 GiB reservation per
//! >  §2.5.1; memfd dual-map; zero-copy link of real CAS ingots
//! >  (`cast_ref`, reloc stream, rodata/GOT append); execute a fixture
//! >  function through the GOT.
//! >  Acceptance: `cargo test -p smelt-image --test m3_link_real` —
//! >  10,000 synthetic-but-real-format ingots link and execute; CORPUS-2's
//! >  liba entry runs via GOT trampoline.
//! >  Control: skip a reloc ⇒ execution mismatch detector.
//! >  Budget: link ≤1.2 ms serial / 10k fns (recorded)."
//!
//! The seam lives in [`link`]: it probes the store's `Tag::IngotIndex`
//! record the W12 emit left behind, fetches every indexed `Tag::Ingot`
//! record, vouches each record's key against the key it is stored under
//! (INV-01), casts the §2.5.6 layout in place (no deserialize), and links
//! each ingot into a caller-owned [`Image`] — the §2.5.6 zero-copy link
//! ending in the §2.5.4 GOT release store.
//!
//! W17 attaches the publish-ordering contract to this real path
//! (`tests/m3_publish.rs`): the hot patch re-publishes a bound symbol's
//! entry through one §2.5.4 release store while reader threads execute
//! through the GOT with no lock, the image's publish journal pins the
//! write → icache clean → sync-core membarrier → store order on every
//! publish, the `AArch64` trampoline words the real link writes are checked
//! against the §2.5.3 composition, and the planted publishing bugs
//! (`WrongBytes` for the store-before-icache reorder, `SkippedSyncCore`
//! for the skipped membarrier, `StaleBinding` for the relayout publish
//! skip) are caught by the soundness oracle beside it.
//!
//! W19 opens the link's §2.5.3 patching dialect (`tests/m3_x86_64.rs`):
//! [`dev_image_for`] links the same §2.5.6 record stream with the image's
//! relocations composed for x86-64 — direct calls patch the plan's
//! `CALL rel32` form, rodata pointers patch the `MOV r64,[RIP+disp32]`
//! form, and the kinds §2.5.3 gives no x86-64 encoder for are refused at
//! link time — with the linked fixtures executing through the §2.5.4 GOT
//! release store on the Linux x86-64 lane (§6).
//!
//! W18 opens the §2.5.2 macOS leg (`tests/m3_macos.rs`, the macos-14
//! lane): the same `Image::dual_mapped`-backed reservation now backs
//! macOS with the real `mach_vm_remap` RW alias of the RX view — the cas
//! `macos` module's audited alias plan ([`smelt_cas::AliasPlan`]: same
//! physical pages, no per-thread APRR toggle, no stop-the-world) — with
//! the `sys_icache_invalidate` clean inside every publish, the §2.5.2
//! signing steps ([`smelt_cas::SigningPlan`] + `run_signing`: ad-hoc
//! `codesign -s - --entitlements dev.plist --force <image>`, verified by
//! `codesign -dv`), and the honest AMFI-degradation reporting (R3, never a
//! silent fallback to copy-exec). The alias plan's contract and the
//! planted controls (the copy-on-write alias, the skipped codesign) are
//! driven on every host by `crates/smelt-cas/tests/m3_macos_plan.rs`
//! (§3.7); the lane fixture hot-patches a running fixture's function with
//! no stall and signs a written dev image.

pub mod link;

pub use link::{CrateLink, IngotBinding, LinkError, dev_image, dev_image_for, link_crate_ingots};
pub use smelt_cas::Isa;
