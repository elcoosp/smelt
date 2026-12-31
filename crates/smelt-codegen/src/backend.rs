//! The backend: the `CodegenBackend` rustc loads under `-Zcodegen-backend`
//! (§2.4.1), with the empty-Forge-subset fallback (§2.4.5) and the
//! `metadata_loader()` hook (§2.3.4).
//!
//! §2.4.1 owns the entry and the handle:
//!
//! > "A public `-Zcodegen-backend` dylib (the seam Cranelift/GCC use).
//! >  Entry symbol: `#[no_mangle] pub extern "C" fn
//! >  __rustc_codegen_backend() -> Box<dyn CodegenBackend>`. … the
//! >  plugin reopens the mapping once into a process-global `Arc` outside
//! >  session globals (INV-08). `metadata_loader()` returns the §2.3.4
//! >  bridge — this is the hook that makes the bridge live (W11)."
//!
//! §2.4.5 owns the skeleton's codegen behavior:
//!
//! > "A crate Forge cannot compile → the plugin records the reason and
//! >  `smelt` re-invokes rustc **without** `-Zcodegen-backend` (stock
//! >  LLVM)."
//!
//! Since W58 the coverage boundary is the body (D-04 v6): a mixed crate
//! emits its covered bodies' ingots and records each refused body in the
//! `Tag::MixedEmit` record; the stock LLVM tier compiles the refused
//! bodies (the re-invocation above still runs) and the mixed link binds
//! the covered bodies' calls into them through the GOT.
//!
//! The W11 subset is empty (D-04: it grows by explicit sub-orders), so
//! every crate is declined: `codegen_crate` writes the per-crate record
//! through [`handle::record_fallback`] and aborts the session with a
//! diagnostic naming the fallback — the driver then re-invokes rustc
//! without the plugin flag, exactly W06's stock command (the acceptance
//! pins the output byte-identical).
//!
//! Wiring status of the metadata hook, W08 live: the bridge this backend
//! returns is the §2.3.4 seam over the `SMELT_CAS` mapping. The
//! coordinator commits each dependency's `.rmeta` bytes under
//! [`smelt_cas::metadata_key`] of its output rlib's path before any
//! dependent's session; `get_rlib_metadata`/`get_dylib_metadata` probe
//! that address in the mapping, serve the committed bytes at one memcpy
//! (§2.3.4: "zero disk I/O, at most one memcpy"), record the serve under
//! the plan's `deps` group, and journal it through
//! [`handle::record_metadata_serve`] — the cross-process evidence that
//! the read never touched the disk supply. A pair the mapping does not
//! carry delegates to the stock metadata loader — the sysroot crates'
//! supply, exactly what the stock LLVM backend uses — so the bridge never
//! invents metadata and never stalls on paths the coordinator has not
//! committed (INV-01). The backend's other working CAS edge is the
//! fallback record (§2.4.5), which the driver verifies before honoring
//! any re-invocation.

use std::any::Any;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rustc_codegen_ssa::TargetConfig;
use rustc_codegen_ssa::traits::CodegenBackend;
use rustc_data_structures::owned_slice::{OwnedSlice, slice_owned};
use rustc_data_structures::unord::UnordSet;
use rustc_metadata::creader::{MetadataLoader as RustcMetadataLoader, MetadataLoaderDyn};
use rustc_middle::dep_graph::IncrCompSession;
use rustc_middle::ty::TyCtxt;
use rustc_session::Session;
use rustc_session::{CodegenBackendInit, EarlySession};
use rustc_span::Symbol;
use rustc_span::def_id::LOCAL_CRATE;
use rustc_target::spec::Target as RustcTarget;
use smelt_cas::{Group, IdentityRecord, Key, MappedStore, Store, Tag};

use crate::handle;

/// The backend rustc obtains from `__rustc_codegen_backend`: stateless —
/// every session-scoped thing is constructed per call, and the CAS handle
/// is the process-global reopen (INV-08).
pub struct SmeltBackend;

