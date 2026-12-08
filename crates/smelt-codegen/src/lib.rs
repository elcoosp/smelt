//! `smelt-codegen` — the one backend of SMELT-CORE (`docs/ARCHITECTURE.md`
//! §2.4):
//!
//! > "`smelt-codegen` — public plugin: MIR→content-key, Forge SSA
//! >  -O0/-O2"
//!
//! §5 order W11 lands the crate's skeleton — the seam the rest of the row
//! hangs on:
//!
//! * **Plugin entry (§2.4.1).** `__rustc_codegen_backend` is the entry
//!   symbol Cranelift and GCC use: rustc dlopens this dylib under
//!   `-Zcodegen-backend=<path>` and calls it once per session to obtain
//!   the backend. This skeleton's Forge subset is empty (D-04: "the
//!   subset grows by explicit sub-orders, never silently"), so the
//!   backend's [`codegen_crate`](backend::SmeltBackend) records the
//!   per-crate fallback reason and aborts the session — §2.4.5's
//!   automatic per-crate transition to stock LLVM, with the record as the
//!   proof the re-invocation is explained (INV-01).
//! * **CAS handle (D-03).** The coordinator sets `SMELT_CAS=<arena path>`
//!   in the worker env; the plugin reopens it outside the session
//!   globals (INV-08: "the plugin's CAS handle is a process-global `Arc`
//!   outside session globals"). [`handle`] owns that contract.
//! * **`metadata_loader()` hook (§2.3.4).** The backend returns the
//!   CAS-backed bridge from `metadata_loader()` — the same hook that
//!   makes the bridge live when the coordinator commits `.rmeta` records
//!   (W08). At the skeleton stage the bridge serves from the reopened
//!   handle's committed records; nothing registers yet, so every getter
//!   honestly reports the pair unknown.
//!
//! The fallback record is the cas core's format ([`FallbackRecord`]) under
//! [`plugin_fallback_key`]: one record per crate the backend declines, in
//! the records store the coordinator names via `SMELT_FALLBACKS`. The
//! driver consults the same key before honoring a re-invocation — a
//! failed plugin session with no record is never silently served.
//!
//! [`FallbackRecord`]: smelt_cas::FallbackRecord
//! [`plugin_fallback_key`]: smelt_cas::plugin_fallback_key

#![feature(rustc_private)]

// The load-bearing `extern crate` block: the sysroot ships the rustc
// private crates as dynamic libraries, and this dylib's link must resolve
// them (see `crates/smelt-driver/src/main.rs` for the full note).
extern crate rustc_codegen_ssa;
extern crate rustc_data_structures;
extern crate rustc_driver as rustc_driver_impl;
extern crate rustc_metadata;
extern crate rustc_middle;
extern crate rustc_session;
extern crate rustc_span;
extern crate rustc_target;

pub mod backend;
pub mod handle;
