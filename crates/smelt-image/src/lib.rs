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
//! W20 opens the reload edge of the coordinator's §1.4 hot-reload loop
//! (`tests/m3_reload.rs`, the decision core; the loop's acceptance rides
//! the `smelt` crate's `tests/m3_run_hot.rs`): [`reload_crate_ingots`]
//! re-probes a crate's replaced `Tag::IngotIndex` derivation after the
//! driver re-ran the edited units and partitions the re-emitted set —
//! unbound symbols link (§2.5.6), changed compile keys hot-patch through
//! their symbol's existing GOT entry (§2.5.4's one release store), and
//! unchanged records whose bodies call a moved callee re-publish against
//! the new slots (the §2.5.3 x86-64 dialect's direct `CALL rel32` sites
//! resolve at patch time) — every record fetched and vouched before any
//! mutation (INV-01).
//!
//! W21 opens the image's §2.5.5 relayout follow-through and the D-08
//! host edge (`tests/m3_relayout.rs`): a hot patch that outgrows the
//! slots region relocates the live set — the reload detects the moved
//! slots and re-publishes their direct-call callers in the same cycle —
//! and [`unwind`] is the D-08 registration: the Linux leg composes the
//! image's `.eh_frame` FDE chains and registers them with the host
//! unwinder (`__register_frame`; `_Unwind_Find_FDE` is the observable
//! control), the macOS leg composes the Apple compact unwind v1
//! `__unwind_info` section over the same ranges (`unwind_info_section`,
//! the bytes the macOS unwinder's own reader walks, round-tripped by
//! `parse_unwind_info_section` and resolved through
//! `resolve_unwind_info`), and `register_image_unwind` is the
//! publish-side hand-off that vouches each chain against the frame it
//! names (INV-01) and registers both legs before the GOT release store
//! — so a backtrace through a patched frame resolves on either platform
//! (`tests/m3_unwind_info.rs`, the bench `benches/unwind_info.rs`, the
//! demo `examples/unwind_info_demo.rs`).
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
//!
//! W22 opens the release artifact's execution edge (`tests/` ride the
//! `smelt` crate's W22 acceptance): [`link_release`] turns the §2.5.6
//! release image the cold export wrote — the compact-layout artifact the
//! `smelt build --release` lifecycle leaves behind — back into executing
//! code. The artifact's bytes are the only code source: the body is
//! parsed record by record, vouched for by the compile key each header
//! carries (INV-01), and linked in the deterministic callee-first order
//! the artifact's own call graph induces (Kahn's algorithm over the
//! code-control relocation targets, ties by compile key — INV-03), every
//! link ending in the §2.5.4 release store.

pub mod link;
pub mod release;
pub mod reload;
pub mod unwind;

pub use link::{
    CrateLink, IngotBinding, LinkError, MixedLink, bind_stock_panic, decode_crate_link, dev_image,
    dev_image_for, encode_crate_link, host_isa, link_crate_ingots, link_crate_ingots_mixed,
    link_crate_ingots_mixed_ride, link_crate_ingots_ride, register_crate_unwind,
    register_ingot_unwind,
};
pub use release::{ReleaseLink, link_release};
pub use reload::{
    CrateReload, LinkedKeys, ReloadFailureKind, ReloadOutcome, reload_crate_ingots,
    reload_crate_ingots_outcome,
};
pub use smelt_cas::Isa;