impl CodegenBackend for SmeltBackend {
    fn name(&self) -> &'static str {
        "smelt"
    }

    fn init(&mut self, sess: &EarlySession) -> (CodegenBackendInit, TargetConfig) {
        // The trait's default `init` answers an EMPTY `rust_target_features`
        // set — which silently drops the target's baseline features (x87,
        // sse, sse2) from every plugin-attempted session: the set feeds
        // `sess.rust_target_features`, the very list the ABI
        // vector-register checks consult, so the first compile that
        // monomorphizes std's SIMD-backed code (the str-pattern search,
        // the serde unit's shape — the W40-era `sse` red) hard-errors
        // before codegen ever runs. The honest answer is the target
        // spec's own enabled feature set: the spec's `features` CSV,
        // `+`-prefixed when enabled (RUSTC_SPECIFIC_FEATURES are handled
        // outside codegen and stay out).
        // The spec's own `features` CSV is empty on this nightly's targets —
        // the baseline lives in the backend's answer (the LLVM backend
        // consults its CPU model, `base_llvm_features`; the cranelift
        // backend carries the per-arch baseline table). This skeleton does
        // the same for the arches it supports, and falls back to the spec
        // CSV's `+` entries for anything else.
        let baseline: &[&str] = match sess.target.arch {
            rustc_target::spec::Arch::X86_64 => &["x87", "sse", "sse2", "fxsr"],
            rustc_target::spec::Arch::AArch64 => &["neon", "fp-armv8"],
            _ => &[],
        };
        let enabled = UnordSet::from_iter(
            baseline
                .iter()
                .copied()
                .map(Symbol::intern)
                .chain(sess.target.features.split(',').filter_map(|item| {
                    let item = item.trim();
                    item.strip_prefix('+').map(Symbol::intern)
                }))
                .collect::<Vec<Symbol>>(),
        );
        (
            CodegenBackendInit::default(),
            TargetConfig {
                rust_target_features: enabled,
                // `true` is the acknowledgment default the trait itself
                // documents: a backend that does not support the float
                // types must say so rather than quietly skipping them.
                // This skeleton supports neither, so the defaults stand.
                has_reliable_f16: true,
                has_reliable_f16_math: true,
                has_reliable_f16b: true,
                has_reliable_f128: true,
                has_reliable_f128_math: true,
            },
        )
    }

    fn target_cpu(&self, sess: &Session) -> String {
        // The same honest CPU the `init` answer names: the `-C target-cpu`
        // the user passed, else the target spec's own CPU.
        sess.opts
            .cg
            .target_cpu
            .clone()
            .unwrap_or_else(|| sess.target.cpu.to_string())
    }

    fn metadata_loader(&self) -> Box<MetadataLoaderDyn> {
        // §2.3.4, W08 live: the bridge serves the coordinator's committed
        // metadata out of the `SMELT_CAS` mapping. The handle gate is the
        // D-03 contract: a plugin spawned without the coordinator's env
        // refuses every getter, never invents bytes.
        match handle::arena_path() {
            Some(arena) => Box::new(CasBridgeAdapter::at(Some(arena))),
            None => Box::new(ClosedBridge {
                reason: "SMELT_CAS is not set; the coordinator names the arena".to_owned(),
            }),
        }
    }

    fn codegen_crate(&self, tcx: TyCtxt<'_>) -> Box<dyn Any> {
        // W50 NOUN A: the point the front-end handed control to the
        // backend — the span that carried the incremental dep-graph load,
        // the parse, the expansion, and the re-typeck the red-green
        // decision drove. The row rides the session clock to the report's
        // timings, so the per-cycle breakdown can split the front-end
        // span from the evidence + save below; the session wall then
        // decomposes exactly: front-end (load incl.) + evidence + save +
        // publish + tail.
        let evidence_started = std::time::Instant::now();
        smelt_cas::session_clock::note_at_session_start("fe_attempt");
        let crate_name = tcx.crate_name(LOCAL_CRATE).to_string();
        // §2.4.2 (W10b): the compile identity is derived from the live
        // MIR before the fallback aborts the session, and the per-crate
        // record — the sorted key set, no item names (INV-04) — joins the
        // evidence store. A derivation miss is honest: the reason names
        // itself in the fallback diagnostic's shadow, the record is
        // absent, and the crate still falls back (§2.4.5) — never a wrong
        // key. The record is kept: the covered-emit write (W46) keys the
        // full-coverage index against this derivation.
        // W121: one evidence-store open serves the retention's prior reads
        // and every record this attempt writes; the individual env-edge
        // writers remain the fallback when the coordinator named no store
        // or the open failed torn.
        let mut records = handle::SessionStore::open().unwrap_or_else(|_error| None);
        // W121: ONE fused MIR walk derives the identity record, the
        // selection record, and the per-body emit plan — the normalized
        // body stream is hashed once and its def-path spelling computed
        // once (the separate identity/selection/emit walks re-derived each
        // body up to four times).
        let derivation = derive_session_records(tcx, &crate_name, &mut records);
        let fallback_result = match records.as_mut() {
            Some(store) => store.insert_fallback(&crate_name),
            None => handle::record_fallback(&crate_name),
        };
        if let Err(error) = fallback_result {
            tcx.sess
                .dcx()
                .struct_err(format!(
                    "smelt-codegen: the fallback record for `{crate_name}` failed to write: {error}"
                ))
                .emit();
            tcx.sess.dcx().abort_if_errors();
        }
        // §2.4.3/§2.4.4 (W12): the D-04 v1 subset attempts the real emit
        // before the §2.4.5 fallback hands CG to stock rustc. A covered
        // crate's ingots join the evidence store (one `Tag::Ingot` per
        // body under its compile key, one `Tag::IngotIndex` for the set);
        // an unsupported body records its reason through the fallback.
        // The derivation is the LAST query work of the session: everything
        // after this point is evidence-store writes, diagnostics, and the
        // abort — the incremental save (below) forbids further queries.
        // Either way the stock re-invocation follows (§2.4.5) unless the
        // build path consumes the linked ingots as the artifact of record
        // (W46's gate) — the fallback diagnostic names which class fired.
        // W50 NOUN B: the emit runs with the evidence store as the
        // retention carrier — a key the prior emit already carries
        // retains its record (the dirty subgraph alone re-lowers and
        // re-emits), and the per-session counts ride the session clock
        // to the per-cycle breakdown. The store opens ONCE for the
        // derivation; a failed open re-derives everything, never a
        // wrong byte.
        let prior_store = if records.is_some() {
            None
        } else {
            crate::handle::prior_ingot_store().unwrap_or_else(|_error| None)
        };
        let prior: &dyn Fn(smelt_cas::Key) -> Option<Vec<u8>> = match (&records, &prior_store) {
            (Some(store), _) => &|key| store.prior(&key),
            (None, Some(store)) => &|key| store.get(&key).ok().flatten().map(|(_tag, bytes)| bytes),
            (None, None) => &|_| None,
        };
        let emit_result = match &derivation {
            Ok(derived) => crate::forge::crate_emit_derived(tcx, &derived.bodies, prior),
            Err(_) => crate::forge::crate_emit_with(tcx, prior),
        }
        .inspect(|emit| {
            smelt_cas::session_clock::note_count("evidence_retained", emit.retained());
            smelt_cas::session_clock::note_count("evidence_derived", emit.derived());
        });
        let tier = crate::identity::tier_of(tcx);
        // §2.3.5 (W46 NOUN B): the front-end attempt's incremental
        // dep-graph outlives the session. rustc's own end-of-session save
        // (`TyCtxt::finish`, the call `rustc_interface` makes after a
        // completed codegen) writes the dep-graph and the query cache into
        // the session's `-Cincremental` directory — but the §2.4.5 attempt
        // aborts here, before that call, so the graph died with every
        // session and a warm FE attempt re-typecked the whole crate. The
        // save runs now, after the queries and before any diagnostic: the
        // save refuses a session that carries errors, and the warm cycle's
        // next attempt re-opens the graph its predecessor saved, so only
        // the edited body's queries re-execute (the §4.1 red-green order).
        smelt_cas::session_clock::note("fe_evidence", evidence_started);
        save_and_publish_dep_graph(tcx);
        finish_emit(
            tcx,
            &crate_name,
            tier,
            derivation.as_ref().ok().map(|derived| &derived.identity),
            emit_result,
            &mut records,
        );
        tcx.sess.dcx().abort_if_errors();
        unreachable!("abort_if_errors raises a fatal error before codegen continues");
    }

    fn join_codegen(
        &self,
        _ongoing: Box<dyn Any>,
        _sess: &Session,
        _incr_comp_session: Option<&mut rustc_middle::dep_graph::IncrCompSession>,
    ) -> Box<dyn Any> {
        unreachable!("the empty forge subset aborts in codegen_crate (§2.4.5)");
    }

    fn perform_lto(
        &self,
        _pending_lto: Box<dyn Any>,
        _sess: &Session,
        _incr_comp_session: Option<&mut rustc_middle::dep_graph::IncrCompSession>,
        _crate_info: &rustc_codegen_ssa::CrateInfo,
    ) -> rustc_codegen_ssa::CompiledModules {
        unreachable!("the empty forge subset aborts in codegen_crate (§2.4.5)");
    }
}

