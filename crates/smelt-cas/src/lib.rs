//! `smelt-cas` is the single storage primitive for SMELT-CORE.
//!
//! One mapping holds the two-slot head, immutable segments, the chunk tier,
//! and every record the rest of the engine stores. Lookup of a committed key
//! is a memory probe: interpolation over the segment index, then bisection.
//! A commit flips the inactive head slot only after the segment digest and
//! `CRC32C` are in place, so a torn write is ignored and never served.
//! Around the store, the crate carries the plan's other stable seams: the
//! global jobserver caps every worker's front-end threads at `P_core_count`
//! (§2.1), the two-phase FE/CG scheduler gates a crate's front-end on its
//! dependencies' metadata — never their codegen — so codegen overlaps the
//! next front-end (§2.3.6), the Cargo graph ingestion builds the unit DAG
//! (`package × profile × target`) by parsing `Cargo.lock` and the workspace
//! manifests by content, never running cargo (§1.4 build step 2, §2.1),
//! `smelt du`'s private-byte accounting counts
//! shared clones once, the remote CAS verifies a signed statement before
//! a byte is fetched and stores its cold tier zstd-compressed (§2.2.5),
//! `smelt watch`'s speculate-on-save restarts the edited crate's speculative
//! front-end per save and hands a build its already-done front-end
//! (§1.4 2b–3), and the §4.2 launch-gate bounds harness checks every §4.1
//! budget against its measurement. `smelt test`'s execution lifecycle is a
//! seam too: the fork-server executor core serves one process per attempt,
//! retries hangs within budget, and records verdicts keyed by the (test,
//! entered `CodeId`s, outside-reads) tuple under `Tag::TestResult` (§1.4
//! steps 3–4). The front-end's source questions are a seam as well: the
//! §2.3.3 `FileLoader` VFS answers `file_exists/read_file/read_binary_file`
//! from the store arena under the plan's `source` read group, never from
//! disk on the hot path ([`CasFileLoader`]). The backend's metadata getters
//! are a seam too: the §2.3.4 `MetadataLoader` bridge serves a dependency's
//! `.rmeta` bytes from the store arena — zero disk I/O, at most one memcpy —
//! while stating floor #1 honestly: the front-end still decodes them
//! ([`CasMetadataLoader`]). The §2.3.5 `-Cincremental` session is a seam as
//! well: the dep-graph image lives in the arena — RAM, not disk — serves
//! warm while its recorded input keys stay committed, and reads as absent
//! the moment an input retires ([`CasIncrSession`]). The durable file backend's arena can also
//! live in one §1.3 `MAP_SHARED` mapping with the §2.3.6 open-path advice
//! ([`MappedStore`]), byte-identical to the RAM and file arenas. The §3.1
//! proc-macro sandbox owes the store a keying contract: every read the
//! sandbox recorded folds into the expansion's result key, a manifest-
//! reading macro is keyed checkout-local, and a macro Forge cannot build
//! falls back through the §2.4.5 record ([`drive_sandbox`]). The §3.2
//! build-script run owes the same kind of contract: the files and env
//! values the script declares are keyed into the run's rerun decision, its
//! outputs are cached by content, and the `OUT_DIR` digest joins the key of
//! the crate that reads it ([`drive_rerun`], [`join_out_dir`]). The §3.3
//! native `cc` compilation owes the same kind of contract: the object a
//! compile produces is a content-addressed record in the same store, the
//! cache decision keys by compiler, flags, and source content, an ingot's
//! linker stage pulls a committed object record, and the restore ladder
//! copies — never hardlinks — a mutable native object across a filesystem
//! boundary ([`drive_native`], [`native_key`]). The §2.4.3 Forge `-O0`
//! emitter is the codegen seam those contracts feed: the Forge SSA IR is 32-byte
//! instructions with `u32` handles, the `-O0` pipeline runs verify → linear-scan
//! regalloc → direct encoding into an ingot — no assembler, no textual
//! round-trip — and cross-function calls reserve the §2.5.3 GOT-trampoline span
//! under one relocation naming the callee, so the §2.5 image links a forged
//! ingot unchanged ([`emit`], [`drive_forge`]). The §2.4.3 `-O2` half is the
//! same SSA through the full pass pipeline in the plan's order — inline,
//! mem2reg, CSE/GVN, LICM, BCE — each a real transform the oracle holds to
//! its contract, with the §3.7 plants proving a reordered, truncated, or
//! impure pipeline is caught ([`drive_pipeline`]). The §2.5.4 publish
//! ordering carries the sync-core step too: every publish — link and
//! hot-patch alike — issues `membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE)`
//! between the icache clean and the GOT release store, journals the issue
//! per publish, and a skipped step under an available kernel is caught
//! ([`sync_core_pipelines`], [`planted_sync_core_skip`]). The release path
//! carries the §2.5.6 incremental export too: `clonefile(prev)` — the
//! §2.2.4 ladder's zero-copy clone rung — plus `pwrite` changed pages
//! reproduces the cold image byte-for-byte, verified before it is served,
//! with the §3.7 planted page-skip caught ([`incremental_export`],
//! [`planted_incremental_page_skip`]).