/// Derive the session's fused derivation (W121) and stage its identity and
/// selection records into the session's one store view, emitting the
/// honest diagnostics on a derivation or record-write miss. Returns the
/// derivation itself for the emit (the `Err` reason is the same miss the
/// emit's fallback names).
fn derive_session_records(
    tcx: TyCtxt<'_>,
    crate_name: &str,
    records: &mut Option<handle::SessionStore>,
) -> Result<crate::selection::CrateDerivation, String> {
    let derivation = crate::selection::crate_derivation(tcx);
    let Ok(derived) = &derivation else {
        if let Err(reason) = &derivation {
            tcx.sess
                .dcx()
                .struct_warn(format!(
                    "smelt-codegen: the compile identity for `{crate_name}` was not derived \
                     (W10b honest miss): {reason}"
                ))
                .emit();
            tcx.sess
                .dcx()
                .struct_warn(format!(
                    "smelt-codegen: the behaviour selection for `{crate_name}` was not \
                     derived (W26 honest miss): {reason}"
                ))
                .emit();
        }
        return derivation;
    };
    let written = match records.as_mut() {
        Some(store) => store.insert_identity(crate_name, &derived.identity),
        None => handle::record_identity(crate_name, &derived.identity),
    };
    if let Err(error) = written {
        tcx.sess
            .dcx()
            .struct_err(format!(
                "smelt-codegen: the identity record for `{crate_name}` failed to write: {error}"
            ))
            .emit();
        tcx.sess.dcx().abort_if_errors();
    }
    let harness = tcx.sess.is_test_crate();
    let written = match records.as_mut() {
        Some(store) => store.insert_selection(crate_name, &derived.selection, harness),
        None => handle::record_selection(crate_name, &derived.selection, harness),
    };
    if let Err(error) = written {
        tcx.sess
            .dcx()
            .struct_err(format!(
                "smelt-codegen: the selection record for `{crate_name}` failed to write: \
                 {error}"
            ))
            .emit();
        tcx.sess.dcx().abort_if_errors();
    }
    derivation
}

/// The emit outcome's evidence writes and diagnostics (§2.4.4/§2.4.5, and
/// the W58 mixed tier): the covered ingots join the evidence store, the
/// full-coverage emit vouches its index against the identity derivation,
/// a mixed emit records the per-body refusals, and the diagnostic names
/// which class fired. Every record write is an error-and-abort — a
/// failed evidence write never leaves a silently partial store.
fn finish_emit(
    tcx: TyCtxt<'_>,
    crate_name: &str,
    tier: smelt_cas::Tier,
    identity_record: Option<&IdentityRecord>,
    emit_result: Result<crate::forge::CrateEmit, String>,
    records: &mut Option<handle::SessionStore>,
) {
    match emit_result {
        Ok(emit) => {
            stage_emit_records(tcx, crate_name, identity_record, &emit, records);
            let count = emit.ingots().ingots().len();
            if emit.is_fully_covered() {
                tcx.sess
                    .dcx()
                    .struct_err(format!(
                        "smelt-codegen: forge emitted {count} ingots for `{crate_name}` at \
                         the {tier:?} tier (§2.4.4); the stock rlib remains the artifact of \
                         record unless the build path consumes the linked ingots (W46's \
                         gate), so the crate falls back (§2.4.5)"
                    ))
                    .emit();
            } else if emit.is_mixed() {
                let refused = emit.refused().len();
                tcx.sess
                    .dcx()
                    .struct_err(format!(
                        "smelt-codegen: forge emitted {count} ingots for `{crate_name}` at \
                         the {tier:?} tier and refused {refused} bodies to the LLVM tier \
                         (§5 W58 mixed backend): the covered ingots link through the image \
                         and the refused symbols stay the stock CG session's, so the crate \
                         still falls back (§2.4.5) for those bodies"
                    ))
                    .emit();
            } else {
                let reason = emit
                    .refused()
                    .first()
                    .map_or("no body was inside the subset", |body| body.reason.as_str());
                tcx.sess
                    .dcx()
                    .struct_err(format!(
                        "smelt-codegen: `{crate_name}` falls back to stock LLVM (§2.4.5): \
                         {reason}"
                    ))
                    .emit();
            }
        }
        Err(reason) => {
            tcx.sess
                .dcx()
                .struct_err(format!(
                    "smelt-codegen: `{crate_name}` falls back to stock LLVM (§2.4.5): \
                     {reason}"
                ))
                .emit();
        }
    }
    if let Some(store) = records.as_mut()
        && let Err(error) = store.commit()
    {
        tcx.sess
            .dcx()
            .struct_err(format!(
                "smelt-codegen: the evidence records for `{crate_name}` failed to write: \
                 {error}"
            ))
            .emit();
        tcx.sess.dcx().abort_if_errors();
    }
}

/// Stage one covered/mixed emit's evidence records (W121): the ingot set,
/// its index and emit counter, then the covered-emit or mixed-emit record
/// — all into the session's single store view (or the per-record env edge
/// when no store was named). Any write failure aborts the session.
fn stage_emit_records(
    tcx: TyCtxt<'_>,
    crate_name: &str,
    identity_record: Option<&IdentityRecord>,
    emit: &crate::forge::CrateEmit,
    records: &mut Option<handle::SessionStore>,
) {
    if !emit.ingots().ingots().is_empty() {
        let written = match records.as_mut() {
            Some(store) => store.insert_ingots(crate_name, emit.ingots()),
            None => handle::record_ingots(crate_name, emit.ingots()),
        };
        if let Err(error) = written {
            tcx.sess
                .dcx()
                .struct_err(format!(
                    "smelt-codegen: the ingot records for `{crate_name}` failed to write: {error}"
                ))
                .emit();
            tcx.sess.dcx().abort_if_errors();
        }
    }
    // §5 W46's coverage telemetry: the full-coverage emit is vouched
    // against THIS attempt's identity derivation, so the build path's
    // gate can tell this attempt's index from a stale one.
    if emit.is_fully_covered() {
        if let Some(record) = identity_record {
            let written = match records.as_mut() {
                Some(store) => store.insert_covered_emit(crate_name, record),
                None => handle::record_covered_emit(crate_name, record),
            };
            if let Err(error) = written {
                tcx.sess
                    .dcx()
                    .struct_err(format!(
                        "smelt-codegen: the covered-emit record for `{crate_name}` failed to \
                         write: {error}"
                    ))
                    .emit();
                tcx.sess.dcx().abort_if_errors();
            }
        }
    } else if emit.is_mixed() {
        let written = match records.as_mut() {
            Some(store) => mixed_emit_record(identity_record, emit)
                .and_then(|record| store.insert_mixed_emit(crate_name, &record)),
            None => record_mixed_emit(crate_name, identity_record, emit),
        };
        if let Err(error) = written {
            tcx.sess
                .dcx()
                .struct_err(format!(
                    "smelt-codegen: the mixed-emit record for `{crate_name}` failed to write: \
                     {error}"
                ))
                .emit();
            tcx.sess.dcx().abort_if_errors();
        }
    }
}

/// Write the W58 mixed-emit telemetry: the identity derivation's content
/// key (the same key the covered-emit record carries, so the driver's
/// mixed gate vouches a partial index against the live derivation) plus
/// the refused bodies in symbol order. A missing identity derivation
/// records zero bytes — a key no live derivation can equal, so the gate
/// never vouches a partial index whose derivation missed (honest miss,
/// never a wrong key).
fn record_mixed_emit(
    crate_name: &str,
    identity_record: Option<&IdentityRecord>,
    emit: &crate::forge::CrateEmit,
) -> Result<(), String> {
    let record = mixed_emit_record(identity_record, emit)?;
    handle::record_mixed_emit(crate_name, &record)
}

/// Build the mixed-emit record from the derivation and the emit.
fn mixed_emit_record(
    identity_record: Option<&IdentityRecord>,
    emit: &crate::forge::CrateEmit,
) -> Result<smelt_cas::MixedEmitRecord, String> {
    let identity = match identity_record {
        Some(record) => {
            let encoded = record
                .encode()
                .map_err(|error| format!("the identity record failed to encode: {error}"))?;
            *Key::of(&encoded).as_bytes()
        }
        None => [0_u8; 32],
    };
    let refused = emit
        .refused()
        .iter()
        .map(|body| smelt_cas::RefusedBody {
            symbol: body.symbol,
            reason: body.reason.clone(),
        })
        .collect();
    let covered = u32::try_from(emit.ingots().ingots().len())
        .map_err(|_| "the covered-body count does not fit the mixed-emit record".to_owned())?;
    Ok(smelt_cas::MixedEmitRecord::new(identity, covered, refused))
}