#![deny(clippy::pedantic)]

mod bounds;
mod chunk;
mod cold;
mod content_key;
mod crc;
mod du;
mod engine;
mod error;
mod fallback;
mod filemap;
mod forge;
mod format;
mod gc;
mod identity;
mod image;
mod incremental;
mod index;
mod ingest;
mod ingot;
mod jobserver;
mod lease;
mod macos;
#[cfg(unix)]
mod mapped;
mod memory;
mod metadata;
mod model;
mod native;
mod passes;
mod release;
mod remote;
mod rerun;
mod restore;
mod runner;
mod sandbox;
mod sched;
mod segment;
mod selection;
pub mod session_clock;
mod sim;
mod speculate;
pub mod stats;
mod testsel;
mod verify;
mod vfs;
mod watch;
mod why;

pub use bounds::{
    BLAZE_TOLERANCE_PCT, BoundsReport, BoundsViolation, LaunchGateReport, LaunchGateVerdict,
    Measurement, Metric, RunnerClass, bounds_fixture, bounds_key, drive_bounds, drive_launch_gate,
    planted_dev_green, planted_over_budget,
};
pub use chunk::{CHUNK_AVG, CHUNK_MAX, CHUNK_MIN, Chunk, cut};
pub use cold::{
    COLD_HEADER_LEN, COLD_LEVEL, COLD_MAGIC, COLD_WIRE_VERSION, ColdHeader, cold_compress,
    cold_decompress,
};
pub use content_key::{
    COMPILE_KEY_LABEL, CompileId, Panic, Producer, Target, Tier, compile_key, ingot_record_key,
};
pub use crc::{CrcPath, crc32c, crc32c_hardware_enabled, crc32c_parts};
pub use du::{Usage, usage};
pub use engine::Store;
pub use error::Error;
pub use fallback::{
    Backend, FallbackRecord, FallbackReport, FallbackViolation, drive_fallback, fallback_key,
    fallback_schedule, planted_stock_ingot, planted_unrecorded, plugin_fallback_count_key,
    plugin_fallback_key,
};
pub use filemap::FileStore;
pub use forge::{
    Body, CALLED_SYMBOL, ForgeReport, ForgeViolation, INST_BYTES, Inst, MAX_ARGS, NO_VALUE, Op,
    OverwritePlant, PANIC_EXTERN_PATH, REGISTERS, SYMBOL_LABEL, drive_forge, drive_forge_lever,
    emit, forge_schedule, panic_extern_symbol, planted_dangling_handle, planted_double_assign,
    planted_read_before_def, planted_register_overwrite, regalloc, verify,
};
pub use format::{
    ARENA_OFF, COLD_BIT, EXEC_BIT, FORMAT_VERSION, HEAD_BYTES, IndexEntry, Key, NAMESPACE,
    SLOT_LEN, SLOT0_OFF, SLOT1_OFF, SegFooter, SegHeader, Tag, exec_bit, pack_place, place_is_cold,
    place_mark_cold, unpack_place,
};
pub use gc::{
    CollectOp, Collection, GC_BASE_BYTES, GC_FANOUT, GC_TIERS, GcPolicy, Retired, Roots, collect,
    drive_collect, gc_schedule, planted_root_omission, reachable, reap, tiered_merge,
    watermark_collecting,
};
pub use identity::{IDENTITY_LABEL, IdentityRecord, crate_identity_key};
pub use image::{
    Binding, EntryHandle, GOT_ENTRY_BYTES, Image, ImageLayout, ImageOp, ImagePlan, Isa,
    MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,
    MEMBARRIER_CMD_REGISTER_PRIVATE_EXPEDITED_SYNC_CORE, TEXT_BASE, drive_image, drive_image_in,
    drive_relayout, hot_patch_schedule, planted_publish_reorder, planted_relayout_stale_publish,
    planted_sync_core_skip, relayout_schedule, sync_core_pipelines,
};
pub use incremental::{
    CasIncrSession, IncrReport, IncrViolation, SessionRecord, drive_incremental, incr_key,
    incremental_schedule, planted_session_lost, planted_stale_session,
};
pub use index::lookup;
pub use ingest::{
    DepKind, DepSpec, Edition, FeatureDep, Graph, LockDependency, LockPackage, Lockfile, Manifest,
    Profile, TargetKind, TargetSpec, UNIT_KEY_LABEL, Unit, cfg_matches, resolve_lock,
};
pub use ingot::{
    COVERED_EMIT_LABEL, CrateIngotIndex, INGOT_INDEX_LABEL, Ingot, IngotBuilder, IngotHeader,
    MIXED_EMIT_COUNT_LABEL, MIXED_EMIT_LABEL, MixedEmitRecord, RefusedBody, Reloc, RelocKind,
    VERSION, aarch64, covered_emit_key, crate_ingot_index_key, crate_ingot_write_count_key,
    mixed_emit_count_key, mixed_emit_key, x86_64,
};
pub use jobserver::{
    Grant, JobOp, JobReport, JobViolation, Jobserver, drive_jobs, jobserver_schedule,
    planted_uncapped,
};
pub use lease::{Lease, LeaseScan, scan, unify};
#[cfg(target_os = "macos")]
pub use macos::run_signing;
pub use macos::{
    AliasFault, AliasPlan, DEV_ENTITLEMENTS_PLIST, LaunchFault, SignState, SignVerdict,
    SigningPlan, SpawnOutcome, VM_FLAGS_ANYWHERE, VM_INHERIT_SHARE, VM_PROT_EXECUTE, VM_PROT_READ,
    VM_PROT_WRITE, audit_alias, drive_launch, planted_copy_alias, planted_skipped_codesign,
    round_page,
};
#[cfg(unix)]
pub use mapped::MappedStore;
pub use memory::MemoryStore;
pub use metadata::{
    CasMetadataLoader, MetadataLoader, metadata_key, metadata_serve_count_key, metadata_serve_key,
};
pub use model::ReferenceModel;
pub use native::{
    NativeOp, NativeRecord, NativeReport, NativeViolation, drive_native, native_key,
    native_schedule, planted_hardlinked_restore, planted_missing_link_input, planted_stale_object,
};
pub use passes::{
    CALLED_SYMBOL as PASS_CALLED_SYMBOL, Pass, PassViolation, PipelineReport, bce, cse,
    drive_pipeline, drive_pipeline_lever, fold_consts, inline, licm, mem2reg, pipeline_schedule,
    planted_impure_hoist, planted_impure_merge, planted_skipped_pass, planted_wrong_order,
};
pub use release::{
    ColdExport, IncrementalLink, Link, Release, ReleaseHeader, export_cold, incremental_export,
    ingots_of, planted_incremental_page_skip,
};
pub use remote::{
    EXPIRY_NONE, Hit, MachineScan, RangeRead, Recompute, RemoteOp, RemoteReport, RemoteServer,
    RemoteShard, RemoteViolation, ServerId, ShardBuilder, SigningKey, Statement, VerifiedStatement,
    VerifyKey, drive_remote, open_statement, open_statement_at, planted_remote_recompute,
    planted_remote_signature, remote_forge_schedule, remote_schedule,
};
pub use rerun::{
    RerunOp, RerunReport, RerunViolation, drive_rerun, join_out_dir, planted_stale_reuse,
    planted_unjoined_out_dir, rerun_key, rerun_schedule,
};
pub use restore::{Method, restore_record};
pub use runner::{
    Attempt, ExecReport, ExecViolation, Outcome, RESULT_KEY_LABEL, Record, TestSpec, Verdict,
    drive_exec, exec_schedule, planted_process_reuse, planted_verdict_drift, result_key,
};
pub use sandbox::{
    SandboxOp, SandboxReport, SandboxViolation, drive_sandbox, planted_cross_checkout,
    planted_missed_read, planted_unrecorded_fallback, sandbox_key, sandbox_schedule,
};
pub use sched::{
    Class, Phase, Run, SchedReport, SchedViolation, dag_schedule, drive_sched, node,
    planted_partial_visible, planted_wrong_edge,
};
pub use segment::parse_structure;
pub use selection::{
    HARNESS_SELECTION_LABEL, HARNESS_SESSION_LABEL, SelectionRecord, TEST_LABEL,
    harness_selection_key, harness_session_key, selection_key, test_key,
};
pub use sim::{Report, Violation, drive, planted_slot_crc, slot_crc_schedule};

pub use speculate::{
    SPECULATE_STEPS, SpecOp, SpecReport, SpecSession, SpecViolation, SpeculationRecord,
    drive_speculate, planted_rebuild, planted_stale_serve, speculate_debounce_schedule,
    speculate_schedule, speculation_head_decode, speculation_head_encode, speculation_head_key,
    speculation_key,
};
pub use testsel::{CodeId, Postings, Select, select};
pub use verify::{
    RepairReport, VerifyFinding, VerifyKind, VerifyReport, repair_store, verify_store,
};
pub use vfs::{CasFileLoader, FileLoader};
pub use watch::{
    Certificate, EV_ADD, EV_CLEAR, EV_ENABLE, EV_ERROR, EVFILT_VNODE, KqueueDecision,
    KqueueRegistration, NOTE_DELETE, NOTE_RENAME, NOTE_WRITE, O_EVTONLY, SweepFile, SweepReport,
    SweepVerdict, SweepViolation, Watcher, decode_kevent, drive_sweep, no_op, planted_sweep_miss,
    sweep_schedule,
};
pub use why::{Group, GroupDiff, ReadList, Why, WhyReport, explain};