/// The W46 NOUN B save: the attempt's dep-graph and query cache outlive
/// the session (`tcx.finish()`, the end-of-session call the §2.4.5 abort
/// skips), and the session directory publishes (`-working`→`-final`, the
/// rename a successor's `find_source_directory` requires — an unpublished
/// save is invisible). A failed rename degrades honestly: the graph is
/// absent, the next attempt re-typecks, nothing serves stale bytes.
fn save_and_publish_dep_graph(tcx: TyCtxt<'_>) {
    // W50 NOUN A: the save's own wall — `tcx.finish()` encodes the
    // dep-graph and the query cache the successor's load decodes, so the
    // row is the encode half of the load+save pair the W47 campaign
    // measured at ~28 µs/body.
    let save_started = std::time::Instant::now();
    tcx.finish();
    smelt_cas::session_clock::note("incr_save", save_started);
    if let Some(session) = tcx.incr_comp_session {
        let publish_started = std::time::Instant::now();
        finalize_incremental_session(session);
        smelt_cas::session_clock::note("incr_publish", publish_started);
    }
}

/// Publish the attempt's incremental session directory: the
/// `-working` → `-final` rename a completed session performs and an
/// aborted one skips (§5 W46 NOUN B). The successor's dep-graph load
/// reads `-final` directories alone, so without the rename the saved
/// graph — dep-graph and query cache both — never serves a warm cycle.
/// The rename is the whole Linux-side contract of
/// `rustc_incremental::persist::fs::finalize_session_directory` (the
/// session-directory lock rides the inode; the timestamp alphabet names
/// the suffix `-working` exactly once).
fn finalize_incremental_session(session: &IncrCompSession) {
    let working: &Path = &session.new_session_directory;
    let Some(name) = working.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    if !name.ends_with("-working") {
        return;
    }
    let Some(parent) = working.parent() else {
        return;
    };
    // The exact rule `finalize_session_directory` applies: keep the
    // `s-{timestamp}-{random}-` prefix (the trailing dash included) and
    // replace the `working` marker — the successor's session-directory
    // shape check counts three dashes.
    let truncated = &name[..name.len() - "working".len()];
    debug_assert!(truncated.ends_with('-'), "{truncated:?}");
    let finalized = parent.join(format!("{truncated}final"));
    if let Err(error) = fs::rename(working, &finalized) {
        eprintln!(
            "smelt-codegen: the incremental session directory failed to publish              ({} -> {}): {error}",
            working.display(),
            finalized.display()
        );
    }
}

/// The §2.3.4 bridge the backend's `metadata_loader()` returns: the real
/// `rustc_metadata::MetadataLoader` trait over the `SMELT_CAS` mapping,
/// with every CAS serve recorded under the plan's `deps` group and
/// journaled through the plugin's evidence store. A path the mapping does
/// not carry delegates to the stock metadata loader — the sysroot supply
/// the stock LLVM backend uses — so a plugin-loaded session reads
/// uncommitted metadata exactly as W06's path does.
///
/// The arena is opened per serve, not held: the coordinator commits
/// between jobs, and a snapshot taken at session start would lie about
/// records that land after the session began. The open is the §2.3.6
/// advised path (`MAP_POPULATE` + `MADV_WILLNEED`), bounded by the tip
/// parse, and the store drops before the getter returns — nothing
/// session-scoped outlives the serve (INV-08).
pub struct CasBridgeAdapter {
    arena: Option<PathBuf>,
    reads: Mutex<smelt_cas::ReadList>,
    stock: rustc_codegen_ssa::back::metadata::DefaultMetadataLoader,
}

impl CasBridgeAdapter {
    /// A bridge over `arena`'s committed metadata; `None` names no
    /// mapping, and every getter then answers from the stock supply.
    #[must_use]
    pub fn at(arena: Option<&Path>) -> Self {
        Self {
            arena: arena.map(Path::to_path_buf),
            reads: Mutex::new(smelt_cas::ReadList::new()),
            stock: rustc_codegen_ssa::back::metadata::DefaultMetadataLoader,
        }
    }

    /// The read-list this bridge recorded so far (the `deps` group).
    #[must_use]
    pub fn read_list(&self) -> smelt_cas::ReadList {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn serve(&self, target: &RustcTarget, path: &Path, dylib: bool) -> Result<OwnedSlice, String> {
        if let Some(bytes) = self.serve_from_arena(path) {
            return Ok(slice_owned(bytes.clone(), |owner| &owner[..]));
        }
        // W08's honest boundary: the stock supply answers for every path
        // the coordinator has not committed — the sysroot crates, exactly
        // the supply the stock LLVM backend uses (§2.3.4). The stock getter
        // follows the caller's flavor: a dylib candidate (the §3.1
        // proc-macro host dylib W34 passes as `--extern`, and the sysroot
        // `proc_macro` dylib beside it) is an ELF whose `.rustc` section
        // the stock dylib getter reads — routing it through the rlib
        // getter parses an ar archive and refuses a valid dylib
        // ("Unsupported archive identifier").
        if dylib {
            self.stock.get_dylib_metadata(target, path)
        } else {
            self.stock.get_rlib_metadata(target, path)
        }
    }

    /// Probe the `SMELT_CAS` mapping for the metadata the coordinator
    /// committed for `path`. A hit records the read under the `deps`
    /// group, journals the serve, and returns the committed bytes (the
    /// caller's one memcpy, §2.3.4); a miss or an unreadable mapping
    /// returns `None` and the stock supply answers instead.
    ///
    /// An `.rmeta` spelling names the same crate as its rlib sibling: the
    /// two-phase scheduler's FE attempts (W14) bind the dependency's
    /// standalone `.rmeta` — rustc stats the extern path before any
    /// metadata loader runs, and at the FE gate only that file exists —
    /// while the §2.3.4 address stays the one the coordinator commits
    /// under, derived from the rlib path. Both spellings therefore probe
    /// and journal through the same address.
    fn serve_from_arena(&self, path: &Path) -> Option<Vec<u8>> {
        let arena = self.arena.as_deref()?;
        let probe = smelt_cas::metadata_key(&canonical_rlib(path));
        // Fresh open per serve (INV-08: nothing session-scoped outlives
        // the call); the coordinator may have committed between jobs.
        let store = MappedStore::open(arena).ok()?;
        let (tag, bytes) = store.get(&probe).ok().flatten()?;
        let (kind, _) = Tag::unpack(tag)?;
        if kind != Tag::Metadata {
            // A wrong-tag record at the metadata address is corruption,
            // not absence: refuse the serve, never serve wrong bytes
            // (§3.6 invariant 5).
            return None;
        }
        let key = Key::of(&bytes);
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Group::Deps, key);
        // The journal is evidence, not correctness: the serve has already
        // happened from committed bytes, and a store failure cannot take
        // the bytes back. The journal names the crate's §2.3.4 address —
        // the rlib spelling — so one serve per dependency, either spelling.
        // The coordinator names the store through `SMELT_FALLBACKS`; a
        // bridge serving from an explicit arena without one (the in-crate
        // test edge) journals beside that arena — the same derivation
        // `pool.rs` applies when it names the env.
        let journal = handle::fallbacks_path().cloned().or_else(|| {
            self.arena
                .as_deref()
                .and_then(|arena| arena.parent().map(|parent| parent.join("fallbacks.cas")))
        });
        if let Some(journal) = journal
            && let Ok(mut records) = handle::open_or_create(&journal)
        {
            let _ = handle::record_metadata_serve_at(&mut records, &canonical_rlib(path), key);
        }
        Some(bytes)
    }
}

/// The `.rmeta` spelling a W14 FE attempt binds resolves to its rlib
/// sibling — the path the plan's §2.3.4 address is derived from. Every
/// other path returns unchanged.
fn canonical_rlib(path: &Path) -> PathBuf {
    if path
        .extension()
        .is_some_and(|extension| extension == "rmeta")
    {
        path.with_extension("rlib")
    } else {
        path.to_path_buf()
    }
}

impl RustcMetadataLoader for CasBridgeAdapter {
    fn get_rlib_metadata(&self, target: &RustcTarget, path: &Path) -> Result<OwnedSlice, String> {
        self.serve(target, path, false)
    }

    fn get_dylib_metadata(&self, target: &RustcTarget, path: &Path) -> Result<OwnedSlice, String> {
        self.serve(target, path, true)
    }
}

/// The bridge without a handle: every getter refuses with the reason, so
/// a mis-spawned plugin never invents bytes (§3.6 invariant 1).
struct ClosedBridge {
    reason: String,
}

impl RustcMetadataLoader for ClosedBridge {
    fn get_rlib_metadata(&self, _target: &RustcTarget, _path: &Path) -> Result<OwnedSlice, String> {
        Err(self.reason.clone())
    }

    fn get_dylib_metadata(
        &self,
        _target: &RustcTarget,
        _path: &Path,
    ) -> Result<OwnedSlice, String> {
        Err(self.reason.clone())
    }
}

/// The rustc-side entry rustc dlopens: `-Zcodegen-backend=<this dylib>`
/// resolves the symbol once per process and drives the returned backend
/// for every session it hosts (§2.4.1).
#[unsafe(no_mangle)]
pub extern "C" fn __rustc_codegen_backend() -> Box<dyn CodegenBackend> {
    Box::new(SmeltBackend)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use rustc_metadata::creader::MetadataLoader as RustcMetadataLoader;
    use smelt_cas::{FileStore, Group, MappedStore, Store, Tag};

    use super::{CasBridgeAdapter, ClosedBridge};

    /// The `rust\0\0\0` magic every `.rmeta`/`.rlib` metadata section opens
    /// with; the decode the front-end performs (floor #1) starts here.
    const RMETA_MAGIC: [u8; 4] = *b"rust";

    /// The probe proc-macro source the dylib-flavor test compiles: one
    /// identity attribute macro, so the compile needs nothing beyond the
    /// sysroot's `proc_macro` crate (the same zero-dep shape the W34
    /// fixture takes).
    const PROBE_LIB: &str = "\
use proc_macro::TokenStream;

#[proc_macro_attribute]
pub fn identity(_attr: TokenStream, item: TokenStream) -> TokenStream {
    item
}
";

    /// The pinned rustc the probe compiles with: the sibling of the driving
    /// cargo, falling back to `PATH` — the workspace pins the toolchain in
    /// `rust-toolchain.toml`, so both resolve to the same build.
    fn pinned_rustc() -> PathBuf {
        let candidate = std::env::var("CARGO")
            .ok()
            .map(|cargo| Path::new(&cargo).with_file_name("rustc").clone());
        candidate
            .filter(|rustc| rustc.is_file())
            .unwrap_or_else(|| PathBuf::from("rustc"))
    }

    /// A committed arena with `bytes` under the metadata record address of
    /// `rlib` — the coordinator's W08 ingest edge, verbatim.
    fn arena_with_metadata(name: &str, rlib: &Path, bytes: &[u8]) -> PathBuf {
        // One directory per arena: the serve journal lives beside the arena,
        // so a shared temp dir would make every test and process write the
        // same `fallbacks.cas`.
        let dir = std::env::temp_dir().join(format!(
            "smelt-codegen-w08-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("the arena directory creates");
        let arena = dir.join("arena.cas");
        let _ = std::fs::remove_file(&arena);
        let mut store = MappedStore::create(&arena).expect("the arena creates");
        store
            .insert(
                smelt_cas::metadata_key(rlib),
                Tag::Metadata.pack(false),
                bytes,
            )
            .expect("the metadata record commits");
        store.commit().expect("the generation flips");
        arena
    }

    /// Re-commit `bytes` under the same address: the coordinator's
    /// re-ingest after a rebuilt dependency (the §2.2.1 replacement that a
    /// non-content-addressed tag admits).
    fn recommit_metadata(arena: &Path, rlib: &Path, bytes: &[u8]) {
        let mut store = MappedStore::open(arena).expect("the arena reopens");
        store
            .insert(
                smelt_cas::metadata_key(rlib),
                Tag::Metadata.pack(false),
                bytes,
            )
            .expect("the metadata record commits");
        store.commit().expect("the generation flips");
    }

    fn metadata_bytes(seed: u8) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&RMETA_MAGIC);
        bytes.extend_from_slice(format!("version tables the front-end decodes {seed}").as_bytes());
        bytes
    }

    #[test]
    fn the_entry_symbol_returns_the_backend() {
        // The dylib's contract: the symbol exists and returns the trait
        // object, which names itself for the diagnostics the driver reads.
        let backend = super::__rustc_codegen_backend();
        assert_eq!(backend.name(), "smelt", "the backend names itself");
    }

    #[test]
    fn the_bridge_without_a_handle_refuses_every_getter() {
        let bridge = ClosedBridge {
            reason: "SMELT_CAS is not set".to_owned(),
        };
        let Err(error) = bridge.get_rlib_metadata(&host_target(), &PathBuf::from("liba.rlib"))
        else {
            panic!("a closed bridge refuses");
        };
        assert!(error.contains("SMELT_CAS"), "the reason is named: {error}");
        let Err(error) = bridge.get_dylib_metadata(&host_target(), &PathBuf::from("liba.rlib"))
        else {
            panic!("the dylib getter refuses too");
        };
        assert!(error.contains("SMELT_CAS"), "the reason is named: {error}");
    }

    #[test]
    fn the_bridge_serves_committed_metadata_at_one_memcpy() {
        let rlib = PathBuf::from("target/smelt/out/libliba.rlib");
        let bytes = metadata_bytes(1);
        let arena = arena_with_metadata("serve", &rlib, &bytes);

        let bridge = CasBridgeAdapter::at(Some(&arena));
        let served = bridge
            .get_rlib_metadata(&host_target(), &rlib)
            .expect("a committed record serves");
        assert_eq!(&served[..4], &RMETA_MAGIC, "the bytes round-trip verbatim");
        assert_eq!(
            bridge.read_list().group(Group::Deps),
            &[smelt_cas::Key::of(&bytes)],
            "every serve is recorded under the deps group"
        );
        let dylib = bridge
            .get_dylib_metadata(&host_target(), &rlib)
            .expect("the same record serves through the dylib getter");
        assert_eq!(&dylib[..], &bytes[..], "one record, both getters");
        assert_eq!(
            bridge.read_list().group(Group::Deps),
            &[smelt_cas::Key::of(&bytes)],
            "a repeated read folds: one record key, listed once"
        );
        let _ = std::fs::remove_file(&arena);
    }

    /// The W14 spelling: an FE attempt binds the dependency's standalone
    /// `.rmeta` (its rlib is still in codegen). The bridge resolves the
    /// spelling to the crate's §2.3.4 address — the rlib sibling — serves
    /// the committed bytes, and journals the serve under the rlib path so
    /// the W08 instrumentation stays one-entry-per-dependency.
    #[test]
    fn an_rmeta_spelling_serves_through_the_rlib_address() {
        let rlib = PathBuf::from("target/smelt/out/libliba.rlib");
        let rmeta = rlib.with_extension("rmeta");
        let bytes = metadata_bytes(7);
        let arena = arena_with_metadata("rmeta-spelling", &rlib, &bytes);

        let bridge = CasBridgeAdapter::at(Some(&arena));
        let served = bridge
            .get_rlib_metadata(&host_target(), &rmeta)
            .expect("the rmeta spelling serves");
        assert_eq!(&served[..4], &RMETA_MAGIC, "the committed bytes serve");
        assert_eq!(
            bridge.read_list().group(Group::Deps),
            &[smelt_cas::Key::of(&bytes)],
            "the serve is recorded under the deps group"
        );
        // The journal names the rlib spelling, one entry per dependency.
        let store = FileStore::open(&journal_for(&arena)).expect("the journal store opens");
        let (_, journaled) = store
            .get(&smelt_cas::metadata_serve_key(&rlib))
            .expect("the journal probes")
            .expect("the serve is journaled under the rlib spelling");
        assert_eq!(journaled.len(), 32, "the journal carries the served key");
        let _ = std::fs::remove_file(&arena);
        let _ = std::fs::remove_file(journal_for(&arena));
    }

    /// The evidence store beside `arena` — the same derivation the
    /// coordinator's spawn env uses, so the journal probe here matches the
    /// real run's.
    fn journal_for(arena: &Path) -> PathBuf {
        arena.parent().map_or_else(
            || PathBuf::from("fallbacks.cas"),
            |parent| parent.join("fallbacks.cas"),
        )
    }

    #[test]
    fn an_uncommitted_path_delegates_to_the_stock_supply() {
        let rlib = PathBuf::from("target/smelt/out/libliba.rlib");
        let arena = arena_with_metadata("delegate", &rlib, &metadata_bytes(2));

        let bridge = CasBridgeAdapter::at(Some(&arena));
        // A path the coordinator never committed: the stock loader answers,
        // and refuses a file that does not exist — naming the path.
        let Err(error) = bridge.get_rlib_metadata(&host_target(), &PathBuf::from("nope.rlib"))
        else {
            panic!("an uncommitted pair cannot be served from the arena");
        };
        assert!(error.contains("nope.rlib"), "the path is named: {error}");
        assert!(
            bridge.read_list().group(Group::Deps).is_empty(),
            "a delegated lookup records no CAS read"
        );
        // A bridge with no mapping named serves nothing from CAS either.
        let bare = CasBridgeAdapter::at(None);
        let Err(error) = bare.get_rlib_metadata(&host_target(), &PathBuf::from("nope.rlib")) else {
            panic!("a mapping-less bridge delegates");
        };
        assert!(error.contains("nope.rlib"), "the path is named: {error}");
        let _ = std::fs::remove_file(&arena);
    }

    /// The W08 control (INV-02): a stale serve cannot take the no-op path.
    /// The bridge serves exactly the committed bytes and records their
    /// content key — so when the coordinator re-commits fresh bytes under
    /// the same address, the recorded reads of the stale serve mismatch the
    /// fresh commit and [`smelt_cas::explain`] reports the `deps` group
    /// changed. A unit whose reads say `A` while the arena carries `B`
    /// rebuilds; it is never answered as clean.
    #[test]
    fn a_stale_serve_cannot_take_the_no_op_path() {
        let rlib = PathBuf::from("target/smelt/out/libliba.rlib");
        let stale = metadata_bytes(3);
        let fresh = metadata_bytes(4);
        let arena = arena_with_metadata("stale", &rlib, &stale);

        let stale_session = CasBridgeAdapter::at(Some(&arena));
        let served_stale = stale_session
            .get_rlib_metadata(&host_target(), &rlib)
            .expect("the stale record serves");
        assert_eq!(&served_stale[..], &stale[..], "the committed bytes serve");
        let stale_reads = stale_session.read_list();

        recommit_metadata(&arena, &rlib, &fresh);
        // A second session: the fresh open sees the re-committed record.
        let fresh_session = CasBridgeAdapter::at(Some(&arena));
        let served_fresh = fresh_session
            .get_rlib_metadata(&host_target(), &rlib)
            .expect("the fresh record serves");
        assert_eq!(
            &served_fresh[..],
            &fresh[..],
            "the re-committed bytes serve"
        );
        let fresh_reads = fresh_session.read_list();

        let report = smelt_cas::explain(&stale_reads, &fresh_reads);
        match report.group(Group::Deps) {
            smelt_cas::GroupDiff::Changed { added, removed } => {
                assert_eq!(added, &[smelt_cas::Key::of(&fresh)], "the fresh key added");
                assert_eq!(
                    removed,
                    &[smelt_cas::Key::of(&stale)],
                    "the stale key removed"
                );
            }
            smelt_cas::GroupDiff::Unchanged => {
                panic!("a stale serve must mismatch the fresh commit (INV-02)")
            }
        }
        assert!(
            !report.is_clean(),
            "the stale serve's reads cannot pass as a no-op"
        );
        let _ = std::fs::remove_file(&arena);
    }

    /// The W34 regression pin (§3.1): the proc-macro host dylib a consumer
    /// session binds via `--extern` is a **dylib-flavored** metadata serve,
    /// and the bridge's stock fallback must follow the caller's flavor. The
    /// stock *rlib* getter parses an ar archive and refuses the ELF —
    /// "failed to parse rlib …: Unsupported archive identifier", exactly the
    /// `E0786` the W34 acceptance (`crates/smelt-driver/tests/
    /// m7_proc_macro.rs`) hit on the consumer's compile. A real host dylib
    /// compiled by the pinned rustc serves through the dylib getter; the
    /// flavor control pins the two getters as distinct supplies.
    #[test]
    fn a_dylib_flavored_serve_reads_the_stock_elf_metadata() {
        let dir = std::env::temp_dir().join(format!(
            "smelt-codegen-w34-dylib-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("the probe dir creates");
        let source = dir.join("lib.rs");
        std::fs::write(&source, PROBE_LIB).expect("the probe source writes");

        let rustc = pinned_rustc();
        let so = dir.join(format!("{}dylibprobe.so", std::env::consts::DLL_PREFIX));
        let status = std::process::Command::new(&rustc)
            .args([
                "--edition=2021",
                "--crate-name",
                "dylibprobe",
                "--crate-type",
                "proc-macro",
                "--emit=link",
                "-o",
            ])
            .arg(&so)
            .args(["--extern", "proc_macro"])
            .arg(&source)
            .status()
            .expect("the pinned rustc spawns");
        assert!(status.success(), "the probe dylib compiles: {so:?}");

        // No arena named: every serve answers from the stock supply, the
        // fallback path the real plugin-loaded session rides for the host
        // dylib (the coordinator commits no metadata record for it).
        let bare = CasBridgeAdapter::at(None);
        let served = bare
            .get_dylib_metadata(&host_target(), &so)
            .expect("the host dylib serves through the stock dylib getter");
        assert_eq!(
            &served[..4],
            &RMETA_MAGIC,
            "the ELF's .rustc section serves, magic intact"
        );

        // Flavor control: the same path is not an ar archive, so the rlib
        // getter must refuse it — the fallback follows the flavor.
        let Err(error) = bare.get_rlib_metadata(&host_target(), &so) else {
            panic!("an .so is not an ar archive; the rlib getter refuses it");
        };
        assert!(
            error.contains("dylibprobe.so"),
            "the path is named: {error}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The host target, resolved through the plan-pinned toolchain's
    /// builtin table — the same resolution `build_target_config` performs.
    fn host_target() -> rustc_target::spec::Target {
        rustc_target::spec::Target::search(
            &rustc_target::spec::TargetTuple::from_tuple(rustc_session::config::host_tuple()),
            Path::new("/"),
            true,
        )
        .expect("the host triple is a builtin target")
        .0
    }
}
