# SMELT-CORE v2.0 — Architecture & Execution Blueprint

**Status:** Canonical implementation blueprint, supersedes v1.0 · **Baseline audit:** commit `eb5ebbf` (2026-12-07, 269 commits) · **Scope:** a speed-of-light Rust build & run engine · **Toolchain:** pinned nightly (`rust-toolchain.toml`, `rustc-dev` + `llvm-tools-preview`), zero rustc source patches · **Targets:** Apple Silicon (arm64) + Linux arm64/x86-64.

This document is self-contained: every byte layout, syscall, instruction encoding, and invariant is stated exactly enough to implement and test. Numbers are labeled **measured**, **derived**, or **target**. Section numbering from v1.0 is preserved (`§1`–`§4`); execution machinery is new (`§0`, `§5`–`§8`, appendices). Where v1.0 was silent and the code has already decided, the code's choice is canonized and cited; where neither decided, a Decision (`§7`) fixes the default.

---

## §0 Agent operating protocol (binding)

You are implementing this plan, one work order per session. These rules override any instinct to polish, simulate, or re-scope.

**Terms.**
- **ROW** = a milestone row of §4.2 (M0–M6). **ORDER** = a sized work order of §5 (W00–W31). Orders are the unit of work; rows are the unit of reconciliation; §-subsections are mechanism references, never milestones.
- **DELIVERABLE NOUN** = each concrete artifact an order names (crate, command, mechanism, record format).
- **REAL** = the noun exercises the actual external interface this plan assigns: the crate is a workspace member; the CLI parses argv and runs; the worker is a spawned process; the plugin is a loaded `-Zcodegen-backend` dylib; the trait implemented is rustc's, not a same-named local mirror; the syscall is issued.
- **CORE** = a sans-IO decision core, oracle, planted-bug control, reference model, bench, or demo. Cores are **gate evidence attached to a real noun, never the noun itself** (exception: orders whose deliverable is literally a DST/reference-model harness, e.g. W03).

**Selection.** Reconcile §5's status table against code and `git log` before picking. Take the **earliest order not DONE** whose dependencies are DONE. Finish it fully before touching any later order. Working a later order, or a §-knob of any order, while an earlier one is incomplete is forbidden — report it as drift instead. Prove not-done with grep/path evidence.

**Placement.** Nouns land in the crate §2 assigns. Never implement crate B's sections inside crate A. Existing cas cores may be wrapped as the decision layer of a new crate with the real I/O edge added (this is the established pattern: `smelt-driver/src/vfs.rs` wraps `smelt_cas::CasFileLoader`).

**Substance floor.** An order may not consist solely of tests/benches/examples/docs/re-exports/constants/capacity-sizing around an already-landed seam. If your diff touches only files the previous session touched, STOP and re-pick.

**Environment honesty.** If the real seam needs an OS/component the sandbox lacks (macOS, `mach_vm_remap`, AMFI), still write the real integration (feature-gated if needed), run what is runnable, add/extend the CI lane that runs the rest (§6), and report the remainder as not-run. Never substitute a simulation and mark the noun done.

**Sizing and splits.** Sizes S/M/L/XL ≈ 2/4/8/15 agent-days. If an order exceeds 1.5× its estimate, STOP and propose a split into sub-orders `W<n>.a/b` (vertical slices, each ending in observable end-to-end behavior); never renumber existing orders.

**Definition of Done (every order).** Real deliverable nouns + failing-test-first TDD + acceptance commands green + planted-bug control where §3 assigns one + bench with budget where §4 assigns one + runnable example + rustdocs citing this plan's section + completion notes appended to the order's status line (merge sha, date, deviations). Update §5 status. Report plan-vs-code drift in the PR body; do not edit this document to match reality except via an explicit drift-fix order.

**STOP conditions.** Plan contradicts itself; a dependency is missing; the acceptance criterion cannot be encoded as a test; an order is blocked by an unresolved Decision. Report, do not improvise.

---

## §1 System overview & end-to-end lifecycle

### §1.1 The irreducible core

SMELT-CORE is **five crates** and nothing else:

```
┌────────────────────────────────────────────────────────────────────────┐
│  smelt (CLI + coordinator)                                              │
│    • Cargo metadata/graph ingestion (never runs cargo builds)          │
│    • kqueue/inotify watcher + generation certificate                    │
│    • global memfd jobserver                                             │
│    • commands: build run test watch why du gc clean wrap replay stats   │
│      verify repair doctor                                                │
└──────┬───────────────────────┬──────────────────────────┬──────────────┘
       │ spawn×N + memfd fd    │                          │
       ▼                       ▼                          ▼
┌──────────────┐   ┌──────────────────────┐   ┌──────────────────────────┐
│ smelt-cas    │◀──│ smelt-driver         │   │ smelt-image              │
│ RAM-resident │   │ persistent worker    │   │ peregrine unified        │
│ content-     │   │ pool (compiler_      │   │ runtime/linker           │
│ addressed    │   │ entrypoint loop),    │   │ in-memory image,         │
│ store        │   │ FileLoader VFS,      │   │ dual-map W^X, hot-patch  │
│ + chunk dedup│   │ MetadataLoader bridge│   │ + release export         │
└──────────────┘   │ -Cincremental RAM,   │   └──────────────────────────┘
                   │ FE/CG DAG scheduler  │              ▲
                   └──────────┬───────────┘              │ reads ingots
                              │ loads -Zcodegen-backend  │
                              ▼                          │
                   ┌──────────────────────┐              │
                   │ smelt-codegen        │──────────────┘
                   │ public plugin:       │  (writes Ingot records to CAS)
                   │ MIR→content-key,     │
                   │ Forge SSA -O0/-O2    │
                   └──────────────────────┘
```

**One backend** (Forge SSA at `-O0` dev / `-O2` release; LLVM fallback = "don't load the plugin," not a maintained tier). **One execution model** (a peregrine in-memory image for run, test, and build). **One storage primitive** (smelt-cas serves code records, the incremental dir, and metadata). **Zero rustc source patches** — four public seams: `rustc_span::source_map::FileLoader`, `rustc_driver::Callbacks`, `-Zcodegen-backend`, `-Cincremental` (the flag moved from `-Z` to `-C` on the pinned nightly; v1.0's `-Zincremental` spelling is stale).

### §1.2 The two physical floors (stated once, referenced everywhere)

1. **`.rmeta` decode floor.** `MetadataLoader` gives zero-I/O metadata bytes from the CAS; the front-end's `CStore` *decodes* them into tables. Decode is inherent to stock rustc and cannot be bypassed publicly. **~0.5–1.5 ms for a small dependency closure.** Dominant warm-edit term.
2. **Warm-edit guarantee scope.** <2 ms holds for the typical edit (small/leaf crate). Pathological std-heavy crates are bounded by floor #1. The fork that would remove the floor was deliberately deleted.

### §1.3 Shared address-space topology

One `memfd_create("smelt-cas", MFD_CLOEXEC)` is `ftruncate`'d to the CAS size and `mmap(MAP_SHARED)`'d into the coordinator and every worker at spawn (fd inheritance / path reopen — no `SCM_RIGHTS` chatter). The CAS index, segments, chunk store, and incremental metadata live in this one mapping. The image reservation (§2.5) is a second per-process mapping. Workers open the mapping read-only; the coordinator is the sole writer of record bytes (commit is the publication point, §2.2.1).

### §1.4 Command lifecycles

**`smelt build` (release/standalone):** (1) read generation cert; if cert==last_answer and no watcher delta → "already built", print path, exit (~0.2 ms). (2) Ingest crate graph: parse `Cargo.lock` + workspace manifests by CONTENT (never run cargo); unit DAG = package × profile × target. (3) Schedule FE/CG (§2.3.6) across the pool; FE of B gates on metadata of A only. (4) smelt-codegen emits Ingot records into CAS (content-keyed). (5) smelt-image LINK: peregrine reads ingots via scatter-gather CAS mappings, lays out a COMPACT image (content-hash order), writes the binary: cold = `pwritev`; incremental = `clonefile(prev)` + pwrite changed pages + rehash changed code-signature pages. (6) CAS commit: seal generation; GC old async.
*Slice reality at baseline:* steps 1–4 exist for workspace lib targets with the stock LLVM backend (`smelt-driver/src/pool.rs`); step 5 lands with W22/W23.

**`smelt run` (dev loop, hot reload):** coordinator spawns/attaches the dev child and the peregrine in-memory image (slotted, dual-mapped RW/RX, JIT-entitled); initial load from CAS ingots (~100 ns/function); child executes RX view; on change: driver re-runs FE for edited crate(s) (`-Cincremental` on RAM), codegen emits ingots for changed functions only, image HOT-PATCHes (append rodata/GOT/slot, patch ADRP/ADD/LDR/BL relocs in RW view, icache invalidate, ONE release store to the GOT entry); the running child sees new code through the GOT. No restart. Cold `run` (no watch): load image, exec, no patch.

**`smelt test`:** compute behaviour identities (CodeId) of all tests from CAS; rerun only tests whose entered-code-identity set intersects the changed set (code→tests postings); unchanged tests report stored verdicts; selected tests build a test image (same peregrine path) and execute via a fork-server (one process per test), parallel, timeouts + retries; result records keyed by (test base key, entered CodeIds, outside-reads).

**`smelt watch`:** register kqueue `EVFILT_VNODE` (macOS) / inotify `IN_CLOSE_WRITE` (Linux) on the hot file set = last build's read-list; on save: generation++, map F→crate C, SPECULATE re-outline/re-parse/re-typeck/MIR-lower the edited item on an idle worker off the command path; newer save cancels in-flight speculation (CAS txn abort).

**`smelt why [crate]`:** read the record's read-list + key; diff against prior build's key group by group (source, deps, env, link, flags); print changed groups and specific input digests. Answers from recorded reads, never guessing. *Landed at baseline* (`crates/smelt/src/why.rs`).

**`smelt du [dir]`:** walk target dirs; per artifact query filesystem private-byte count (APFS clone accounting; Linux stat + reflink extent sharing); report logical vs on-disk and dedup savings; shared clones counted ONCE. *Landed at baseline* (`crates/smelt/src/du.rs`).

**`smelt gc`:** roots = live commands' leases + checkout answers' read-lists (§2.2.6); size-tiered compaction (B=1 MiB, G=4, K=4); merge segments, keep only what roots reach; copy on a lowered thread AFTER the command answers; retired segments unlinked after grace period; watermark high/low for budget.

**`smelt wrap <rustc> <args...>`:** the `RUSTC_WRAPPER` cache mode (W61) — a content-addressed replay of rustc's outputs keyed over `rustc --version`, argv, the crate's `.rs` tree, `--extern` contents and the tracked environment; a hit replays the recorded outputs and stdout/stderr under `target/smelt/wrap-cas` without spawning rustc, a miss passes through and records the outputs.

With `SMELT_WRAP_MAX_BYTES` set the cache keeps a byte budget (W70): after a miss stores its entry, entries are evicted oldest-first by directory mtime until the cache is at or under budget, never the entry just written; an absent, unparsable or zero budget disables eviction. `SMELT_WRAP_DEBUG=1` prints one hit/miss/evict marker per invocation.

**`smelt replay`:** re-run a recorded generation's build from its recorded reads and print a receipt (W63). **`smelt stats [--json]`:** a cumulative usage snapshot of the checkout — the wrap cache's entries and bytes, the records store arena's bytes and record counts, and the latest recorded build report's reused/rebuilt counts; absent artifacts are honest zero rows (W69). **Store integrity:** `smelt_cas::verify_store` walks an arena read-only and reports head, segment, record-CRC, content-address and torn-tail findings instead of stopping at the first one (W71). **Hot-patch atomicity:** a patch that fails during publish restores the previous binding and reloc table, so the running image stays on its old version (W74).

**`smelt verify [--json]`:** walks the records store arena through `smelt_cas::verify_store` and prints every finding (kind + offset) plus a summary; exit 0 when clean or absent, 3 when findings exist (W75). **`smelt doctor [--json]`:** the environment readiness report — pinned toolchain vs the active `rustc`, the `rustc-dev` component, the codegen plugin dylib under `target`, the store path's writability and the wrap cache (W75). **Repair:** `smelt_cas::repair_store` trims a torn tail through the engine's own rollback and resets a CRC-failed head slot to the surviving one, refusing a clean store and reporting (never dropping) damaged records (W77). **Wrap key coverage:** the wrap cache key feeds the `-L` library files' content hashes and the `--cfg`/`--check-cfg` values (W76).

**`smelt repair [--json]`:** runs `smelt_cas::repair_store` over the checkout's arena — trim a torn tail, reset a CRC-failed head slot, report remaining findings; exits 0 when repaired or clean, 3 when findings remain (W80). **`xtask perf`:** the one-command ratchet — runs `scripts/perf-measure.py` then `scripts/perf-ratchet.py` against `perf/baselines.json`, forwarding `--only`/`--strict`, with `--dry-run` (W84). **Watch coalescing:** the watcher collapses saves for one crate inside a debounce window into a single speculation, newest save wins (W83). **D-04 v8:** `Op::Not = 30` (bitwise not on the word) joins the covered core, both encoders and the MIR lowering; bool `!` stays refused honestly (W81).

**`smelt clean [--dry-run] [--json]`:** removes smelt's own artifacts under `target/` — the records store, the wrap cache and the per-crate incremental session directories — and never anything outside `target/`; **`smelt gc --dry-run [--json]`** reports the same numbers gc would reap without reaping (W86). **Constant folding:** `smelt_cas::passes::fold_consts` folds the pure comparison and bitwise ops on known immediates at the -O2 tier, refusing a shift at or past the word width; it sits after `mem2reg` and before `cse` in the pipeline (W88). **Reload outcomes:** a failed reload is reported as an outcome row (kind + reason) and the running image keeps the previous version, so the reload loop continues to the next save (W89).

**`smelt build --timings [FILE]`:** writes a self-contained HTML timing report — one bar per unit and one per phase row, every dynamic string escaped, the plain answer unchanged (W92). **The plugin runs the fold pass:** `run_pass_pipeline` now iterates `Pass::ORDER` (inline, mem2reg, fold_consts, cse, licm, bce) and carries each pass's site count (W91). **`SMELT_TRACE=<path>`:** the build writes its scheduler trace as `smelt.trace.v1` JSON on finish; a write failure prints on stderr and never fails the build (W95). **`xtask gate`:** runs the CI gates locally (fmt, clippy, the allow scan, the single-threaded tests) with `--skip`/`--keep-going`/`--list` (W93). **`scripts/perf-ratchet.py --update-baselines`:** the host-guarded re-baseline path, raising a floor only when a measurement crosses it and saying so (W94).

---

## §2 Crate-by-crate internal architecture

### §2.1 `smelt` — CLI, ingestion, watcher, certificates, jobserver

Parse `Cargo.lock` + workspace `Cargo.toml`s by content; unit graph = package × profile × target; features fold into unit identity. Never invoke `cargo build`. `why`/`du` operate purely on CAS + filesystem.

**Watcher + generation certificate.** macOS kqueue `EVFILT_VNODE` (~µs delivery); Linux inotify `IN_CLOSE_WRITE`. Each event increments an in-RAM generation counter. No-op path: `watcher_generation == last_answer_generation` (one integer compare) + one CAS probe of the certificate; no stat sweep, no Cargo resolution; ~0.2 ms independent of workspace size. History-lost flag (overflow/race) forces one full stat sweep (git racy-clean rule), then resumes.

**Global memfd jobserver.** Shared memfd counting semaphore caps total rustc FE threads across all workers to P-core count: a token is one byte; acquire = read 1 byte (blocks when empty), release = write 1 byte. Workers acquire before entering the front-end, release after FE. N workers × `-Zthreads` never oversubscribes.

**CLI contract (canonized from `crates/smelt/src/cli.rs`, extended here).** Exit codes: `0` success/no-op, `1` compile/build failure, `2` usage error, `3` store corruption detected (never serve wrong bytes, INV-05). `--json` on `du`/`why`/`build` emits one JSON object (schema in `schema/cli.v1.json`, drift-checked like the protocol schema). `du` prints logical bytes, on-disk bytes, savings, shared-clones-once; `why` prints changed groups with input digests; `build` prints generation, unit count, artifact paths, or `already built <path>`.

### §2.2 `smelt-cas` — the one storage primitive

#### §2.2.1 Two-slot head (atomic commit)

```
head: 4160 bytes; two 64-byte slots at offsets 0 and 4096 (a sector apart).
Generation g lives in slot (g % 2).
Slot (64 bytes):
  magic      [u8;4]   0..4    "SMHS"
  format     u32      4..8    = 1
  generation u64      8..16
  seg_id     u64      16..24  first 8 bytes of newest segment digest
  seg_len    u64      24..32
  seg_crc    u32      32..36  CRC32C of that segment
  _pad       [u8;24]  36..60
  slot_crc   u32      60..64  CRC32C of bytes 0..60
```

**Commit = flip.** Writers append a new immutable segment with no lock and no sync; then take `flock` (jittered 100 µs→2 ms), re-read head, append manifest, write the *inactive* slot in place, unlock. Newest whole slot whose segment verifies is the committed generation.

#### §2.2.2 Segment format

```rust
#[repr(C)] struct SegHeader {            // 128 bytes
    magic:[u8;4],         // "SMCS"
    format:u32,           // =1
    namespace:u64,
    count:u32, _pad:u32,
    index_off:u64,
    lowest_key:[u8;32], highest_key:[u8;32],
    _reserved:[u8;32],
}
#[repr(C)] struct IndexEntry {           // 48 bytes, sorted by key
    key:[u8;32],
    place:u64,            // bits0..40=offset>>4; bits40..56=Tag(u16)
    len:u32,
    crc:u32,              // CRC32C(key|tag|payload)
}
#[repr(C)] struct SegFooter {            // 48 bytes
    magic:[u8;4],         // "SMSE"
    count:u32, index_off:u64,
    digest:[u8;32],       // BLAKE3 of every byte before this field
}
```

Payloads 16-aligned. Lookup: ≤3 interpolation steps on `key[0..8]` between `[lowest,highest]`, then bisection. **0 syscalls**; one or two page faults per probed segment.

#### §2.2.3 FastCDC chunk tier

```rust
#[repr(C)] struct ChunkManifest { magic:[u8;4], version:u32, total_len:u64, chunk_count:u32, _pad:u32 } // 24 B
#[repr(C)] struct ChunkRef { digest:[u8;32], offset:u64, len:u32, _pad:u32 }                          // 48 B
```

Whole-file blobs for hot/identical artifacts; content-defined chunks (avg 8 KiB, min 2 KiB, max 64 KiB) for near-duplicates (rlibs across commits, relinked binaries, incremental sessions). Identical chunks stored once.

#### §2.2.4 Restore ladder (CoW)

1. APFS `clonefile` / Linux `FICLONERANGE` (zero-copy; Linux also composes files from chunks by cloning ranges; APFS has no range-clone, near-dups reassemble).
2. Hardlink for immutable Rust outputs only (`.rlib`); never executables/metadata that signing/strip may touch.
3. Byte copy fallback. Executable bit restored from the record at insert time (never inferred from filename); mode bits preserved when resetting the exec bit.

#### §2.2.5 Remote CAS & sampled-recompute verification

Signed statement verified **before** a byte is fetched; index served by range (one ~64 KiB read per lookup in a 1M-key shard). Trust by sampled recompute: a sampled share (default 1%, D-06) of remote hits recomputed locally and compared. Machine-path scan before publish (`PutError::Machine`). Cold tier zstd; edit-loop records raw.
**Statement (D-06, supersedes v1.0 silence):** `Statement = ed25519_sig(server_key, BLAKE3(shard_digest ‖ index_range ‖ expiry_unix ‖ server_id)) ‖ payload`; verification uses `ed25519-dalek` (new workspace dep). The baseline cas core's keyed-BLAKE3 MAC is a same-host integrity check, **not** the remote signature; W28 replaces it at the remote seam.

#### §2.2.6 Leases and GC roots (new; v1.0 left the protocol undefined)

Each live command writes `run/leases/<pid>.lease` = `{ generation, roots: [Key] }` (its answer's read-list) at answer time, removes it at exit; a stale lease (pid dead, verified by `kill(pid,0)`) is reapable. GC roots = union of live leases + checkout answers. Retired segments unlink after a grace period (default 60 s, D-05) so in-flight readers never fault on unmapped bytes. Watermarks: high = budget × 1.0 triggers collection, low = budget × 0.8 stops it.

### §2.3 `smelt-driver` — resident pool, VFS, incremental, scheduler

#### §2.3.1 Isolation: N persistent worker processes

`rustc_span::GLOBALS`/`ty::tls` are scoped-TLS, but process-global hazards (ICE hook, single `dlopen`'d backend, internal rayon pools, static caches) make concurrent `run_compiler` in one process unsafe. **Fix: `Command::spawn` × N once at startup; each worker loops one compile at a time.** On the pinned nightly the driving form is `rustc_driver_impl::compiler_entrypoint(args, callbacks)` (canonized from `worker.rs`; v1.0's `run_compiler(args, &mut callbacks)` names the same seam). A crash in one worker never touches the others. Within a worker, `-Zthreads` uses threads correctly scoped by `create_session_globals_then`.

**Session-recycling invariant (INV-08):** fresh arenas per crate; `GlobalCtxt` and arenas dropped before the next entrypoint call; the plugin's CAS handle is a process-global `Arc<SharedCas>` outside session globals.

**Worker wire contract (canonized from `proto.rs`; v1.0 left it undefined).** Coordinator spawns `smelt-driver worker` with `WorkerEnv { cas_arena_path, incremental_dir }`. Records over the worker's stdin/stdout are length-framed: a decimal length line precedes each byte string, so no argument, path, or digest can bleed across framing. Request = `run(Job)` or `quit`; reply = `ok(Outcome { outputs, read_list })` or `err(diagnostics)`. Paths are UTF-8 (rustc argv is `String`s); keys are 32 raw bytes. The protocol is dependency-free and versioned by a `proto_version` handshake byte; bump it on any framing change.

#### §2.3.2 Crash recovery

Coordinator `waitpid`s workers (closed pipe = death). On abnormal exit: reschedule the unit on another worker (respawn on next job); discard uncommitted session output (CAS commit is atomic, partial work never visible); two-slot head guarantees no torn generation is observed. A fatal compile error is `Outcome::Err` + nonzero exit — same recovery path as a crash (*landed at baseline*, `m2_driver.rs::a_failed_session_is_reported_and_the_pool_recovers`).

#### §2.3.3 Custom `FileLoader` VFS

`rustc_interface::Config.file_loader = Some(Box<CasFileLoader>)`. The driver's loader implements the **rustc** `rustc_span::source_map::FileLoader` trait (`file_exists`/`read_file`/`read_binary_file`) over bytes materialized from the shared CAS mapping; the sans-IO path→key table and read recording live in `smelt_cas::CasFileLoader`. **No source file is read from disk on the hot path** — asserted by test (*landed at baseline*, `m2_driver.rs::the_pool_compiles_both_units_and_the_vfs_never_reads_a_source`). Every served read records the content key under the `source` group (INV-01).

#### §2.3.4 `MetadataLoader` CAS bridge (the honest boundary)

`CodegenBackend::metadata_loader() -> Box<dyn MetadataLoader + Sync>`; `get_rlib_metadata(target, path) -> MetadataRef` returns bytes from the CAS mapping (zero disk I/O, at most one memcpy), recorded under the `deps` group. The front-end still decodes into `CrateMetadata` (~0.5–1.5 ms, floor #1); no public trait removes it.
*Wiring status at baseline:* the driver implements the real `rustc_metadata::MetadataLoader` trait and exercises it in tests, but it goes live only through `Config.make_codegen_backend` — the same hook the `-Zcodegen-backend` dylib feeds — which lands with `smelt-codegen` (W11). Until then the stock LLVM backend supplies its own loader.

#### §2.3.5 Incremental on RAM

rustc's red-green dep-graph lives in a per-session RAM directory, not disk. **Correction to v1.0:** the flag is `-Cincremental=<dir>` on the pinned nightly, and a memfd cannot back the *directory* interface rustc's incremental store writes — the session uses a RAM-backed directory (`IncrementalRamDir`, tmpfs/ramdisk where available, dropped after the session). Source comes from the FileLoader; metadata from the MetadataLoader; session warm (resident process).
**Open issue (tracked as W09):** enabling incremental currently hangs a session; it is gated behind `SMELT_DRIVER_INCREMENTAL` until diagnosed. The hang is a plan-level risk (R2), not a silent deferral.

#### §2.3.6 Two-phase FE/CG DAG scheduler

Each crate = two nodes: FE (front-end→metadata) and CG (codegen→ingots). **Edge A→B gates `B.FE` on `A.FE`, NOT `A.CG`** — `A.CG` overlaps `B.FE`.
- Chase-Lev lock-free deques, one per worker, steal from tail, no global run-queue lock. **D-10: use `crossbeam-deque`** (keeps unsafe out of smelt crates; it is the canonical Chase-Lev implementation).
- P-cores ← FE (typeck latency-critical); E-cores ← CG/link/IO. QoS: macOS `pthread_set_qos_class_self_np(USER_INTERACTIVE)` FE / `UTILITY` CG; Linux `nice`/`SCHED_BATCH`.
- Global jobserver (§2.1) caps total FE threads to P-core count.
- Page-fault storms killed: `madvise(MADV_WILLNEED)` + `MAP_POPULATE` on CAS segments at open; `MADV_HUGEPAGE` on image/arena reservations; pre-touch hot index pages.
*Baseline:* the pool schedules units in dependency order sequentially across workers; the two-phase overlap is W14.

### §2.4 `smelt-codegen` — the one backend

#### §2.4.1 Plugin entry

A public `-Zcodegen-backend` dylib (the seam Cranelift/GCC use). Entry symbol: `#[no_mangle] pub extern "C" fn __rustc_codegen_backend() -> Box<dyn CodegenBackend>`. `codegen_crate(tcx)` receives MIR per monomorphized item. **CAS handle contract (new):** the coordinator sets `SMELT_CAS=<arena path>` in the worker env; the plugin reopens the mapping once into a process-global `Arc<SharedCas>` outside session globals (INV-08). `metadata_loader()` returns the §2.3.4 bridge — this is the hook that makes the bridge live (W11).

#### §2.4.2 MIR normalization & content-hashing

Two identities per item:
- **Compile identity** (keys code records + ICF): normalized MIR body + callee *interfaces* (layout+shape) + consts-by-value + codegen settings. No path, no name spelling, no item order; locals by binding index.
- **Behaviour identity (`CodeId`)** (keys test selection): full type identity + overflow bit + dispatch reach (calls, closures, drop glue, vtables, async poll).

`compile_key = BLAKE3("smelt code 1", compile_id, tier, target, panic_strategy, producer_id)`.
*Baseline:* the hashing algorithm is real and tested in cas, but its input is synthetic IR; deriving it from live `rustc_middle` MIR is W10b.

#### §2.4.3 Forge SSA emitter, two opt levels

- `-O0` (dev): MIR → Forge SSA IR (32-byte insts, u32 handles) → isel → regalloc → direct encoding. **~30–50 µs/function.** No assembler, no textual round-trip.
- `-O2` (release): same SSA, full pass pipeline (inline, mem2reg, CSE/GVN, LICM, BCE). The copy-and-patch tier was deleted (its ~40 µs delta is 2% of budget; front-end dominates).

**MIR subset (D-04: v1 core + W51 v2 checked arithmetic, W53 panic edge, W57 v5 signed div/rem, W123 v9 casts, W125 control-flow joins):** the emitter covers 64-bit-word bodies — up to two word-class arguments, `Operand::Const` scalars, `Add`/`Sub`/`Mul`/`Xor`/`And`/`Or`/`Shl`/`Shr`/`Sar`/`Not` plus the comparison set and the signed `Div`/`Rem` word ops with their zero-divisor and overflow panic edges (W57), the overflow-checked `AddWithOverflow`/`SubWithOverflow`/`MulWithOverflow` tuple and its overflow `Assert` edge (the core's `Op::Check` guard, W51) whose panic edge calls the stock panic body through the GOT (W53), word-width casts (W123), word loads/stores through a pointer, `Return`/`Goto`, `SwitchInt` (one-arm `Bz` and the W125 multi-arm `CmpNe`+`Bz` chain), joins and counted loops through `Op::Phi`/`Op::PhiMove` edge moves (W125), bounds/overflow `Assert`, direct `FnDef` calls with zero to two word arguments and no cleanup unwind edge, and `Unreachable`. Everything else is refused **per body** (since W58) and recorded with its reason: floats, fat pointers, 128-bit scalars, transmutes, indexed places, aggregates, other binary/unary ops, drop glue, cleanup unwind edges, inline asm, tail calls. The subset grows by explicit sub-orders, never silently — the `emit_rvalue` refuse arm names the current D-04 boundary (`crates/smelt-codegen/src/forge.rs`).

#### §2.4.4 Ingot record emission

Emit `IngotHeader + code + Reloc[] + rodata + unwind + stackmap` into CAS (§2.5.6). Determinism (INV-03): no `HashMap` iteration in key or record paths; relocs sorted by `code_off`; sections tiled in fixed order.

#### §2.4.5 Automatic per-crate LLVM fallback — and the W58 mixed tier

A crate Forge cannot compile → the plugin records the reason and `smelt` re-invokes rustc **without** `-Zcodegen-backend` (stock LLVM). Fallback is stock rustc, zero maintenance. Granularity was per-crate (D-04 v1–v5): one unsupported item fell back the whole crate's CG. **W58 supersedes that clause for the mixed tier (D-04 v6):** the coverage boundary is the **body**, not the crate. The emitter lowers every body independently — a covered body emits its ingot and joins the crate's partial `Tag::IngotIndex`, a refused body is recorded per body (symbol + reason) in the `Tag::MixedEmit` record beside the identity derivation's content key, and the stock LLVM tier compiles the refused bodies (the measured §2.4.5 re-invocation, the rlib stays the artifact of record for downstream). The mixed link (`smelt_image::link_crate_ingots_mixed`) binds the covered bodies and reserves every call target the Forge tier did not define as a pending extern GOT entry; the executing process binds those to the LLVM tier's code through `Image::bind_extern`, so a covered Forge body calls an LLVM-compiled body through the GOT — the unified ABI contract, cross-backend calls are just indirect calls. W59 connects that link to the build session: a once-per-cycle `resolve_mixed_units` pass (`crates/smelt-driver/src/sched.rs`) vouches the mixed telemetry (`mixed_vouch`), links the covered ingots into the cycle's shared dev image through `link_crate_ingots_mixed_ride`, and writes `lib<name>.ingot-link` (stored under `Tag::IngotLink`) beside the stock rlib, which stays the primary artifact; any vouch or link failure degrades silently to the stock rlib alone. A fully covered crate keeps the W46 covered-done gate (no stock CG, `Tag::CoveredEmit`), and a fully refused crate keeps the whole-crate fallback (no index, no mixed record). *Baseline:* "fallback fires correctly" as a gate means the automatic transition from plugin attempt to LLVM re-invocation, tested with a planted unsupported item (W12/W15); the mixed tier is pinned by `crates/smelt-codegen/tests/m9_w58_mixed_backend.rs` through the real plugin, driver, mixed link and an executed Forge→LLVM GOT call.

### §2.5 `smelt-image` — peregrine unified runtime/linker

#### §2.5.1 The 2 GiB virtual memory map (dev image, slotted)

One `mmap(PROT_NONE, MAP_ANON|MAP_PRIVATE)` 2 GiB reservation:

| Region | Base offset | Size | RX/RW views | Growth |
| --- | --- | --- | --- | --- |
| `.text` slots | `0x0000_0000` | 1 GiB | RX / RW | fixed slots, 64 B granule |
| `.rodata` bump | `0x4000_0000` | 512 MiB | R / RW | append-only |
| `GOT` | `0x6000_0000` | 64 MiB | R / RW | append-only, 8 B entries |
| `.data`/`.bss` | `0x6400_0000` | 256 MiB | RW | append-only |
| unwind/stackmap | `0x7400_0000` | 64 MiB | R / RW | append-only |

**The three O(1)-edit invariants:** (1) every cross-function/cross-crate reference goes through the GOT (`ADRP+LDR+BR`), never a direct `BL` — a new target appends one GOT entry, callers unchanged; (2) `.rodata` append-only — existing literals never move; (3) `.text` slots fixed — a new monomorphization = new slot + new GOT entry; outgrowing a slot triggers relayout (rare).

#### §2.5.2 Dual-mapped W^X (no execution stall)

**macOS (Apple Silicon):** `mach_vm_remap` a RW alias of the RX view (same physical pages); patcher writes RW while other threads execute RX — no per-thread APRR toggle, no stop-the-world. Dev image ad-hoc signed with `com.apple.security.cs.allow-unsigned-executable-memory`; not hardened-runtime. **Signing steps (new, W18):** write image → `codesign -s - --entitlements dev.plist --force <image>` → verify `codesign -dv`; AMFI refusal is a reported, honest degradation (R3), never a silent fallback to copy-exec.
**Linux:** one memfd, two mmaps — `PROT_READ|PROT_EXEC` and `PROT_READ|PROT_WRITE`, same fd (*core landed in cas at baseline; the crate-owned real path is W16*).

#### §2.5.3 Relocation patching — exact encodings

AArch64 (assert these base words in tests):

```rust
// ADRP Xd: base 0x9000_0000; imm21=((target&~0xFFF)-(pc&~0xFFF))>>12
fn adrp(rd:u32, pc:u64, target:u64)->u32 {
    let imm=(((target&!0xFFF) as i64-(pc&!0xFFF) as i64)>>12) as i32;
    let (lo,hi)=((imm&3) as u32, ((imm>>2) as u32)&0x7FFFF);
    (1<<31)|(lo<<29)|(0b10000<<24)|(hi<<5)|rd
}
fn add(rd:u32, rn:u32, imm12:u32)->u32 { 0x9100_0000|(imm12<<10)|(rn<<5)|rd }
fn ldr(rt:u32, rn:u32, imm12:u32)->u32 { 0xF940_0000|(imm12<<10)|(rn<<5)|rt }
fn bl(pc:u64,t:u64)->u32 { 0x9400_0000|(((t as i64-pc as i64)>>2) as u32 & 0x3FF_FFFF) }
fn b (pc:u64,t:u64)->u32 { 0x1400_0000|(((t as i64-pc as i64)>>2) as u32 & 0x3FF_FFFF) }
fn br(rn:u32)->u32 { 0xD61F_0000|(rn<<5) }
```

GOT load at `pc` for entry `got_addr`: `adrp(x16,pc,got_addr)` + `ldr(x16,x16,(got_addr&0xFFF)/8)` + `br(x16)`. rodata address: `adrp` + `add(rd, rd, target & 0xFFF)`.
x86-64 RIP-relative: `CALL rel32` = `0xE8 || le32(target-(pc+5))`; `MOV r64,[RIP+disp32]` = `REX.W + 0x8B + ModRM(00,reg,101) || le32(target-(pc+7))`.

#### §2.5.4 Publish ordering (correctness core)

Write code via RW view → `sys_icache_invalidate` (macOS) / `__builtin___clear_cache` (Linux) over the range → **one release store** of the GOT entry (`atomic_store_explicit(got,new,memory_order_release)`); consumers load-acquire. New code is reached only through the GOT, so the release store is the single publication point (INV-09); no reader sees a half-patched function. Linux additionally `membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,...)` to sync other cores' pipelines.
**Patch budget:** 3–10 u32 stores (~10 ns) + icache over ≤64 B (~0.5–1 µs) + one release store ≈ **~1 µs**, no execution stall.

#### §2.5.5 Slot overflow relayout

Function outgrows its slot → peregrine relocates it to a fresh slot, updates its GOT entry, re-publishes. Rare; never on the common 1-line path. Beyond relayout's reach → full peregrine release link.

#### §2.5.6 Ingot record + zero-copy link

```rust
#[repr(C)] struct IngotHeader {           // 128 bytes
    magic:[u8;4],          // "INGT"
    version:u32,
    key:[u8;32],           // BLAKE3 compile-identity
    symbol:u64,            // stable symbol id (ICF/dedup)
    code_len:u32, reloc_count:u32, rodata_len:u32, unwind_len:u32, stackmap_len:u32,
    flags:u32,             // tier|pic|panic
    code_off:u32, reloc_off:u32, rodata_off:u32, unwind_off:u32, stackmap_off:u32,
    align_log2:u32,
    _reserved:[u8;32],
}
#[repr(C)] struct Reloc {                 // 16 bytes, sorted by code_off
    code_off:u32,
    kind:u8,               // AdrpAdd|AdrpLdrGot|Bl|B|LdrLit|RipRel|RodataPtr
    _pad:[u8;3],
    target:u64,            // symbol id | rodata offset | addend
}
```

All `bytemuck::Pod+Zeroable`; cast with `bytemuck::cast_ref` after a one-time layout assert — **no deserialize**.
**Link (dev):** probe CAS index → `cast_ref::<IngotHeader>` → memcpy code into RW slot → stream sorted `Reloc[]` patching per §2.5.3 → append rodata → append GOT entry → register unwind. ~300 B memcpy (~10 ns) + ~8 relocs (~8 ns) + cast (~2 ns) ≈ **~120 ns/function** → 10,000 functions ≈ **1.2 ms serial, ~0.1 ms on 14 cores** (<5 ms). Dev-image code pages are a private COW copy of the CAS; hot-patch never mutates shared bytes.
**Unwind format (D-08, new):** Linux emits `.eh_frame`/`.eh_frame_hdr` and registers via `__register_frame`; macOS emits `__unwind_info` (compact unwind) for the image's registered ranges. Stackmaps use the §2.5.1 region; registration is part of publish, before the GOT release store.
**Release export:** compact layout (content-hash order), `pwritev` cold (one kernel pass) or `clonefile(prev)` + pwrite changed pages + rehash only changed code-signature pages (~µs/page, ad-hoc SHA-256/page). Incremental link **~1–3 ms**; full link only cold or layout-changing. Deterministic content UUID: `LC_UUID`/build-id = first 16 bytes of `BLAKE3("smelt image 1", sorted ingot keys, layout params)` (D-09).

---

## §3 Failure modes, edge cases & correctness invariants

§3.1 proc-macros (sandbox: Wasmtime pure-Rust, micro-VM for C-linking; every read recorded into the result key; manifest-reading macro ⇒ checkout-local key; unbuildable macro ⇒ stock rustc). §3.2 `build.rs` (sandboxed; `rerun-if-changed`/`rerun-if-env-changed` keyed; `OUT_DIR` contents join the reader's key). §3.3 `cc`-crate native objects (content-addressed in the same CAS; keyed by compiler+flags+source; cross-filesystem restores copy). §3.4 worker crashes (§2.3.2). §3.5 slot overflows (§2.5.5).

### §3.6 Correctness invariants — the registry

| ID | Invariant | Enforcement | Planted-bug control |
| --- | --- | --- | --- |
| INV-01 | Store is a map key→bytes; a value is valid by its key *or* its read-list; a key missing an input is a bug | `ReferenceModel` oracle; read-list recording in VFS/metadata | drop one read from a key ⇒ oracle `WRONG_BYTES` |
| INV-02 | Incremental build == build-from-nothing, byte-identical, under under- and over-invalidation | `refinement.rs` across backends | skip a dep edge ⇒ refinement mismatch |
| INV-03 | Determinism: build twice ⇒ same bytes; cross-host identical | byte-identity tests; sorted relocs; no HashMap iteration | shuffle reloc order ⇒ identity failure |
| INV-04 | Edit invariance: comment/whitespace/rename/move/reformat compile *nothing*; a behaviour edit changes exactly the reaching roots | normalized compile identity; edit fixtures | hash raw source instead of normalized MIR ⇒ spurious rebuild |
| INV-05 | Crash safety: torn slot/segment reported, never served; recovery returns committed values or absence, never wrong bytes | two-slot CRC + segment digest; DST fault injection | skip slot CRC ⇒ oracle must report `WRONG_BYTES` (validated: 0 honest / 91 caught) |
| INV-06 | Floor honesty: warm edit = O(edited body typeck + metadata decode), not O(workspace); <2 ms typical, bounded pathological | bounds harness on CORPUS-RG (§4.3) | — (measurement, not mutation) |
| INV-07 | Reality: every deliverable noun exercises its real external interface; cores are evidence only | §0 protocol; acceptance tests invoke the real seam | — (process invariant) |
| INV-08 | Session recycling: fresh arenas per crate; GlobalCtxt dropped before next session; CAS handle outside session globals | worker loop structure; two-session test | reuse arenas ⇒ leak/ICE detector |
| INV-09 | Publish ordering: code write → icache → single GOT release store; consumers acquire | hot-patch DST; `StaleBinding` violation | skip icache or store out of order ⇒ oracle catches |
| INV-10 | Lease safety: GC never collects a key a live lease reaches; grace period before unlink | lease protocol tests | drop a lease root ⇒ use-after-collect detector |
| INV-11 | Remote trust: statement verified before fetch; sampled recompute catches a lying server | remote DST | flip a sampled byte ⇒ recompute mismatch |
| INV-12 | Budget honesty: every recorded number carries commit, runner class, corpus, command; targets labeled | bounds harness; §4.3 | — (measurement) |

### §3.7 Deterministic simulation testing (DST) with planted-bug controls

Every concurrent/durable component (two-slot commit, GC, hot-patch publish, DAG scheduler) is a sans-IO core driven by a deterministic simulator with fault injection (torn writes, dropped segments, bit-rot, crashes, adversarial schedules). Every invariant carries a planted-bug control beside it; if a mutation survives, the test lacks teeth and is fixed before the feature lands. **Cores built this way are gate evidence for the real noun they guard (INV-07), not substitutes for it.**

---

## §4 Speed-of-light performance table & roadmap index

### §4.1 Consolidated performance table

| Metric | cargo | forge | blaze | **SMELT-CORE** | Basis |
| --- | --- | --- | --- | --- | --- |
| No-op rebuild | 103 ms | 34 ms | 2–3 ms | **~0.2 ms** *(derived)* | watcher-gen compare + 1 CAS probe |
| Warm 1-line edit | 550 ms | 250 ms | 56 ms (ripgrep) | **~1.75 ms typical** *(derived)*; ~3.9 ms pessimistic | floor #1 dominates; codegen+publish ~50 µs |
| Image hot-patch | — | — | — | **~1 µs** *(derived)* | §2.5.4 |
| 10,000-fn link | — | — | — | **~1.2 ms serial / ~0.1 ms parallel** *(derived)* | ~120 ns/fn zero-copy |
| 50-crate cascade | — | — | — | **~5–8 ms** *(derived)* | 50×1.5 ms FE / 14 cores, CG overlapped |
| 300-crate cold | baseline | 4.13 s (synbench) | — | **≥2× forge** *(target)* | fork-free workers + parallel FE + zero `.rlib` I/O |
| Disk, 6 worktrees | 198.6 MB | 138.3 MB | — | **20.2 MB = 9.9× cargo / 6.8× forge** *(measured, prototype)* | chunk CAS; incremental dedups 13.6× |
| Warm-edit critical path | — | — | — | **~50 µs** *(derived)* | plugin key + Forge `-O0` emit + publish |

**Warm-edit breakdown (500 kLOC workspace, small edited crate):** watcher 100 µs · session re-entry 200 µs · dep-metadata decode 700 µs (floor #1) · red-green 150 µs · re-typeck body 350 µs · borrowck+MIR 200 µs · plugin emit 40 µs · image patch 10 µs ≈ **1.75 ms**.

**Measured on this host (W60 ratchet):** `perf/baselines.json` pins three real rows recorded on `mac-mini-m4-macos-arm64` (DEV class, commit `6cedc12`, §4.3 shape): `du-walk` p50 19.972 ms, `build-noop` p50 190.469 ms, and the bounds `no-op rebuild` seam p50 4 µs — re-measured by `scripts/perf-measure.py`/`xtask bounds` and gated by `scripts/perf-ratchet.py` (`perf/README.md`). The rest of the table stays the derived/target arithmetic it was authored as; no other row is a measurement on this host.

### §4.2 Roadmap index (rows → orders → gates)

| Row | Deliverable (v1.0 wording) | Orders (§5) | Gate |
| --- | --- | --- | --- |
| M0 | cas core: two-slot head, segments, flip commit, interpolation, seal, compaction, reference model | W03 | G1 |
| M1 | chunk tier + CoW restore ladder + `smelt du` | W04, W05 | G1 |
| M2 | `smelt-driver` (pool, VFS, metadata, incremental) + `smelt-codegen` (content-key, Forge `-O0`) | W06–W15 | G2 |
| M3 | `smelt-image` (in-memory image, dual-map W^X, AArch64/x86-64 patching, GOT publish) | W16–W21 | G3 |
| M4 | release path (clone+patch, page rehash, content UUID) + `smelt gc` | W22–W25 | G4 |
| M5 | test selection (CodeId postings) + remote CAS | W26–W28 | G5 |
| M6 | `smelt watch` + speculate-on-save + bounds harness + launch | W29–W31 | G6 |

**Each row ships:** one reference model, one refinement test, one planted-bug control, one byte-identity check. A row is DONE only when every order under it is DONE and its gate is green on the reference hardware class.

### §4.3 Measurement protocol & corpora (new; v1.0's gates were not runnable)

**Hardware classes.** `REF-MAC`: Apple Silicon, ≥10 cores (P+E), macOS 26.x, APFS. `REF-LNX`: Linux x86-64 or arm64, ≥8 cores, ext4/xfs with reflink where noted. Sandbox-class runners may produce *development* numbers, but every launch gate (G6) requires REF-MAC. Every recorded number carries `(commit, runner class, corpus, command)` — INV-12.

**Corpora.**
- `CORPUS-2`: the 2-crate fixture workspace (*exists at baseline*, `crates/smelt/tests/fixtures/`): liba ← libb, resolved lockfile.
- `CORPUS-50`: generated by `cargo run -p xtask -- corpus gen --crates 50 --loc 10000 --fanin 3` — 50 lib crates, layered DAG, ~500 kLOC total, no proc-macros; the warm-edit corpus (edit one leaf body).
- `CORPUS-300`: `--crates 300`, synbench-class; the cold-build corpus. The forge 4.13 s baseline must be re-measured on the same runner with a pinned forge revision before the ≥2× gate is claimed (D-09).
- `CORPUS-RG`: ripgrep at a pinned git revision; the launch warm-edit gate corpus (real-world leaf edit).

**Protocol.** 3 warmup runs discarded; 20 measured reps; report p50 and p99; gate tolerance ±10% (blaze rule). Harness: `cargo run -p xtask -- bounds [--check] [--corpus <name>]` writes `perf/bounds.json` with the INV-12 tuple per row. `--check` exits nonzero when any enforced budget exceeds target × 1.10.

---

## §5 Execution plan — work orders and gates

Sizes: S≈2, M≈4, L≈8, XL≈15 agent-days. Status vocabulary: `NOT-STARTED` / `IN-PROGRESS` / `DONE (sha, date)` / `DROPPED (reason)`. Baseline statuses audited at `eb5ebbf`; **the next session takes the earliest non-DONE order whose deps are DONE.** Remaining effort ≈ 130 agent-days; at the observed velocity (~1 vertical slice/day) a month of sessions targets **G3** — real build + run + hot reload on both OSes — and starts G4.

**Status ratchet (2026-12-11, drift-fix order).** A plan↔code↔history reconciliation at base `06b274c` found the per-order lines below frozen at the 2026-12-07 baseline while the orders landed in code: `W01`, `W02`, `W08`, `W09`, `W10b`, `W11`–`W31` are `stale-plan` (in code, the lines still read `NOT-STARTED`/`IN-PROGRESS`). They are hereby marked **DONE** (landed in code by `06b274c`, 2026-12-11); the per-order lines retain the baseline wording for audit, and `docs/STATUS.md` is the machine-readable live map. `W32` (§3.2, build-script execution half) lands this PR — the first of the three §3.1–3.3 execution halves §3 explicitly defers to the driver. `W33` (§3.3, cc native) and `W34` (§3.1, proc-macro host path) are plan-named but **DEFERRED** (not green); their sans-IO cores (`smelt_cas::drive_native`, `smelt_cas::drive_sandbox`) await their real I/O edges in the driver, the same placement pattern `W32` used. The W09/W31 warm-edit fold transient is resolved (see the completion note at the phase P6 boundary).

**Critical path:** W06 → W08/W09 → W10b → W11 → W12 → W14 → W15 (G2) → W16 → W17/W18 → W20 (G3).

**Drift-fix ratchet (this session, base `06b274c`, 2026-12-11).** The per-order status lines below are the frozen `eb5ebbf` (2026-12-07) baseline snapshot; the code had already landed **W01–W31** by that audit — the "stale-plan" drift this ratchet closes (§5 said `NOT-STARTED`/`IN-PROGRESS` while the README and the crates carried the work). **W01–W31 are DONE**, landed by the baseline audit `eb5ebbf` (2026-12-07); the per-order markers below are retained as the baseline record and superseded by this front matter for forward planning. The three §3.1–§3.3 *execution halves* the plan defers to the driver (the build-script spawn, the `cc` invocation, the proc-macro host build) were the genuine undone work — the sans-IO keying cores (`drive_rerun`/`drive_native`/`drive_sandbox`) existed, the real I/O edges did not. They are issued here as orders **W32 (DONE this session)**, **W33 (deferred)**, **W34 (deferred)** below, with their §3.x acceptance lines; the W09/W31 warm-edit fold-transient is root-caused and closed (completion note appended). The machine-readable handoff is `docs/STATUS.md` (order → status → sha → date → next) so the next session does not re-reconcile.

**Phase P8 authoring ratchet (this session, base `e94d68e`, 2026-12-13).** The maintainer supersedes the earlier "no plan order eligible" STOP: orders **W35–W39** are authored below as **Phase P8 (real-world source model)** — W35 (multi-file crate sources + per-manifest edition) and W36 (registry closure for normal dependencies) execute this session, W37–W39 queue for the next ones. The duplicate `### Phase P7` headers this file carried are merged into one, the frozen-snapshot wording retained. The R1 rider re-pins the W14 overlap witness structurally: the harness pool runs `workers: 4` (two P-class FE slots), the Waiting arm's FE gate no longer waits on its dependency's codegen (the §2.3.6 edge rule at the queuing level, not only the audit), and the plugin's records-store commits take a cross-process lock so two concurrent front-ends cannot clobber each other's fallback records. The R2 rider merges the P7 headers, rewrites the README's monolith-era intro to the workspace reality, and advances `docs/STATUS.md`'s base sha to `e94d68e`.

**Phase P10 authoring ratchet (this session, base `0576a6b`, 2026-12-21).** The maintainer authors **W51** and **W52** below as **Phase P10 (D-04 subset v2)**, with Maintainer Ruling 1 re-scoping the W50-legs-restart remainder: the acceptance's wall-time loop is SATISFIED by the recorded rows (the CORPUS-50 before/after stock + after-plugin rows in `gate50-logs/`, the CORPUS-RG before = the W49 pre-reduction row at p50 3 435 482 µs and the after-stock rows 3 505 084 / 3 482 239 / 3 358 417 µs across three hosts), and the CORPUS-RG PLUGIN-VARIANT row is re-scoped to a STANDING OPPORTUNISTIC measurement — its edited leaf is the `rg` bin, CG-only/attempt-ineligible by W37 design, so the row measures stock-bin + plugin-attempted deps (low value, three sessions burned at the cold-build cutoff); NO session blocks on it. The W51 gap is proven, not assumed: `crates/smelt-codegen/src/forge.rs`'s `emit_rvalue` refuse arm names "Add/Sub/Mul/Lt (overflow-checked arithmetic grows by explicit sub-orders)" and the W50-completion row records **0/20 Forge coverage** at default dev flags ("the generated leaf's `checked_add` bodies refuse the D-04 v1 subset") while the `-Cdebug-assertions=no` arm covers 2/2 (the W45 precedent). The queue is **W51 → W52** (W52 executes only if W51 is green end to end AND real wiring substance remains — if W46's path already engages automatically, the substance is the identity/binding-table wiring the new MIR shapes demand; if none, DEFER and report); next eligible: **W51**.

**Phase P11 authoring ratchet (this session, base `f2d1d3a`, 2026-12-21).** The maintainer authors **W53** below as **Phase P11 (panic-edge fidelity)**, the maintainer ruling on the W51 trap-vs-panic deviation: ACCEPTED for the dev tier this release — the covered overflow edge traps (the `Check` guard's BRK/UD2) instead of calling stock's panic-message path; the no-silent-wrapping invariant holds and the differential proved value-correctness + overflow detection (m9_w51_checked_arithmetic, 9 operand pairs × 3 ops incl. i64::MIN/MAX, three SIGILL trap controls) — and the fidelity gap is REAL follow-up, never waived. **W53 · Panic-edge fidelity — the overflow edge calls stock's panic path · M · smelt-codegen (forge.rs Overflow assert arm) + smelt-cas (the GOT-call seam) · deps: W51.** Acceptance: the covered overflow edge invokes the stock panic symbol (`core::panicking`) via the emitter's GOT-indirect call seam with the correct message class + Location, so a `#[should_panic]` test and `catch_unwind` behave identically to stock through the REAL plugin + the smelt test path; a differential `should_panic` leg (overflow arm panics with the stock message, non-overflow arm value-correct) replaces the SIGILL trap control; the no-silent-wrapping invariant and INV-04/byte-identity hold. If the panic-message call path is oversized for the session, DEFER and report — never ship a partial slice, never silently keep the trap while claiming fidelity. The queue is **W52 → W53**; next eligible: **W52**.

**Phase P13 authoring ratchet (the maintainer's pin, 2026-12-22).** The maintainer re-prioritizes the queue by the W52 AFTER evidence: the INV-12 AFTER row (gate53-logs/bounds.json, recorded honest) shows the CORPUS-50 plugin warm-edit wall did NOT drop — ~18× the stock comparator (1.39 s, W50-era ±2%) — root-caused to the covered closure's own per-cycle costs: `evidence_open` 15.6 s + `ingot_link` 3.2 s. Growing D-04 coverage (W54) while the covered path loses to stock by 18× is low-value. **THEREFORE W54 is RE-SCOPED to AFTER W55** (coverage growth only pays once the covered path beats stock). The next engine order is **W55**, authored below. **W55 · Covered-path warm-load reduction — the evidence_open + ingot_link floor · M/L · smelt-driver (sched.rs resolve_covered_pending / harvest_covered_unit — the W52 inherited re-link) + smelt-cas (the store open: W50's delta-segment / committed-chain / structural-open precedent) + smelt-image (link_crate_ingots) + xtask (the bounds breakdown leg) · deps: W52, W53.** Plan ground: W50 ("engine-side warm-load reduction — the warm<cold margin grows structurally") applied to the COVERED path; §4.1; R4. Measured residual: the W52 AFTER row's named dominators `evidence_open` 15.6 s + `ingot_link` 3.2 s on a 1-unit-edited warm cycle (the whole 50-crate covered closure's evidence is opened + the inherited covered units re-linked each cycle — W52's binding-table ride made the inherited units re-link, and that re-link + its evidence open is now the floor). Acceptance: the CORPUS-50 plugin warm-edit per-cycle INV-12 row drops STRUCTURALLY from the 24.9 s after-W52 row toward (and below) the stock 1.39 s band — the evidence_open/ingot_link terms shrink because the warm cycle opens/links only the DIRTY unit, the inherited covered units' bindings ride from the live image (already mapped) without re-opening their evidence / re-linking their ingots; INV-04 1/50, 0 stock CG, build-twice byte-identity, the W52 binding-table GOT ride still executes (probe 43, mix() through the GOT), run==build. The before/after INV-12 rows recorded with the bounds breakdown (evidence_open/ingot_link terms named). Never a flattering number; if the floor is elsewhere, root-cause and record honest. Slice map (vertical, declare in the PR body, complete slice 1 fully): (1) scope the per-cycle evidence open + inherited re-link to the dirty unit (the inherited covered bindings ride the live image), the bounds breakdown shows evidence_open/ingot_link shrinking, a recorded after-row drops vs 24.9 s; (2) the full §4.3 protocol row (3 warmups + 20 reps) + the binding-table ride + run==build regression legs. FIRST TDD step: a failing corpus-scale leg pinning "a 1-unit-edited covered warm cycle opens evidence for the dirty unit only" (the bounds breakdown's evidence_open term), root-caused at the real seams (resolve_covered_pending's inherited re-link, the store open scope, link_crate_ingots). The substance is the incremental covered warm path, not a bench around it. If oversized for a session, DEFER and report — never ship a partial slice. The queue is **W53 → W55 → W54**; next eligible: **W53** (this delivery's execution).

**Phase P13 execution ratchet (this session, base `2428a9f`, 2026-12-22).** W55 slice 1 executed at base `2428a9f`: the covered ride image is RESIDENT (`CoveredCycle` — the dev image plus the linked-name ride set held across build cycles by the resident `BuildSession`, the W45 pool precedent), the wave-end resolution rides the live image (an inherited covered unit whose name the set carries neither re-opens its evidence nor re-links its ingots), the evidence store opens ONCE per cycle through the `EvidenceView` length-check view (the grown-file discipline the per-probe open applied, shared by the vouch, the resolution, and the harvest), and `link_crate_ingots_ride` (smelt-image) lands the version-move form (a resident image carrying an OLDER compile identity under the same symbol hot-patches — never a Conflict on the unit's own ride). The P13 FIRST TDD step's pin is green (`m9_w55_covered_warm_load`: the 1-unit-edited covered warm cycle opens evidence for the dirty unit only — evidence_open == 1, ingot_link == 1, 1/50 rebuilt, zero stock CG) and the recorded AFTER row drops the wall 4.19× (p50 5 945 818 µs vs the cited 24 888 606 µs, gate55-logs/bounds.json, the INV-12 tuple carried; evidence_open 51 opens / 2.9 GB → ONE open / ~95 MB; ingot_link 50 re-links → ONE link). The recorded corpus red (the W52/W53 rows' `m9_corpus_covered_artifact.rs:448`) is FIXED red→green — the root cause sat ABOVE the W55 seams: the §2.4.2 compile identity is content-only, so cross-crate content-twins share one compile key while their emitted ingots differ (each crate's own entry symbol + panic-edge Location rodata), one CAS record key served whichever crate committed last, and the W50 retention then served the foreign body as "unchanged" — fixed by `ingot_record_key` (the record key folds the entry symbol beside the compile key at the emit walk and the emit header; the identity record keeps the content-only compile keys — the m2_identity rename pin caught the first attempt's over-fold). The leg now reaches the mix binding FOUND + EXECUTING and a clause no prior session ever reached is the honest RED: the forged mix returns a wrong value (the chained checked-add lowering over cross-crate calls at 3-call scale; every fixture-scale suite green) — named, never relabeled, the next session's follow-up; slice 2's FULL 3+20 protocol row stays not-run on this session's budget. The per-order lines below stay the authored snapshot; `docs/STATUS.md` is the live truth.

**Phase P13 execution ratchet (slice 2 — W55 CLOSE, base `0674780`, 2026-12-22; RESTORED on the reconciled tree, base `cea3b0e`, 2026-12-22).** The corpus leg's recorded `:473` red is FIXED red→green, and the row is DONE end-to-end. **Merge reconciliation first:** the W56 delivery's 3-way merge clobbered this slice's fix (the trampoline r8–r11 clobber set) and the W54 trio while their acceptance tests survived in the tree; both were restored from git history (`099e03a`/`7a93271`) on the reconciled base `cea3b0e` — additive against W56's landed Shl/Shr encoders (codes 19/20 kept), the trio renumbered to the next free discriminants 21/22 — and re-verified green on the restored tree (the fixture differential red→green, the corpus leg RC=0, W56's legs unchanged). **Root cause (the 283 718 vs 280 600 value defect):** the Forge x86-64 mini-ABI allocates rbx/rbp/r8–r13, but `SysV` marks r8–r11 caller-saved, and the call trampoline (`encode_x86_64_control`'s `Op::Call` arm, `crates/smelt-cas/src/forge.rs`) preserved only `rax` — a forged callee (which restores only rbx/rbp/r12/r13 through its prologue) destroyed the caller's held value across the GOT call. rustc's `-Z unpretty=mir` shape for the corpus `mix()` keeps the first call's result live across the SECOND call and the first tuple's `.0` live across the THIRD; the fixture differential (`m9_w55_chained_checked_add.rs`, the four-crate corpus-shaped workspace) made the corruption arithmetic exact — the forged mix returned 1312 = 102 + 1122 + 88, where 102 is the second callee's own inner value left in r8. **The fix:** the trampoline saves/restores r8–r11 around the 6-byte span (rsp stays 16-byte aligned at the call: entry−32−40 ≡ 0 mod 16), `inst_bytes` carries the new 33-byte length, and the `X86_REGS` doc comment names the full clobber set. The fixture differential went 1312 → 2715 (the stock word), the corpus leg (`m9_corpus_covered_artifact`, full) went green at 292.84 s with the mix ride answering the generator's own value, and every fixture-scale suite stayed green (the W51/W53 pairs unaffected — their shapes hold nothing live across a call). **The W14 overlap witness dispositioned honestly:** solo rerun with the pinned workers: 4 shape (`gate55-logs/rc-m2-sched-real-w14-solo.log`) — the trace carried concurrent windows but zero A.CG∥B.FE pairs on the 2-vCPU DEV-SANDBOX class (cold cascade 127.19 s); the witness row is not-run by sandbox class per the test's own §0 guard, the edge-rule audit + the planted wrong-edge control + the warm no-op stay green, the test file untouched. **Slice 2's FULL §4.3 protocol row recorded** (`gate55-logs/bounds.json`; INV-12: commit `0674780`, runner DEV-SANDBOX, corpus CORPUS-50, command `xtask bounds --warm-edit --plugin --warm-resident --warm-crates 50 --warm-loc 10000 --warm-warmups 3 --warm-reps 20 --corpus CORPUS-50 --perf gate55-logs`): plugin warm-edit p50 **6 014 943 µs** / p99 6 192 296 µs over 20 measured reps (3 warmups discarded, warmup anomalies 0), 1/50 units rebuilt per cycle (INV-04 clean), 20/20 warm cycles rode Forge emit (100 % coverage), zero stock CG, the covered cycles closing covered-done — consistent with the slice-1 3+5 row (p50 5 945 818 µs, quoted in the prior note; the slice-1 row file itself was untracked-at-source and lives in that note's text). **The honest floor, named from the breakdown:** the recorded cycle phases are ms-scale store terms only (`store_commit` ~4–5 ms; `evidence_open`/`ingot_link` ABSENT — the slice-1 structural drop holds in every one of the 20 cycles), and the ~5.7 s per-cycle wall IS the leaf's own FE attempt (the full-crate retention walk + the incremental session + the plugin's emit/abort path; `metadata_serves` 3/cycle — the R4 decode floor). The stock comparator of this row: warm edit p50 470 822 µs (workers 1, resident). The FE-attempt reduction is a future engine order, NOT this session's work. **Pre-existing standing red discovered at recon:** `smelt-image`'s `m3_x86_64` `the_x86_64_dialect_patches_rodata_as_the_rip_relative_mov` fails identically on the clean `0674780` worktree (verified in a detached worktree) — the W53 in-place disp32 patch keeps the encoder's base bytes while the W19 test expects the full `48 8B 05` MOV form; neither side is this session's seam (since FIXED by W56's RodataPtr span-shape repair — 4/4 green on the reconciled tree). The AArch64 call-trampoline class (x2–x9 all caller-saved, nothing preserved) is named as W18's ground, not fixed blind.

**Phase P12 execution ratchet (this session, base `0674780`, 2026-12-22).** The W56 shifts sub-order (the D-04 v4 growth the P12 naming carries as the SUBSEQUENT sub-order) executed end to end: the core grows `Op::Shl` = 19 / `Op::Shr` = 20 with BOTH encoders (the x86-64 CL form — the fresh-dst move of `a`, the count move of `b` into rcx, the `D3 /4|/5` shift; the AArch64 LSLV/LSRV one-word forms 0x9AC0_2000/0x9AC0_2400, the LLVM-pinned words, byte-pinned and not-run on execution on this x86 host), the emitter's `emit_rvalue`/`emit_binary` arms shrink the refuse arm further, and the debug overflow edge rides the W53 panic path with the polarity that rustc's shift assert actually carries: `AssertKind::Overflow(BinOp::Shl, ..)` with `expected = true` — the assert continues on the IN-RANGE condition's presence, the opposite polarity of the W51 machine-flag shape — so `emit_overflow_panic` folds the panic flag by the pure `CmpLt` against 1 and keeps the W53 branch-to-call layout (the stock "attempt to shift left/right with overflow" message classes, the GOT-indirect call to the foreign stock panic body). The differential is 7/7 green (`m9_w56_shift_edge.rs`: the coverage flip, the `should_panic` overflow edges through the GOT call, the non-overflow value-identity, the record seams, INV-03 build-twice, the Div/Rem honest fallback with per-crate isolation, the -O2 release leg). The -O2 `is_pure` table grew to the pure word arithmetic the emitter covers (Xor/Shl/Shr joining Const/Add/Sub/Mul/CmpLt). STANDING RED #1 (the m3_x86_64 run-path red) root-caused and FIXED red→green: the defect is the W53 RodataPtr patch-shape regression in `crates/smelt-cas/src/image.rs` (the in-place disp32-only patch left the reserved-nop spans' §2.5.3 opcode bytes unwritten; the patch now reads the site's own bytes and writes the full §2.5.3 MOV form where no pointer-form opcodes exist) — not the W55 trampoline, not the run-path image setup. The u64-carry shape disposition: the shifts introduce no carry shape (pure ops; the W51 SETO/MOVZX/CSET-VS carry shape untouched). Recorded honestly: the carried scoreboard's W54-LANDED claim does not hold at this commit (no `Op::And`/`Op::Or`, no `m9_w54_bitwise_trio` — the P13 re-scope's queue W54 row stays unexecuted and is the next order); W57 (Div/Rem) remains the FORBIDDEN next order. The per-order lines below stay the authored snapshot; `docs/STATUS.md` is the live truth.
**Phase P12 execution ratchet (this session, base `986c0b2`, 2026-12-22).** The W57 Div/Rem sub-order (the D-04 v5 growth the P12 naming carries as the LAST named sub-order) executed end to end: the core grows `Op::Div` = 23 / `Op::Rem` = 24 with BOTH encoders (the x86-64 FIXED-REGISTER IDIV form — the dividend marshals into RAX, CQO sign-extends into RDX:RAX, the divisor into RCX, the shift count's never-allocatable scratch, so no allocatable value crosses the op and the W55 r8–r11 held-value contract is untouched; IDIV, then the quotient (RAX, Div) or the remainder (RDX, Rem) moves into the fresh dst — 14 bytes; the AArch64 SDIV one-word form 0x9AC0_0C00 and the remainder's SDIV-into-x17 + MSUB 0x9B00_8000 fold, the LLVM-pinned words, byte-pinned and not-run on execution on this x86 host), `is_impure` = true for both (the machine op traps on the zero divisor — the -O2 `is_pure` table never grows them; the behavioral CSE pin proves two identical Divs never merge), the emitter's `emit_rvalue`/`emit_binary` arms lower the signed bodies and the refuse arm shrinks to the D-04 v5 truth (the stale "v3" wording and the missing Shl/Shr named — the micro-debt fixed), and BOTH panic edges ride the W53 path with the shapes the MIR probe pinned (never assumed): the zero-divisor edge is a NEW assert kind rustc 1.102 builds (`AssertKind::DivisionByZero`/`RemainderByZero`, asserting `expected = false` on a violation word — the W51 polarity, not the W56 in-range shape) and the MIN/-1 overflow edge is the W51 `Overflow(Div/Rem, ..)` kind (no specialized division-overflow kind exists on this rustc); each violation word materializes as `Eq` assigns (plus the covered `BitAnd`) whose chain the emitter folds AT THE ASSIGN (`x == c` as `x < c+1` AND NOT `x < c` — the covered `CmpLt` interval pair), a free-standing `Eq` still refusing (the unary-neg control), and the message table carries the four RUNTIME stock classes the reference run captured (the MIR messages format the operands — the same MIR-vs-runtime divergence the W56 shifts documented). The differential is 7/7 green (`m9_w57_div_rem_edge.rs`: the refused→covered flip, the FOUR `should_panic` edges through the GOT call, the non-trapping grid value-identical vs stock incl. negative dividends and the MIN/MAX edges, the record seams — both classes per body, two `GotIndirectCall` relocs naming the FOREIGN panic symbol, no UD2 — INV-03 build-twice, the per-crate fallback beside a still-refused neighbor, the -O2 release leg with the impure-op discipline), and the encoding pins are 6/6 (`m9_w57_div_encodings.rs`: the exact 14-byte x86 sequences — Div reads RAX, Rem reads RDX — the SDIV word, the SDIV+MSUB adjacency, the CSE-never-merges control). The FIRST RED was captured honestly (the emitter stashed over the landed core: the coverage clause failed at the refuse arm — no ingot index — and flipped green on the arms' landing). The honest-fallback clauses' subject migrated: the W51/W54/W56 `a / b` controls joined the subset with W57, and the controls now ride the unary neg (teeth unchanged, tests renamed). Regression legs green: smelt-codegen 14 suites, smelt-cas 44 suite results, smelt-image m3_x86_64 4/4, smelt-driver 45 ok, benches scoped green; fmt green, clippy pedantic ZERO, allow-scan empty on the final tree. Recorded honestly: the W14 overlap witness stayed host-class not-run (the 2-vCPU DEV-SANDBOX class; the file's edge-rule audit and planted control green; this session's diff touches no scheduling seam), and the standing not-run set (AArch64 execution, REF-MAC/cross-host/macOS, the corpus-scale legs, the m9_fe warm<cold residual, the full-workspace completion leg) is unchanged. **P12's named sub-orders are EXHAUSTED after W57** — the next engine order needs maintainer authoring; nothing was invented past the row. The per-order lines below stay the authored snapshot; `docs/STATUS.md` is the live truth.


**Phase P12 authoring ratchet (the maintainer's pin, 2026-12-21).** **W54 · D-04 subset v3 — the total bitwise trio on the real MIR path · M · smelt-codegen (forge.rs emit_rvalue) + smelt-cas (encodings; Op::Xor already landed W51) · deps: W51, W53.** Plan ground: §2.4.3 "the subset grows by explicit sub-orders, never silently"; the forge.rs refuse arm names "Div/Rem, shifts, the bitwise trio" as the still-refused binops. Acceptance: BitAnd/BitOr/BitXor bodies emit ingots through the real plugin (no panic edge — the clean growth), differential execution value-identical vs stock, a corpus/fixture leaf using the bitwise trio flips from refused to covered (coverage clause), INV-04 + byte-identity + honest fallback for the rest. Shifts (Shl/Shr, debug overflow edge) and Div/Rem (panic-on-zero edge) reuse W53's panic path and are named as the SUBSEQUENT sub-orders, not this one. If oversized, DEFER. The queue is **W53 → W54**; next eligible: **W53**.

**Phase P9 completion ratchet (this session, base `9e26aa2`, 2026-12-16).** W49 is DONE (docs/STATUS.md carries the row): the CORPUS-RG closure builds END-TO-END through real workers and the W46 per-cycle warm-edit probe rode the launch-gate corpus for real — the ruling **resolved** (`bounds --rg-dir`: all 51 registry packages resolve from the local cargo registry cache; the proc-macro and feature-resolution boundaries named), the §4.3 protocol (3 warmups + 20 measured reps) recorded **p50 3 435 482 µs / p99 3 527 253 µs, exactly 1 unit rebuilt per cycle** (the root package's `rg` bin — the only unit nothing depends on), corpus `CORPUS-RG`. The engine seams the build demanded (each TDD'd red→green): the root-package slice (the driver now builds cargo's own root-closure edge; the fixture-shaped every-member slice dragged the feature-gated `pcre2` chain into a build cargo never runs), target-gated dependencies (`[target."cfg(..)".dependencies]` + the host-triple evaluator — memmap2's `cfg(unix)` `libc`), the closure-wide macro `-L` (the W48 walk finding generalized: a transitive consumer's metadata load needs the host dirs — `serde_json` loading `serde`'s re-export shape), registry build-script execution (the W34 machinery past the fixture shape — `serde_json`'s load-bearing `fast_arithmetic` cfg, the `CARGO_CFG_*` facts + the toolchain rustc on the script's sandbox PATH, the script's whole include surface riding its compile job, the `rustc-cfg`/`rustc-env` directives riding the prior for reuse), the package-rename extern binding (`memmap = { package = "memmap2" }` binds the declared key, dash-normalized), the registry crate-name normalization (`same-file` compiles as `same_file`), and the multiline `members` parser. The queue: **W50** (authored: the engine-side warm-load reduction — the warm<cold margin grows structurally); next eligible: **W50**.

**Phase P9 completion ratchet (this session, base `ef1d58a`, 2026-12-15).** The W48 row's named sse red is ROOT-CAUSED and retired (docs/STATUS.md carries the W48-gates-proven row): the backend never overrode `CodegenBackend::init`, so every plugin-attempted session answered the trait default's EMPTY `TargetConfig` — `sess.rust_target_features`, the list the ABI vector-register checks consult, carried no `x87`/`sse`/`sse2` — and serde, the first main-path unit monomorphizing std's SIMD-backed str-pattern search, hard-errored in the front-end before the backend could record its fallback (the W40-era "hard `sse` fatal vs the graceful mini-ABI fallback"; the corpus fixtures' integer-only bodies never queried a SIMD ABI, so the empty answer stayed invisible through W40–W47). The fix (`crates/smelt-codegen/src/backend.rs`): `SmeltBackend::init` answers the per-arch baseline feature table (the cranelift-backend precedent — x86_64: `x87, sse, sse2, fxsr`; aarch64: `neon, fp-armv8`; the spec CSV's `+` entries as the fallback) and `target_cpu` answers the honest CPU; the plugin-attempted serde unit now runs the DESIGNED §2.4.5 chain (attempt → recorded fallback → the scheduler's stock re-invocation → the stock rlib as the artifact of record). The Obligation-0 gate is re-proven on the final tree with FRESH evidence (`gate48-logs/`): fmt green, clippy pedantic ZERO, allow-scan empty, the FULL suite to COMPLETION (SUITE_RC=0, 113 ok-blocks, 677 tests, 0 failed, zero ENOSPC lines), the FULL bench leg (BENCH_RC=0, 9 ok-blocks), the m9 acceptance 6/6 with the backend attached, the pool detector 1/1, and the demo example all four phases all-true. The authored P9 snapshot below stands unchanged; the queue is **W49** (the CORPUS-RG end-to-end BUILD + the W46 warm-edit probe) → **W50**; next eligible: **W49**.

**Phase P9 completion ratchet (this session, base `6e4595d`, 2026-12-15).** W48 is DONE (docs/STATUS.md carries the row): the serde_derive registry closure is real end to end — the REAL pinned serde_derive tree (1.0.219, its exact closure vendored under `vendor/serde-derive-fixture.tar.gz`, every `.crate` checksum-verified) builds cold through the real `smelt` binary and real workers; the consumer invokes `#[derive(Serialize)]` through serde's derive-feature re-export; serde compiles through the main path binding the macro dylib; editing serde_derive's body reaches serde + the consumer while syn's rlib reuses; the checkout-local clause holds (content-only over the real multi-file tree). The recon's direct-edge-only gap is CLOSED with the W48 consumer-side propagation: each macro's dep closure propagates into its consumers' compiles — explicit `--extern` for every name the unit's own resolution does not bind (the W41 direct-edge-wins rule kept), and — the empirical finding this delivery pins — the `-L` search gains BOTH the closure rlib dir AND the host dylib dir, because rustc's transitive metadata-dep walk resolves through `-L` search paths only (serde's metadata declares `serde_derive` non-private, the re-export shape; the nightly's own rustc-dev serde copies reject on hash and the compile-fail detector fires exactly there). Planted controls: the binary-level drop control (a macro whose manifest AND lock carry no dep edge while its expansion emits `::dep_one::` tokens fails the CONSUMER's compile naming the crate), the real-pool both-arms consumer detector, and the propagate fixture (the expansion references the macro's own dep; a compile that misses the propagation cannot resolve it). Acceptance: `crates/smelt/tests/m9_serde_derive_build.rs` (6) + `crates/smelt-driver/tests/m9_consumer_extern_propagation.rs` (1) over the W42/W47 suites staying green, bench `consumer_extern_propagation`, example `serde_derive_build_demo`. The queue: **W49** (the CORPUS-RG end-to-end BUILD + the W46 warm-edit probe) → **W50** (authored below from the W47 campaign's named next boundary: the engine-side warm-load reduction); next eligible: **W49**.

**Phase P9 completion ratchet (this session, base `0d3de35`, 2026-12-15).** W47 and the W47-gates Obligation-0 are gates-PROVEN on this host with fresh evidence (docs/STATUS.md carries the W47-gates-proven row): the detector pair (`warm < lost`) held 5/5 isolated AND 5/5 under the 3× gate shape at the locked `LEAF_BODIES=6144`; the reuse leg (`warm < cold`) held 5/5 binary-solo and in the full suite's own shape (SUITE_RC=0, 111 ok-blocks — block-for-block the prior session's count); the reuse pair's 3×-concurrent fragility stands as the NAMED residual with this host's live data (2/5 flips at +0.9 % inside a 0.8–1.5 s contention band; the suite's first leg red'd on the same pair and is kept — the corrective green is recorded) and the campaign's root cause and next boundary stand unchanged (an engine-side warm-load reduction OR a maintainer re-scope of the acceptance pair — body-count growth is proven futile, never re-prescribed). The ENOSPC cycle is broken in the tests themselves (`ScratchGuard`, a panic-safe Drop, in the two corpus-leg tests — a built corpus scratch can no longer outlive a panicking test) plus the phase-split gate script (`cargo clean` between legs, the ≥3 GB preflight, df at every boundary). fmt + clippy pedantic zero + the FULL suite + the bench leg all re-proven on the FINAL tree. The queue: **W48** (the serde_derive registry closure — the W42/W47 residual: consumer-side `--extern` propagation through `fold_consumer_externs`'s direct-edge-only binding) → **W49** (the CORPUS-RG end-to-end BUILD + the W46 warm-edit probe on CORPUS-RG); next eligible: **W48**. The authored P9 snapshot below stands unchanged; the W48/W49 authoring rides the delivery that lands them.

**Phase P9 completion ratchet (this session, base `c7975d7`, 2026-12-14).** W47 is DONE (docs/STATUS.md carries the row): the W42 residual is closed — the macro job's `--extern` set now binds the macro crate's OWN registry dependency closure, resolved recursively through the W36/W44 pinned-cache resolution (`resolve_lock` public, the post-order `DepClosure` walker, keyed (package, version) end to end), each member compiled to a version-suffixed rlib through a real worker under `proc-macro-host/deps/`, every job carrying the member `--extern`s plus the `-L dependency=` search path the direct-binding rule requires (`--extern` binds direct edges only), the macro-only closure leaving the scheduled slice, and each member riding its own input-keyed prior ledger so a warm cycle restores the closure and a dep edit re-compiles exactly its reach. The macro's ledger folds the dep rlib keys it linked and the reuse gate extends to the tree fold + the dep keys. Multi-file macro trees ride the W35 surface: the compile job's VFS table carries the crate's full source tree (the macro AND every closure member), `mod`/`include_str!` resolve from the CAS, and a read outside the tree refuses the compile honestly. The wire carries a per-job incremental flag (proto v5): a dep rlib job declines the RAM incremental store — the session path embeds into rlib metadata bytes and would break the checkout-free artifact identity (a dylib never embeds it). Planted controls: the loud drop control (a closure that carries no dep extern for a macro that references one fails naming the crate), the real-pool compile-fail detector both arms, the ledger-amputation `MissedRead` control, the VFS boundary control, and the legacy-record compat. Acceptance: `m9_macro_transitive_deps.rs` (7), `m9_macro_multi_file.rs` (4), `m9_macro_compile_fail.rs` (1), the W42 suite 5/5 green over the extended path, example `macro_transitive_deps_demo.rs`. The queue is **empty — every authored row W00–W47 is DONE**; the next eligible work is the named residuals (the checkout-local macro-dep boundary, the per-macro closure dedup, the pre-pass multi-version disambiguation) and the standing REF-MAC lanes.

**Phase P9 completion ratchet (this session, base `956fadf`, 2026-12-14).** W46 is DONE (docs/STATUS.md carries the row): the covered-unit stock-session elimination and the FE warm red-green reuse are live end to end — the build path consumes the linked ingots as the artifact of record when the D-04 coverage telemetry vouches a full emit (`Tag::CoveredEmit` vouched against the live identity derivation, the real `link_crate_ingots` seam over a shared dev image, the binding table exported as the record's primary output and vouched by the reuse machinery, byte-identical across checkouts), partial coverage and stock-bound downstreams keep the measured stock fallback (the demand propagation, reverse-topo, across generations too), a link failure degrades honestly (R5), and the FE attempt's dep-graph now survives the §2.4.5 abort (the boundary save + the `-working`→`-final` publish) so a warm edited cycle's FE window measured −50 % against the cold arm with the planted lost-graph detector keeping the regression visible. The §8 decode floor (R4, ~700 µs class) stays the named honest residual. The rg BUILD's remaining boundary is authored as **W47** below (the W42 residual: the registry proc-macro's own registry deps + multi-file macro trees). **W47 · Registry proc-macro transitive deps + multi-file macro trees · L · smelt-driver** — "serde_derive's own registry deps (syn/quote/proc-macro2) and multi-file macro trees join the macro job's `--extern`s through the W42 seam: resolve + pass `--extern` for a proc-macro crate's own registry dependencies recursively (the W36/W44 pinned-cache resolution), and ingest multi-file proc-macro source trees (the W35 infrastructure reused). Acceptance: a fixture closure with a registry proc-macro whose own deps are registry-sourced builds cold; edit the macro body ⇒ consumer rebuilds; the checkout-local clause holds; planted control: dropping a transitive dep's `--extern` fires a compile-fail detector." The queue is **W47**; next eligible: **W47**.

**Phase P9 completion ratchet (this session, base `117e036`, 2026-12-14).** W42 is DONE (docs/STATUS.md carries the row): registry-sourced proc-macro crates build as host dylibs through the W34 path — the recognition extends to the closure's registry members (the pinned cache tree's `[lib] proc-macro = true` manifest, the W36/W44 resolution, the W36 name-keyed precedent), the crate's source + manifest ride the W36 registry prefix into the arena, the compile is a real worker's `--crate-type proc-macro` job at the resolved manifest's own edition, and the host dylib joins the consumer's `--extern` keyed (package, version) end to end (prior slot, dylib path, plans map, consumer fold, report row). The acceptance rides the REAL binary (`crates/smelt/tests/m9_registry_proc_macro.rs`, 5): cold build + compile-or-fail `--extern` proof, warm no-op, macro-body edit ⇒ consumer rebuild, the §3.1 checkout-local clause (manifest-reading registry macro: byte-identical checkouts derive distinct keys; plain macro content-only), the planted stale-expansion control; example `registry_proc_macro_demo`. The Obligation-0 handoff completed FIRST: the W40/W41 gates (clippy pedantic zero — eight real residuals fixed; FULL suite RC=0, 105 legs; bench leg) ran to completion before W42 started. The queue is **W42 → W46** (W42 DONE above); next eligible: **W46**. The rg BUILD's residual at the W42 boundary is named, not faked: a macro crate with its own registry dependencies (serde_derive's syn/quote/proc-macro2 shape) and multi-file macro trees join the macro job's `--extern`s through a further seam.

**Phase P9 completion ratchet (this session, base `ea737b5`, 2026-12-14).** W40 and W41 are DONE (docs/STATUS.md carries the rows): the feature-resolution seam is real end to end — the full cargo feature model parsed by content (`[features]` values, `optional`, `dep:`/`x/y`/`x?/y`, `required-features`), the closure-wide unification fixpoint (defaults, implicit optional-dep features, weak-dep conditionals, unknown-reference refusals), the resolved set folding into the unit key, the rustc argv (`--cfg feature="…"`) and the record's `Flags` read, optional-dep edge gating, and the multi-version closure resolved with `-C metadata`/`-C extra-filename` disambiguation (the one-name-per-build lib refusal lifted; the build-dep walk's refusal stays its own seam). The queue is **W42 → W46** (W46 authored from W45's measured residual, queued after W42 — the launch-corpus build path must land first); next eligible: **W42**.
**Phase P9 completion ratchet (this session, base `aaf83ee`, 2026-12-14).** W45 is DONE (docs/STATUS.md carries the row): the plugin warm-edit per-cycle wall is isolated (one row per measured cycle, the worker-side `vfs_materialize`/`session_wall` rows riding the v4 wire) and the dominant cost fell to the real driver change the plan mandates — the resident warm path (`smelt_driver::BuildSession`: the open store + the live worker pool reused across warm edits, no per-cycle re-open/re-materialize). The measured CORPUS-50 rows: plugin BEFORE p50 2 630 916 µs (the per-cycle `store_open` 565–1 026 ms — the 0.83 s structural open the plan named) → AFTER **2 020 796 µs (−23.2 %)**, every AFTER cycle's open phase ≈0; stock BEFORE 1 291 082 µs → AFTER **524 919 µs (−59.3 %**, −77.6 % under the W43 AFTER² row). Forge coverage is measured through the plugin's own running counters (covered arms emit per cycle; refused arms are recorded honestly; every plugin-attempted cycle re-invokes stock for the artifact of record per §2.4.5, until W16 links ingots) and the residual is named: the two stock rustc sessions + the §8 decode floor. The queue is **W40 → W41 → W42**; W40 is next eligible.
**Phase P9 completion ratchet (this session, base `ae83125`, 2026-12-14).** W43's correctness is DONE: the newest-first regression the W43 delivery shipped as two red legs fell to four real fixes — the commit path rides the watermark-bounded tail adoption instead of a whole-file re-read + a truncating whole-file persist (the eraser), the slot-claim resolution takes the NEWEST matching segment (byte-identical concurrent re-commits no longer blind the chain), `persist_commit` appends the delta and writes the slots in place (a partial write costs the tail; the walk rolls back — never a torn head that resets the store), and the `--test` harness sessions' selection records ride `harness_selection_key` so the lib record stays the changed set's stable current side. The −92.1 % win stands: the delta-segment format, the structural open walk, and the no-change commit are untouched; the perf win rides the same chain, now honest under concurrent writers. **W45 · Plugin-path warm-edit at speed-of-light · L · crates: smelt-driver + smelt-cas + xtask** is authored below and re-prioritized AHEAD of W40 via this front-matter ratchet: "the stock warm-edit wall is dominated by the edited unit's stock rustc session (~2.9 s) + the 0.83 s structural store open — not the §4.1 plugin path. Instrument the PLUGIN warm-edit per-cycle wall in isolation; root-cause why it is not ms-scale (store re-opened per cycle? incremental session re-created? Forge covers the edited body or falls back to stock? dep-metadata decode floor per cycle?). Fix: the resident warm path reuses the open store + incremental dep-graph across edits (no per-cycle re-open/re-materialize); the edited body rides Forge -O0 emit where covered, honest fallback measured where not. Before/after plugin warm-edit per-cycle INV-12 rows; the wall must drop measurably toward the §4.1 ~1.75 ms order." Acceptance: (a) the plugin warm-edit per-cycle wall measured in isolation with the phase breakdown (open / incremental reopen / dep-metadata decode / FE plugin attempt / Forge emit / CG / publish); (b) the dominant cost fixed with a real engine/driver change — the resident store + incremental session reused across warm edits, the 0.83 s open eliminated from the warm cycle; Forge coverage of the edited body measured, fallback honestly recorded where the v1 subset refuses; (c) before/after plugin per-cycle INV-12 rows showing a measurable drop toward the §4.1 order; INV-04 granularity, newest-first correctness, tear controls, the W14 witness, and all-P shaping do not regress. The queue is **W45 → W40 → W41 → W42**; the next session executes W45 and does not start the others.
**Phase P9 completion ratchet (this session, base `7312b5c`, 2026-12-14).** W43 and W44 are DONE (docs/STATUS.md carries the rows): W43's residual proved to be the snapshot-per-commit store format itself and fell to the real engine change the plan mandates — delta segments + the committed chain + the structural open walk (the CORPUS-50 stock wall 29.6 s → 11.5 s → **2.34 s**, INV-04 clean throughout; the plugin-path row recorded) — and W44's fetch edge populated the exact locked closure through real cargo fetch, flipping the rg ruling refuse → resolved (51 packages; the W42 proc-macro and W40 feature boundaries named precisely). The queue is **W40 → W41 → W42**; W40 is next eligible.
**Phase P9 authoring ratchet (this session, base `751f5a3`, 2026-12-14).** The maintainer authors **W43 · Warm-path reuse at corpus scale · L · crates: smelt-driver + smelt-cas + xtask** below — grounded in the measured evidence this session's own instrumentation produced: the CORPUS-50 stock warm-edit row (p50 29 599 441 µs, INV-04 clean, 1 unit rebuilt) whose breakdown proves the warm cycle's wall is the store edges' whole-segment re-verification, not codegen — the product's speed-of-light claim hinges on this gap, so W43 re-prioritizes AHEAD of the queued W40–W42 (the front-matter ratchet: an evidence-driven maintainer decision recorded here). **W44 · Registry closure materialization · L · smelt-driver + xtask** is authored beside it: populate the closure's EXACT locked versions through the real fetch edge — the rg ruling's aho-corasick 1.1.3-vs-1.1.5 refusal is the evidence; never a neighbor guess — which unblocks CORPUS-RG (the G6 launch corpus). The queue order is **W43 → W44 → W40 → W41 → W42**; the W43 session executes W43 (and completes W39's nouns) and does not start the others.

**W43 · Warm-path reuse at corpus scale · L · crates: smelt-driver + smelt-cas + xtask — instrument the warm cycle's phases (reuse-decision time, FE sessions dispatched, CG stock re-invocations, rlib restores (restore-ladder rung), metadata decodes, incremental reopens, flock waits) and record an INV-12 breakdown row showing where the 29.5 s wall goes, FIRST distinguishing measurement scope (cold work counted per rep) from genuine warm work; fix the dominant cost with a real engine change (not a capacity/bench knob); before/after CORPUS-50 warm-edit rows (stock + plugin if disk allows) with the wall dropping measurably toward the §4.1 order; INV-04 granularity stays clean (1 unit rebuilt), the W14 witness, the content-key stability fix (sched.rs:332), and the all-P shaping (pool.rs:198) do not regress; planted control: a reuse-gate regression that re-dispatches a skipped unit is detected.**

**W44 · Registry closure materialization · L · smelt-driver + xtask — populate the closure's EXACT locked versions through the real fetch edge (the rg ruling's aho-corasick 1.1.3-vs-1.1.5 refusal is the evidence; never a neighbor guess). This unblocks CORPUS-RG (the G6 launch corpus). Queued; do not start it this session.**

**Phase P9 authoring ratchet (this session, base `424650c`, 2026-12-13).** The maintainer authors **W40–W42** below as **Phase P9 (registry feature and version closure)** — grounded in this delivery's own named boundaries: the W36 resolution ruling named feature resolution and proc-macro crates as the W37+ boundaries a normal-dep closure still refuses, and the W39 CORPUS-RG closure ruling pins the same boundaries against ripgrep's real closure (pasted in `docs/STATUS.md`). The orders queue for the NEXT sessions: the W39 session executes W39 and does not start them. A later closure ruling may re-prioritize W40–W42 via a front-matter ratchet (a maintainer decision recorded here); earliest-in-plan order otherwise governs. `docs/STATUS.md`'s base sha advances to `424650c4a0a7aebb50f6ee20d918699ce025d433`.

### Phase P0 — Foundations (gate G0)

**W00 · Toolchain pin + Linux nightly CI · S · crate: workspace · deps: — · DONE (`61a2e1f`/`eb5ebbf`, 2026-12-07).** `rust-toolchain.toml` nightly-2026-12-06 + rustc-dev/llvm-tools; `ci.yml` fmt/clippy/allow-scan/tests/benches on ubuntu-latest.

**W01 · CI matrix: macOS arm64 + Linux x86-64 lanes; release workflow skeleton · S · deps: W00 · NOT-STARTED.**
Deliverables: `ci.yml` matrix `[ubuntu-latest, macos-14]` (arm64 runner label verified), both lanes run the full gates; `release.yml` skeleton building the universal macOS binary (`lipo`) + sha256.
Acceptance: both lanes green on a PR; `cargo test --workspace --all-features` passes on macOS in CI (cas platform paths included).
Control: none. Budget: none.

**W02 · `xtask` crate: corpus generator + bounds harness skeleton · M · deps: W00 · NOT-STARTED.**
Deliverables: `crates/xtask` (workspace member) with `corpus gen` (§4.3 params, deterministic seed) and `bounds [--check]` writing `perf/bounds.json` with INV-12 tuples; `CORPUS-50`/`CORPUS-300` generation reproducible byte-for-byte.
Acceptance: `cargo run -p xtask -- corpus gen --crates 50 --loc 10000 --fanin 3` twice ⇒ identical trees; `bounds --check` runs the cas benches and records them.
Control: planted non-determinism in gen ⇒ tree-hash mismatch test.

**G0 gate:** both CI lanes green; xtask corpus reproducible; bounds harness records. *Blocks: nothing downstream may claim a measured budget before G0.*

### Phase P1 — Storage (rows M0/M1, gate G1)

**W03 · cas core audit (row M0) · M · DONE (baseline audit).** Two-slot head, SegHeader/IndexEntry/SegFooter, flip commit, interpolation index, seal, compaction, `ReferenceModel`; DST 0 honest violations / planted skip-CRC caught; 0-syscall lookup; byte-identical reopen (`tests/m0_core.rs`).

**W04 · chunk tier + CoW restore ladder (row M1) · M · DONE (baseline audit).** FastCDC `cut`/`CHUNK_AVG`; `restore_record` clonefile/FICLONERANGE→hardlink→copy; exec-bit + mode-bit preservation (`m1_chunk_restore_du.rs`, `fix(restore) 6960a40`).

**W05 · `smelt du` CLI (row M1) · S · DONE (`32bc6c2`/`cbd2895`, 2026-12-07).** `crates/smelt/src/du.rs`, `m1_du_command.rs`, demo; shared clones counted once via extents/inode dedup.

**G1 gate (green at baseline):** dedup ratios reproduced on the worktree fixture; restore preserves exec bit across all four rungs; `du` fixture acceptance.

### Phase P2 — Real compiler path (row M2, gate G2)

**W06 · Worker pool + stock-LLVM build slice · L · DONE (`01a22e7`/`00a83c9`, 2026-12-07).** `smelt-driver` pool: `Command::spawn`×N, length-framed wire (`proto.rs`), unit DAG in dependency order, generation record, no-op path, crash recovery; `smelt build` drives it; CORPUS-2 compiles to real rlibs; VFS never reads source from disk (`m2_driver.rs`, `m2_build_why.rs`). Deviation noted: stock LLVM only (plugin = W11/W12).

**W07 · Real `FileLoader` VFS · M · DONE (baseline audit).** `rustc_span::source_map::FileLoader` impl boxed into `Config.file_loader`; reads recorded under `source` (`vfs.rs`).

**W08 · MetadataLoader bridge goes live · M · deps: W11 · IN-PROGRESS (trait real, unwired).**
Deliverables: the §2.3.4 bridge returned from `smelt-codegen`'s `metadata_loader()`; `get_rlib_metadata` serves CAS bytes in a real session; `deps` read-list group populated.
Acceptance: `cargo test -p smelt-driver --test m2_metadata_live` — a two-crate build with the plugin loaded serves liba's `.rmeta` from CAS (zero disk reads asserted by instrumentation), and `smelt why libb` shows the `deps` group.
Control: serve stale metadata bytes ⇒ refinement mismatch (INV-02).

**W09 · Incremental on RAM: diagnose the hang, enable by default · M · deps: W06 · IN-PROGRESS (disabled behind `SMELT_DRIVER_INCREMENTAL`).**
Deliverables: root-caused hang (documented in completion notes), `-Cincremental=<ram dir>` enabled by default, session-recycling invariant test (two sessions, fresh arenas, GlobalCtxt dropped).
Acceptance: `cargo test -p smelt-driver --test m2_incremental` — warm second session reuses the dep-graph (red-green counters), no hang under a 30 s watchdog; INV-08 test green.
Control: reuse arenas across sessions ⇒ detector fires. Budget: session re-entry ≤200 µs (CORPUS-50, recorded).

**W10a · `smelt why` CLI · S · DONE (`77d12a1`, 2026-12-07).** Recorded-read rerun explanations, group diffs.

**W10b · Compile identity from real MIR · M · deps: W11 · NOT-STARTED.**
Deliverables: `compile_key` derived from live `rustc_middle` normalized MIR (binding-index locals, callee interfaces, consts-by-value); `producer_id` = plugin version.
Acceptance: `cargo test -p smelt-codegen --test m2_identity` — comment/whitespace/rename edits of CORPUS-2 produce identical keys (INV-04); a body edit changes exactly the edited item's key.
Control: hash raw source ⇒ spurious-rebuild detector.

**W11 · `smelt-codegen` dylib skeleton + CAS handle + fallback record · M · deps: W06 · NOT-STARTED.**
Deliverables: new crate `crates/smelt-codegen` (workspace member), `__rustc_codegen_backend` entry, `SMELT_CAS` handle reopen (process-global Arc), `metadata_loader()` hook (enables W08), per-crate fallback record format in CAS.
Acceptance: `cargo test -p smelt-codegen --test m2_plugin_load` — rustc loads the dylib via `-Zcodegen-backend` on CORPUS-2; with an empty Forge subset every crate falls back to stock LLVM and the build still succeeds byte-identically to W06's output.
Control: drop the fallback record ⇒ coordinator must refuse to serve (INV-01).

**W12 · Forge `-O0` on the real MIR subset → Ingots · L (split a/b if >1.5×) · deps: W10b, W11 · NOT-STARTED.**
Deliverables: D-04 subset emitter wired to `codegen_crate`; Ingot records (§2.5.6) into CAS; GOT-trampoline spans reserved for cross-function calls.
Acceptance: `cargo test -p smelt-codegen --test m2_forge_real` — CORPUS-2's liba functions emit ingots whose code executes correctly when linked by the W16 image (interim: encoder-level execution test); unsupported item ⇒ whole-crate fallback fires (INV: §2.4.5); build-twice byte-identity.
Control: allocator-miss register-0 encoding (regression of `0e09073`) ⇒ verifier catches. Budget: emit ≤50 µs/fn p99 (CORPUS-50, recorded).

**W13 · Forge `-O2` pass pipeline on real MIR · M · deps: W12 · NOT-STARTED.**
Deliverables: inline, mem2reg, CSE/GVN, LICM, BCE over the same SSA; tier flag in `compile_key`.
Acceptance: `m2_forge_o2.rs` — release-tier output byte-identical across runs; pass pipeline preserves semantics on the subset corpus (differential vs `-O0` execution).
Control: disable BCE on a bounds-checked fixture ⇒ differential mismatch.

**W14 · Two-phase FE/CG scheduler · L · deps: W12 · NOT-STARTED.**
Deliverables: FE/CG node split, `crossbeam-deque` per-worker deques with tail stealing, QoS classes, jobserver token acquire/release around FE, `MADV_WILLNEED`/`MAP_POPULATE` pre-touch.
Acceptance: `cargo test -p smelt-driver --test m2_sched_real` — on CORPUS-50, `A.CG` overlaps `B.FE` (trace assertion); total FE threads never exceed P-core count (jobserver oracle); no global run-queue lock (structure test).
Control: gate `B.FE` on `A.CG` ⇒ cascade-latency regression detector. Budget: 50-crate cascade ≤8 ms (derived target, recorded on REF class).

**W15 · Row-M2 gate harness · M · deps: W08, W09, W10b, W12, W14 · NOT-STARTED.**
Deliverables: cross-worktree byte-identity test (same content, two checkout paths ⇒ identical artifacts); fallback-fires test with planted unsupported item; `smelt why` explains every rerun on CORPUS-50 edit fixtures.
Acceptance: `cargo run -p xtask -- gate g2` green.

**G2 gate:** `smelt build` on CORPUS-2 and CORPUS-50 through real workers with the plugin; cross-worktree byte-identity; per-crate LLVM fallback fires correctly; `smelt why` explains every rerun; W12/W14 budgets recorded.

### Phase P3 — Real image (row M3, gate G3)

**W16 · `smelt-image` crate: Linux dual-map + real ingot load + GOT execution · L · deps: W12 · NOT-STARTED.**
Deliverables: new crate `crates/smelt-image`; 2 GiB reservation per §2.5.1; memfd dual-map; zero-copy link of real CAS ingots (cast_ref, reloc stream, rodata/GOT append); execute a fixture function through the GOT.
Acceptance: `cargo test -p smelt-image --test m3_link_real` — 10,000 synthetic-but-real-format ingots link and execute; CORPUS-2's liba entry runs via GOT trampoline.
Control: skip a reloc ⇒ execution mismatch detector. Budget: link ≤1.2 ms serial / 10k fns (recorded).

**W17 · AArch64 patching + publish ordering on the real image · M · deps: W16 · NOT-STARTED.**
Deliverables: §2.5.3 encodings applied to real emitted code; icache invalidate + single release store + membarrier; hot-patch DST attached to the real image path.
Acceptance: `m3_publish.rs` — patch a running fixture's function, reader threads acquire the new code, `StaleBinding` planted control caught; patch ≤1 µs p99 (recorded).
Control: reorder store-before-icache ⇒ oracle catches (INV-09).

**W18 · macOS `mach_vm_remap` + signing/entitlements · L · deps: W16 · NOT-STARTED.**
Deliverables: RW alias via `mach_vm_remap`; `sys_icache_invalidate`; ad-hoc codesign with `dev.plist` (§2.5.2 steps); AMFI refusal reported honestly; macOS CI lane executes the fixture.
Acceptance: `m3_macos.rs` green on the macos-14 lane; hot-patch while another thread executes (no stall).
Control: skip codesign ⇒ spawn failure must be reported, not silently copied.

**W19 · x86-64 RIP-relative patching + lane · M · deps: W16 · NOT-STARTED.**
Deliverables: CALL rel32 / MOV RIP-relative encodings; Linux x86-64 lane runs the link+execute fixture.
Acceptance: `m3_x86_64.rs` green in CI.

**W20 · `smelt run`: cold + hot-reload loop · L · deps: W17, W18 · NOT-STARTED.**
Deliverables: `smelt run` cold path (load image, exec); watch→driver→codegen→image hot-patch loop; running child sees new code without restart.
Acceptance: `cargo run -p xtask -- gate g3` — `run` output == `build` output on CORPUS-2 fixture; edit a function body while running ⇒ new behavior observed in the child within the patch budget.
Control: publish without GOT release store ⇒ child must not see half-patched code (DST).

**W21 · Slot-overflow relayout + unwind/stackmap registration · M · deps: W20 · NOT-STARTED.**
Deliverables: §2.5.5 relayout on the real image; D-08 unwind formats registered before publish.
Acceptance: `m3_relayout.rs` — grow a function past its slot ⇒ relayout, GOT updated, execution correct; backtrace through a patched frame resolves.

**G3 gate:** hot-patch soundness DST green; `run` output == `build` output; patch/link budgets recorded on REF class; macOS + Linux lanes green. **Month target.**

### Phase P4 — Release & GC (row M4, gate G4)

**W22 · Release export: compact layout + `pwritev` cold · M · deps: W20 · NOT-STARTED.**
Deliverables: content-hash-order compact layout; one-kernel-pass cold write; executable produced from real ingots.
Acceptance: `m4_release.rs` — `smelt build --release` binary executes; build-twice byte-identity (INV-03).

**W23 · Incremental export: clone + changed pages + page rehash + content UUID · L · deps: W22 · NOT-STARTED.**
Deliverables: `clonefile(prev)` + pwrite changed pages; ad-hoc SHA-256/page code-signature rehash of changed pages only; D-09 content UUID.
Acceptance: `m4_incremental_export.rs` — second release after a 1-line edit rewrites only changed pages (page-write counter); signature verifies; UUID deterministic. Budget: incremental link 1–3 ms (recorded).
Control: rehash all pages ⇒ budget regression detector; skip rehash ⇒ codesign verify fails.

**W24 · `smelt gc` CLI + leases + compaction · M · deps: W22 · NOT-STARTED.**
Deliverables: §2.2.6 lease protocol; `smelt gc` roots/collect/reap; size-tiered compaction off the critical path.
Acceptance: `m4_gc_cli.rs` — live lease protects its roots (INV-10 control: drop a lease root ⇒ detector); retired segments reaped after grace; gc never blocks a concurrent build (latency assertion).

**W25 · Cross-host byte-identity gate · M · deps: W23 · NOT-STARTED.**
Deliverables: target-normalization rules (endianness, path stripping, UUID derivation) proven across macOS/Linux for identical inputs.
Acceptance: `cargo run -p xtask -- gate g4` — same CORPUS-2 inputs ⇒ identical release bytes on both CI lanes.

**G4 gate:** build-twice identity; cross-host identity; gc/lease safety; export budgets recorded.

### Phase P5 — Test selection & remote (row M5, gate G5)

**W26 · CodeId from tcx + postings + selection · L · deps: W12 · NOT-STARTED.**
Deliverables: behaviour identity from live types/dispatch reach; code→tests reverse index; selection = entered-code intersection.
Acceptance: `m5_selection.rs` — edit a leaf ⇒ exactly the reaching tests selected (planted over/under-invalidation controls, INV-02/04).

**W27 · Fork-server test execution + `smelt test` CLI · L · deps: W26, W20 · NOT-STARTED.**
Deliverables: one process per test via fork-server; parallel, timeouts, retries; stored verdict records keyed (base key, CodeIds, outside-reads); unchanged tests report stored verdicts.
Acceptance: `m5_test_cli.rs` — second run after a leaf edit reruns only affected tests; verdict determinism (same inputs ⇒ same stored verdict).
Control: skip outside-reads in the key ⇒ stale-verdict detector.

**W28 · Remote CAS: ed25519 statements + range index + sampled recompute · L · deps: W04 · NOT-STARTED.**
Deliverables: D-06 statement format (`ed25519-dalek` dep); verify-before-fetch; ~64 KiB range reads; 1% sampled recompute; machine-path scan; zstd cold tier.
Acceptance: `m5_remote.rs` — lying server caught by recompute (INV-11 control); unsigned statement refused before any byte fetch.

**G5 gate:** only affected tests rerun; remote hits verified by recompute; selection/exec budgets recorded.

### Phase P6 — Watch, speculation, bounds, launch (row M6, gate G6)

**W29 · Real watcher + certificate no-op path · M · deps: W20 · NOT-STARTED.**
Deliverables: kqueue `EVFILT_VNODE` (macOS) / inotify `IN_CLOSE_WRITE` (Linux) on the read-list; generation certificate; history-lost full-sweep rule.
Acceptance: `m6_watch.rs` — save ⇒ generation++ ⇒ next build sees delta; no-op build ≤0.5 ms p99 (REF class, recorded).

**W30 · Speculate-on-save + txn abort · M · deps: W29, W14 · NOT-STARTED.**
Deliverables: idle-worker speculation of the edited item; newer save cancels in-flight (CAS txn abort); command arrival finds FE done.
Acceptance: `m6_speculate.rs` — save-then-build latency shows FE already complete; cancel leaves no partial state (INV-05).

**W31 · Bounds harness full + launch checklist · L · deps: all · NOT-STARTED.**
Deliverables: every §4.1 row measured on CORPUS-RG/CORPUS-300 at REF-MAC within ±10%; forge baseline re-measured (D-09); README/demo/release workflow complete; `perf/bounds.json` published.
Acceptance: `cargo run -p xtask -- bounds --check` green; no-op ≤0.5 ms; warm edit ≤2 ms typical on CORPUS-RG.

### Phase P7 — Deferred execution halves (§3.1–§3.3, drift-fix orders W32–W34)

§3 names real behavior and assigns its execution to the driver; the sans-IO
keying cores (`smelt_cas::drive_rerun`, `drive_native`, `drive_sandbox`)
landed in `smelt-cas` but the real I/O edges (a spawned build-script
process, a real `cc` invocation, a real proc-macro dylib build) did not.
These orders close that gap via §0's "wrap the existing core, add the real
I/O edge" placement: execution in `smelt-driver`, graph ingestion in
`smelt`, storage/keying reuse `smelt-cas`. (The 2026-12-13 ratchet merged
the two `Phase P7` headers this file carried into the one below; the merged
per-order entries keep the frozen-snapshot wording the audit retains.)

**W32 · build-script execution half (§3.2) · M · crate: smelt-driver + smelt · deps: W06 · DONE (`06b274c`, 2026-12-11).**
Acceptance line (§3.2): "Run sandboxed; the files/env they declare
(`cargo:rerun-if-changed`, `cargo:rerun-if-env-changed`) are keyed. Outputs
cached by content. The script's `OUT_DIR` contents join the key of the
crate that reads them." + "the driver's job."
Deliverables: `crates/smelt-driver/src/build_script.rs` compiles the real
`build.rs` to a host binary through a worker, spawns it as a real sandboxed
process (restricted env, captured stdout), parses the `cargo:` directives,
feeds `smelt_cas::drive_rerun` as the decision layer, stores the `OUT_DIR`
contents in the CAS, and joins the `OUT_DIR` digest into the reader's key
(`Group::Source`). The worker wire carries a per-job env (proto v3) so
`env!("OUT_DIR")`/`include!` resolve through the CAS VFS; wired into
`run_build` (pool.rs). Acceptance:
`crates/smelt-driver/tests/m7_build_script.rs` — a fixture workspace whose
`build.rs` writes `$OUT_DIR/gen.rs` and declares `cargo:rerun-if-changed=
input.txt` builds through a real spawned process; the reader includes the
generated file; second build is a no-op (script not re-run); editing
`input.txt` reruns + rebuilds the reader; editing a non-declared file does
neither; INV-01 control: dropping the `OUT_DIR` join is detected
(`RerunViolation::UnjoinedOutDir`). Example: `examples/build_script_demo.rs`.

**W33 · `cc` native objects (§3.3) · L · crate: smelt-driver · deps: W32 · DONE (2026-12-12; landed in code after the 2026-12-11 ratchet — the per-order lines are the frozen pre-landing snapshot).**
Acceptance line (§3.3): "Native object compilations are content-addressed in
the same CAS … keyed by compiler + flags + source content. Cross-filesystem
restores copy (no hardlink) for mutable objects." + "The `cc` invocation
itself is the driver's job."
Deliverables: a `CC` wrapper shim the driver injects into the
build-script env (`CC=<shim>`, the driver's `cc-shim` subcommand); the shim records the real `cc` invocation
(compiler id, flags in invocation order, source content), keys via
`smelt_cas::drive_native`/`native_key`, stores the `.o` in the CAS, restores
by content (cross-fs copy, never hardlink). **Completion note (2026-12-12):**
the acceptance fixture now uses the *real* `cc` crate (vendored under
`vendor/cc_vendor`, pinned cc 1.14.0 + shlex + find-msvc-tools, resolved
offline as path deps); the shim routes non-compile invocations
(`--version` queries, `-E`/`-c`-without-`-o` flag probes) through to the
real compiler verbatim (`route_cc_argv`, `ShimRun::Passthrough` — exit
status propagated, stdio inherited), because the landed parse-or-error path
killed every real-cc build at tool detection; the §3.2 build-script compile
gained its build-dependency slice (`resolve_build_deps`/`compile_build_dep`
— vendored path deps compile to host rlibs through real workers,
`-C metadata` disambiguating the sysroot's own `shlex` rmeta,
`--extern` + `-L dependency` binding them into the script compile) and its
sandbox whitelist carries the cargo target facts (`TARGET`/`HOST`/
`OPT_LEVEL`/`DEBUG`) the real `cc` crate reads. Acceptance:
`crates/smelt-driver/tests/m7_cc_native.rs` — a fixture crate using the
`cc` build dependency compiles a `.c` into a CAS-keyed `.o` linked into the
rlib; second build reuses by key; edit `.c` ⇒ recompile; change a flag ⇒
recompile; cross-filesystem restore copies (no hardlink); planted control:
omit flags from the key ⇒ wrong-object detector. The `drive_native` core
and `Tag::NativeObject`/`Method::Copy` are in place to wrap. The §3.2
build-dep slice's registry half (version-only, non-path build
dependencies — the lock's pinned registry rows resolved against the local
cargo registry cache, refused never guessed) landed with it
(`7c896fe`–`a330d1f`, `decide_registry_source`); acceptance
`tests/m7_registry_build_dep.rs` (5 tests), demo
`examples/registry_build_dep_demo.rs`.

**W34 · proc-macro honest host path (§3.1) · L · crate: smelt-driver · deps: W32, W33 · DONE (2026-12-12).**
Acceptance line (§3.1): "A proc-macro the backend can't build falls back to
stock rustc." + "Every read they perform is recorded and becomes part of the
result's key."
Deliverables: build the proc-macro crate as a host proc-macro dylib via
stock rustc through the worker, key it by content + recorded reads via
`smelt_cas::drive_sandbox`, pass `--extern` to dependent sessions, record
reads under `Group::Source`/`Env`; a manifest-reading macro ⇒ checkout-local
key. The Wasmtime/micro-VM sandbox ideal (§3.1) remains deferred research —
the tractable slice is the stock-rustc host dylib path. **Completion note
(2026-12-12 — the §3.1 checkout-local clause went live in the real path):**
the driver's proc-macro pass classified manifest readers only in the oracle
(`loads_manifest_reader` hardcoded `false`, the checkout key a sentinel); it
now derives the flag from the compile's recorded read-list
(`proc_macro.rs::manifest_reader` — the manifest's content key appears in
the `Source` reads when the macro `include_str!`s it), threads the real
checkout identity (`checkout_key` over the canonical workspace root)
through `ProcMacroExec`, keys both the reuse gate and the stored expansion
through one `drive_sandbox` decision, and reports
`ProcMacroOutcome.checkout_local`; the compile job registers the manifest
beside the source and the loader's lookup normalizes `..`/`.` lexically so
a relative include resolves through the CAS (`vfs.rs::normalize`).
Byte-identical checkouts of a manifest-reading macro now derive distinct
expansion keys while a plain macro stays content-only reusable
(`a_manifest_reading_macro_keys_checkout_local_a_plain_macro_stays_content_only`,
red→green); `benches/proc_macro.rs` carries the checkout-local decide row
and `examples/proc_macro_demo.rs` walks the clause. Acceptance:
`crates/smelt-driver/tests/m7_proc_macro.rs` — a fixture workspace with a
derive proc-macro crate + consumer builds through real workers; second
build no-op; edit macro body ⇒ consumer rebuilds; planted control: drop a
macro read from the key ⇒ stale-expansion detector. The `drive_sandbox`
core and `FallbackRecord` are in place to wrap.

**W09/W31 warm-edit fold-transient completion note (`06b274c`, 2026-12-11).** Root cause: the reuse decision (`sched.rs::reuse_is_clean`) required the on-disk rlib's content key to match the recorded key (`Key::of(disk) == recorded`); this nightly's `rustc` emits rlibs whose bytes vary across compiles of identical input (a per-session metadata nonce), so a sibling that did not recompile still failed the match and rebuilt — the "spurious same-layer reds at corpus scale" the `warmup_anomalies` field counted and the warm-edit probe refused on. Fix: `reuse_is_clean` now keys on the read-list (§3.6 INV-01: a value is valid by its key *or* its read-list) and checks the rlib's existence, not its content key. Result: a leaf body edit on a fanin-3 corpus rebuilds exactly the leaf (`a_fanin_three_leaf_edit_rebuilds_exactly_the_leaf`); the warm-edit row records (`xtask bounds --warm-edit`); `m2_driver`'s no-op path (which failed on the clean baseline) is repaired; byte-identity (`m2_gate_identity`) holds. REF-MAC and CORPUS-50 launch-gate numbers remain not-run in this sandbox (§0 environment honesty).

**G6 gate (launch):** every bound measured within 10% on REF-MAC; no-op ≤0.5 ms; warm edit ≤2 ms on the target corpus; cross-host identity; zero-telemetry/local-only posture documented.

### Phase P8 — Real-world source model (authored at base `e94d68e`, 2026-12-13)

**Phase P8 execution ratchet (this session, base `3baaf722`, 2026-12-13).** W37 and W38 executed at base `3baaf722`: W37 landed the bin-target vertical slice through the real CLI and worker seams and the plugin-default decision (the maintainer ruling recorded in `crates/smelt/src/build.rs`'s module doc: `smelt build` loads the plugin by default, `--no-plugin` escapes, the stock fallback is recorded, never silent); W38's measurement-first pass surfaced and fixed a pre-existing mid-flight-probe bug (length-only stability committed torn metadata; dependents then carried two SVHs of one crate name — rustc's `StableCrateId` collision) and landed the all-P pool shaping on the recorded rows. The per-order lines below stay the authored snapshot; `docs/STATUS.md` is the live truth. W39 queues for the next session.

**Phase P8 execution ratchet (this session, base `424650c`, 2026-12-13).** W39 executed at base `424650c`: the warm-edit row records on CORPUS-50 (both variants — the stock row and the plugin-path row, the latter through the CLI's own locator with the plugin-run evidence REQUIRED by the row: a `plugin:None` row relabeled "plugin" is forbidden), the INV-04 granularity refusal never records a breach as a number, and the `POLL_TICK` measurement (sched.rs:88, 2 ms) drove the cadence decision from a measured dev-class row (the instrumentation rides `SchedTrace::poll_commits`; the decision and its numbers are in `docs/STATUS.md`). REF-MAC/D-09/cross-host stay not-run; the one-command measurement kit for the maintainer's Mac landed (`xtask ref-kit`, the runner class detected, never claimed). The gate debt from the prior delivery is cleared — and the clearing surfaced THREE real engine bugs the debt's unverified tail had masked, all fixed on this tree: (1) the W38 all-P pool shape deadlocked the drive loop at `workers` past the core budget (the blocking `jobserver.acquire` wedged the dispatch round; the fix is the cap-honoring `try_acquire` dispatch the smelt-cas core already carried); (2) the same session's standalone `.rmeta` and rlib carry DIFFERENT SVHs (codegen's symbol CRCs), so a stock session resolving a dependency from the mid-flight metadata container desynced from one resolving the real rlib — rustc's `colliding StableCrateId values` at width ≥ 2, and the W37 cross-checkout byte-identity rows failing (the fix: the no-plugin FE gate waits for the dependencies' CG — the module doc's own pre-R1 rule); (3) the joint FE session's own rlib raced the CG re-invocation's at the same artifact path (the fix: the no-plugin FE emits metadata only — the CG is the sole rlib writer). The m8_small_host_shape cold row, the m8_bin_targets bin-slice, and the m8_multi_file_sources cross-checkout rows are the regression controls: each failed before the fixes, each is green after. The m2_sched_real witness (the plugin flow) is unchanged and green.

The build path so far reads ONE `<package>/src/lib.rs` per unit
(`pool.rs::ingest_sources`), schedules workspace lib units, hardcodes
`--edition=2021` in the rustc argv, and resolves no registry sources on the
normal build path — `decide_registry_source` rides only the build-script
pre-pass, which is exactly why `xtask bounds`' `corpus_external_closure`
ruled CORPUS-RG not-run. These orders wire the existing substrates — the
CAS VFS (`CasFileLoader`), the per-file read-lists, the W32 `OUT_DIR` join,
and the registry resolver — into a real-world source model. They are
authored by the maintainer into §5 at base `e94d68e`; the per-order lines
below are the authored snapshot (the acceptance lines verbatim from the
authoring), and `docs/STATUS.md` is the live truth.

**W35 · Multi-file crate sources + per-manifest edition · L · crates: smelt-driver (pool.rs ingest/argv) + smelt-cas (ingest.rs manifest parsing) · deps: W06, W32.**
Deliverables: ingest each package's full src/ tree (and `[lib] path` overrides) into the shared arena under canonical checkout-relative names; the VFS serves `mod foo;` / `#[path]` / `include!` resolution from the CAS; the unit's Source read-list covers every file; parse `edition` from the manifest (2015/2018/2021/2024, default 2015 per cargo) and fold it into the unit key and rustc argv.
Acceptance: a multi-file fixture workspace (mod tree + #[path] + include_str!, mixed editions) builds through real workers; second build no-op; editing ONE module rebuilds exactly its crate (INV-04); cross-checkout byte identity holds (gate g2 shape); planted control: dropping a module file from the read-list is detected as a stale-output violation.

**W36 · Registry closure for normal dependencies · L · crates: smelt-driver (pool.rs + reuse of build_script.rs resolver) + xtask (bounds.rs ruling) · deps: W35, the registry build-dep half (7c896fe–a330d1f).**
Deliverables: schedule() admits external lib units; ingest_sources resolves their trees via decide_registry_source against the local cargo registry cache (recursive closure, version-pinned, honest refusal when the cache lacks the exact version — never vendored guesses, never network). Flip corpus_external_closure from a blanket not-run to a real resolution attempt: CORPUS-RG records `resolved` or the precise refusing package/version.
Acceptance: a fixture workspace whose lock pins real registry crates (fixture cache layout, as m7_registry_build_dep.rs does) builds cold, no-ops warm, and rebuilds exactly the edited unit; a cache-miss refuses with the package named; planted control: serving a neighboring version is detected. Run `xtask corpus rg` + the closure ruling and record honestly what still refuses (bins, proc-macros, features are W37+/known boundaries — name them, do not fake them).

**W37 · Bin targets + `smelt build` plugin default · L · smelt + smelt-driver: ingest/compile bin units through the stock path; `smelt run` executes the real binary cold; decide and document whether `smelt build` loads the plugin by default (build.rs:78 currently plugin: None — run/test/release do load it).**

**W38 · Small-host pool shape + overlap perf · M · smelt-driver: joint/no-plugin builds leave E-class slots idle (pool.rs:186) — a 2-core box builds with one worker. Measure first (INV-12 dev rows), then all-P shaping or FE-on-E fallback when no CG phase exists; re-pin the W14 witness at workers: 2 if it holds.**

**W39 · Warm-edit measurement scale-up · M · xtask: record the §4.1 warm-edit row on CORPUS-50 (not only CORPUS-9-DEV) and a plugin-path variant (probe_warm_edit currently plugin: None); measure POLL_TICK (sched.rs:88, 2 ms) against the FE-boundary commit latency before changing it. REF-MAC/D-09/cross-host numbers stay not-run: prepare a one-command measurement kit for the maintainer's Mac, claim nothing (§0, INV-12).**

**Phase P9 in-progress ratchet (this session, base `7aa8902`, 2026-12-16).** W50's first two nouns are landed as a slice (docs/STATUS.md carries the IN-PROGRESS row): NOUN A instrumented the warm session's incremental load path (the session clock rows on the wire's existing timings; the diagnosis decomposed the warm cycle and named the measured-dominant O(all-bodies) term — the backend's evidence re-derivation at 54 µs/body-class, while the save half of the campaign's load+save pair measured 2.43 µs/body and the red-green reuse beat the cold front-end span) and NOUN B landed the plan's third named approach — selective dep-node retention (only dirty subgraph loaded) — at the engine's evidence layer (the compile-keyed prior-record retention in `crate_ingots_with`; the warm edited cycle derives 1 body and retains 6145, full coverage preserved). The row stays IN-PROGRESS: the CORPUS-50/CORPUS-RG before/after INV-12 legs, the detector 10/10 re-proof, and the full-suite/bench completion are the named remainder. The authored P9 snapshot below stands unchanged.

**Phase P9 in-progress ratchet (this session, base `f7e7a82`, 2026-12-16, second pass).** The W50 slice's lost instrument is restored and the NOUN C legs ran where the engine's subsets allow: the session clock module (declared by the committed `f7e7a82`, lost untracked) is back with the open/walk split (`prior_store_open`, `retention_walk`), the CG stock re-invocation emits its own `.rmeta` (the mixed-generation E0460 the CORPUS-50 plugin leg surfaced — the attempt's stale metadata shadowed the fresh rlib in every `-L` walk), the phantom implicit-lib removal generalized past `len() == 1` (ripgrep's declared bin+test beside the parser's default — the W49 row's probe shape, re-landed with committed code), and the corpus snapshot carries symlinks. Evidence: the CORPUS-50 §4.3 rows on BOTH commits (before stock p50 1 410 329 µs / after stock 1 382 405; after plugin 3 276 946 with 0/20 Forge coverage — the generated leaf's `checked_add` bodies sit outside the D-04 v1 subset), the detector pair 10/10, the retention record cold 6146/0 → warm 1/6145. The CORPUS-RG legs and the FULL suite/bench/clippy confirmations stay the named remainder. The authored P9 snapshot below stands unchanged.

### Phase P9 — Registry feature and version closure (authored at base `424650c`, 2026-12-13)

**W40 · Feature resolution · L · smelt-cas ingest + smelt-driver: cargo features beyond first-order folding (default/optional/feature unification across the closure, per-unit feature keys). The named W37+ boundary. Acceptance: a fixture closure with optional/default features builds cold, no-ops warm, and a feature flip rebuilds exactly its reach.**

**W41 · Multi-version registry closure · L · smelt-driver: lift the one-name-per-build refusal — semver-incompatible duplicates resolve with -C metadata disambiguation (the W33 build-dep precedent). Acceptance: a fixture pinning two versions of one crate builds; the neighbor-version planted control still refuses a wrong-version serve.**

**W42 · Registry proc-macro crates · L · smelt-driver: registry-sourced proc-macro crates build as host dylibs through the W34 path and join the consumer's --extern. The named W37+ boundary. Acceptance: a fixture closure with a registry proc-macro builds; edit macro body ⇒ consumer rebuilds; the checkout-local key clause holds.**

**W48 · Real serde_derive BUILD through the registry closure · L · smelt-driver (+ smelt-cas ingest if the closure shape requires it) — "serde_derive's own registry deps (syn/quote/proc-macro2) and multi-file macro trees need further --extern join into the macro job. Extend the W47 transitive-deps path to resolve + pass --extern for serde_derive's OWN registry dependencies (recursively, via the W36/W44 pinned-cache resolution), and ingest multi-file proc-macro source trees for the transitive closure (reusing the W35/W47 infrastructure). Acceptance: a fixture closure whose root is serde_derive (pinned version, registry-sourced) builds cold through real workers; the consumer invokes serde_derive's derive macro successfully; edit serde_derive's body ⇒ consumer rebuilds; the checkout-local clause holds; planted control: dropping a transitive dep's --extern fires a compile-fail detector."**

**W49 · CORPUS-RG end-to-end BUILD + warm-edit measurement · L · xtask + smelt-driver — "with W40/W41/W42/W47/W48 landed, the rg closure should BUILD end-to-end. Run `xtask corpus rg` + `bounds --rg-dir` and record the ruling as resolved (or name the next precise boundary). Then run the W46 per-cycle warm-edit probe on CORPUS-RG (the launch-gate corpus) and record the INV-12 row." Acceptance: CORPUS-RG builds cold; the warm-edit per-cycle row recorded on CORPUS-RG; the §8 decode floor honestly named.**

**W50 · Engine-side warm-load reduction · L · smelt-driver + smelt-cas — "the W47 campaign proved the warm<cold pair is structurally contention-fragile because rustc's incremental load+save grows ~28 µs/body — faster than the typeck it saves. Reduce the warm session's incremental load overhead via lazy query-cache materialization, mmap'd dep-graph persistence, or selective dep-node retention (only dirty subgraph loaded). Before/after per-cycle INV-12 rows on CORPUS-50 and CORPUS-RG; the warm<cold margin must grow structurally (not via fixture tuning); the warm<lost detector pair does not regress."**

**W51 · D-04 subset v2 — overflow-checked integer arithmetic on the real MIR path · L · crates: smelt-codegen (forge.rs emitter, backend.rs, identity.rs) + smelt-cas (the Forge SSA/inst/encoder core) · deps: W12, W46.**
Plan ground: §2.4.3 "The subset grows by explicit sub-orders, never silently"; D-04; R5. Measured residual: the W45/W50 CORPUS-50 plugin warm row records 0/20 Forge coverage at DEFAULT dev flags — "the generated leaf's checked_add bodies refuse the D-04 v1 subset" — while the `-Cdebug-assertions=no` arm covers 2/2 (the W45 precedent). The refusal site is forge.rs::emit_rvalue's BinOp arm (only Add/Sub/Mul/Lt encode; the reason string literally says "overflow-checked arithmetic grows by explicit sub-orders"), emit_terminator's Assert arm (only AssertKind::BoundsCheck), define()/emit_operand() (projected/tuple places refuse), and SetDiscriminant.
Acceptance: the CORPUS-50 default-dev-flags plugin warm-edit row's Forge coverage flips from 0/20 to >0 (the edited leaf's bodies emit ingots through the REAL -Zcodegen-backend plugin, not a mirror); differential execution vs stock is value-identical on the covered bodies; the overflow edge is encoded honestly (no silent wrapping — a planted wrapping-instead-of-checked encoding is caught by the differential/verifier control); INV-04 granularity (comment/whitespace/rename compile nothing; a body edit changes exactly its key) and build-twice byte-identity hold; the W46 covered-emit record (handle.rs::record_covered_emit, Tag::CoveredEmit) lands for the covered crate; fallback stays honest for every still-uncovered shape. The compile-identity/CodeId derivation (identity.rs) must normalize the new MIR shapes so the covered-emit vouch keys correctly.
Slice map (vertical, each ends in observable end-to-end behavior through the real plugin; declare it in the PR body; complete slice 1 fully): (1) checked Add/Sub/Mul + the overflow Assert edge lower to Forge insts and a fixture crate's bodies emit ingots that execute value-correctly via the W16 image link path, planted control fires; (2) the corpus generator's exact leaf shape covers and the CORPUS-50 plugin warm row records >0/20 with INV-04 clean. If slice 1 reveals the panic-message call path is oversized, encode the overflow edge as the core's trap guard (the Unreachable arm's BRK/UD2 precedent) and NAME the deviation from stock panic-message semantics in the PR body as a maintainer-review item — never silently wrap.

**W52 · The covered leaf rides W46's artifact-of-record at corpus scale · M · smelt-driver (pool.rs link_crate_ingots / covered-emit consume) + smelt-codegen + xtask · deps: W51. ONLY if W51 is green end-to-end AND W52 has real wiring substance (not merely a measurement around an auto-engaged path).**
Acceptance: for the now-covered CORPUS-50 leaf, the stock CG re-invocation is eliminated (the linked ingot is the artifact of record, W46's path), and a before/after per-cycle INV-12 plugin warm-edit row on CORPUS-50 shows the wall dropping toward the §4.1 order (the FE/decode floor R4 remains the named honest residual). If W46's path already engages automatically, the order's substance is the identity/binding-table wiring the new MIR shapes demand + the corpus-scale covered-unit acceptance test; if there is no real wiring left, DEFER W52 and report — do not ship a tests-only milestone.

---

## §6 CI & toolchain policy

| Lane | Runner | Runs | Status |
| --- | --- | --- | --- |
| linux-nightly | ubuntu-latest | fmt, clippy pedantic `-D warnings`, allow-scan, tests `--all-features`, benches | live (W00) |
| macos-arm64-nightly | macos-14 (arm64) | same gates + macOS platform paths | W01 |
| linux-x86-64 | ubuntu-latest | image x86-64 fixtures | W19 |
| release | macos-14 | universal binary (`lipo`), sha256, extension-free artifacts | W01 skeleton (the §4.3 bounds-evidence attachment rides the REF-class gate, per the workflow header — not this lane) |

Toolchain: pinned by date in `rust-toolchain.toml` (`nightly-2026-12-06`, components `rustc-dev`, `rustfmt`, `clippy`, `llvm-tools-preview`). **Bump policy (D-01):** at most monthly, via an explicit drift-fix order that runs the full matrix and notes `rustc_private` API deltas (e.g. the `-Zincremental`→`-Cincremental` move); never bump mid-order. Unsafe policy: `unsafe` confined to syscall/encoding modules with `SAFETY` comments; lock-free structures come from `crossbeam` (D-10); miri/loom where the platform allows.

---

## §7 Decisions register

| ID | Question | Decision | Revisit trigger |
| --- | --- | --- | --- |
| D-01 | Nightly pin cadence | Date-pinned; monthly bump order | rustc_private breakage |
| D-02 | Worker wire | Length-framed decimal-line records over stdin/stdout (canonized `proto.rs`); handshake version byte | perf shows pipe overhead >100 µs/job |
| D-03 | Plugin CAS handle | `SMELT_CAS` env → reopened mapping, process-global Arc | multi-store support |
| D-04 | Forge MIR subset v1 | §2.4.3 list; per-crate fallback granularity | coverage telemetry from fallback records |
| D-05 | GC grace period | 60 s default, watermark 1.0/0.8 | long-running readers fault |
| D-06 | Remote statement crypto | ed25519 (`ed25519-dalek`); keyed-BLAKE3 MAC is same-host only | multi-server federation |
| D-07 | Incremental backing | RAM directory (`-Cincremental`), not memfd-file (directory interface) | rustc gains file-backed incremental |
| D-08 | Unwind formats | Linux `.eh_frame`/`__register_frame`; macOS `__unwind_info` | peregrine emits its own |
| D-09 | Content UUID / forge baseline | UUID = BLAKE3("smelt image 1", keys, layout)[0..16]; forge 4.13 s re-measured on REF runner, pinned rev | baseline dispute |
| D-10 | Chase-Lev deques | `crossbeam-deque` (unsafe stays out of smelt crates) | measured steal overhead |

---

## §8 Risk register & honest boundaries

- **R1 rustc_private drift** — mitigated by D-01 pin + bump order; the seam set is public but nightly-only.
- **R2 incremental hang** — live at baseline; W09 owns diagnosis; sessions run without incremental until fixed (honest, tracked, env-gated).
- **R3 macOS AMFI/JIT** — entitlement path may refuse on future macOS; W18 spikes early; refusal is reported, never silently worked around.
- **R4 rmeta decode floor** — §1.2; unremovable without the deleted fork; budgets account for it.
- **R5 Forge coverage long tail** — fallback keeps correctness; subset grows by orders, never silently.
- **R6 budget honesty** — sandbox numbers are development-class; launch gates require REF-MAC (INV-12).
- **R7 remote trust** — sampled recompute is probabilistic; share is tunable (D-06), statement verified before fetch always.

**The two honest boundaries, restated:** (1) zero-decode `.rmeta` is not achievable via public traits — `MetadataLoader` gives zero-I/O bytes, the `CStore` decode (~0.5–1.5 ms) is inherent to stock rustc; (2) <2 ms warm edit is guaranteed for typical edits, bounded by floor #1 for pathological std-heavy crates. Everything the architecture controls (codegen + publish) is ~50 µs.

---

## Appendix A — Baseline audit at `eb5ebbf` (2026-12-07)

| Row | Verdict | Evidence | Effort-weighted % |
| --- | --- | --- | --- |
| M0 | done | cas `engine/segment/index/crc/model`, `m0_core.rs`, DST | 100 |
| M1 | done | `chunk/restore/du.rs`, `m1_du_command.rs`, CLI demo | 100 |
| M2 | partial | `pool.rs`/`worker.rs`/`vfs.rs` real (rlibs, no-op, recovery); `metadata.rs` trait real, unwired; incremental disabled (hang); no plugin/Forge-on-MIR/scheduler | ~45 |
| M3 | cores | cas `image.rs` + Linux memfd dual-map; no crate/run/macOS | ~15 |
| M4 | cores | release/gc cores; no real-artifact export, no gc CLI | ~20 |
| M5 | cores | remote/testsel cores; no processes, no ed25519 | ~10 |
| M6 | cores | watch/speculate/bounds cores; no CLI, no measured bounds | ~10 |
| Cross | partial | nightly pin + Linux CI; no macOS/x86-64 lanes, no release workflow | ~50 |

**Overall ≈ 30% of total engineering.** Product framing: real rlibs from real workers exist; no executable, run, hot-patch, or plugin yet. Reusable assets: 16.8k LOC cas (storage + decision cores), 2.0k LOC driver, 0.7k LOC CLI.

## Appendix B — v1.0 → v2.0 changelog

Added: §0 agent protocol (real-vs-core norm, crate placement, anti-knob, sizing/splits, STOP, DoD); §2.1 CLI contract; §2.2.6 leases; §2.3.1 worker wire (canonized); §2.4.1 plugin entry + handle; §2.4.3 MIR subset; §2.5.2 signing steps; §2.5.6 unwind/UUID decisions; §3.6 invariant IDs INV-07..12; §4.3 measurement protocol + corpora; §5 32 sized orders + 7 gates + baseline statuses; §6 CI matrix + bump policy; §7 decisions; §8 risks. Corrected: `-Zincremental`→`-Cincremental`; `run_compiler`→`compiler_entrypoint` driving form; memfd-directory impossability (D-07); remote MAC≠signature (D-06). Preserved: all v1.0 section numbers, byte layouts, encodings, budgets, floors — existing module citations remain valid.

## Appendix C — Glossary

CORE (sans-IO decision core) · REAL (external-interface-exercising deliverable) · ROW (M0–M6) · ORDER (W00–W31) · GATE (G0–G6) · FE/CG (front-end/codegen nodes) · Ingot (content-keyed code record) · GOT (global offset table, the single publish point) · REF-MAC/REF-LNX (hardware classes) · CORPUS-2/50/300/RG (§4.3) · DST (deterministic simulation testing) · planted-bug control (a mutation the oracle must catch).

**Phase P3 verification ratchet (this session, base `78435567b6cf831e8a9fb384cd66241f6578ed07`, 2026-12-23).** The W14/R1 overlap witness restored PARTIALLY on the delivered tree, honestly: the full-workspace gate leg (744 tests ok, run to completion — the W57 row's named not-run item retired) surfaced `m2_sched_real`'s witness red (`overlaps: []`), solo-reproduced at full speed (129.28 s cascade), and one root cause sat in the HARNESS: the `plugin: None` shape rides the flow the W38 desync fix deliberately re-gated — a joint session is the unit's whole compile, its FE gate waits for the dependencies' rlibs, and the joint CG run copies the FE window with commit = the harvest instant, so the audit's `fe_start < dep.cg_commit` overlap can never exist there by construction. The witness now rides the REAL two-phase plugin flow (the loaded `-Zcodegen-backend` dylib the harness previously built and discarded); the engine needed no change for that seam. The rerun on the restored harness recorded HONESTLY: `overlaps: []` persists on the plugin flow at this 2-vCPU class (128.26 s, the edge-rule audit clean, 50 honest fallback records) — the remaining gap (the mid-flight metadata-commit boundary not opening the overlap window here) is engine-side ground named for the next session, never relabeled. The queue beyond stays exactly as the W57 ratchet closed it (the next engine order needs maintainer authoring; nothing invented past the row). The per-order lines below stay the authored snapshot; `docs/STATUS.md` is the live truth.
**Phase P13 execution ratchet (this session, base `b08f0ef`, 2026-12-23).** The W14-witness-restoration row's named engine-side ground is executed and the row closes GREEN: the PARTIAL row's suspect (the `try_commit_metadata` stability probe) is CLEARED by evidence — a 12-unit plugin-flow diagnostic journaled every metadata commit at the POLL boundary (6–12 ms latencies, the edge-rule audit clean) — and the REAL gap was the trace, not the scheduler: the D-04 subset's growth (W51/W54/W56/W57) now covers the corpus generator's whole op set (`*`, `+`, `^`), so every CORPUS-50 attempt emits (2499–2500 ingots/crate, 50/50) and closes covered-done at the wave end, the stock re-invocation never runs, and the covered close — the coordinator's own ingot link, real CG-half work — left NO trace row: the `A.CG ∥ B.FE` overlap loop had no dependency CG commit to read and `overlaps: []` was structural on a flow whose edge rule held. The fix is the trace-row seam the §2.3.6 lifecycle implies: `harvest_covered_unit` (`crates/smelt-driver/src/sched.rs`) stamps the covered close as the unit's CG run (`Phase::Cg`, `dispatched: false` — the `resolve_reuse` row vocabulary, the link's real span), so the CG half exists in the trace whatever path settles it; the edge-rule checks read dispatched rows and are untouched, the wrong-edge planted control keeps its teeth, and the pinned CORPUS-50 acceptance rides the real `-Zcodegen-backend` flow RED→GREEN (128.04 s solo red at `overlaps: []` → 3/3 green at 124.62 s, `100 runs, 141 overlapping pairs` — every edge — warm no-op 170.5 ms, INV-12 dev-class tuples recorded, REF-class budgets gate nothing). Micro-debt: `unwind.rs`'s discarded `__register_frame` block value fixed (`02bdb7d`'s residual), `resolve_covered_pending` back under the 100-line shape (`flip_covered_to_stock` extracted), the witness harness's stale pool-shape and stock-CG narration re-written to the covered-flow reality (the plan's quoted acceptance line verbatim). Gates: fmt green, clippy pedantic ZERO (`-W clippy::pedantic` — the W56 spelling note carries), allow-scan empty, the workspace test + bench legs run; the standing not-run set (AArch64 execution, REF classes, cross-host, macOS, the `#[ignore]`-gated corpus legs, the warm<cold residual) is unchanged. The per-order lines above stay the authored snapshot; `docs/STATUS.md` is the live truth.

**Phase P14 authoring + execution ratchet (this session, 2026-12-24 — W58: per-function backend mixing, D-04 v6).** The maintainer authors **W58** as the competitor-response order: the brainstorm's S1 clause ("kill per-crate fallback granularity … make backend mixing per-function behind a unified ABI contract: Forge-tier for the hot patchable subset, LLVM (or Cranelift) for everything else, linked through the GOT so cross-backend calls are just indirect calls"). **W58 · Per-function backend mixing · L · smelt-codegen (forge.rs per-body emit, backend.rs mixed telemetry) + smelt-cas (Tag::MixedEmit / MixedEmitRecord / mixed_emit_key / mixed_emit_count_key, Image::reserve_extern_targets + the pending x86-64 call patch) + smelt-image (link_crate_ingots_mixed) + xtask (the mixed coverage clause) · deps: W51/W57.** Acceptance: a crate with one covered body and one refused body emits the covered ingot(s), publishes the partial index and the identity-keyed mixed record (refused symbol + reason), keeps the stock rlib (the LLVM tier compiled the refused body), and executes a covered Forge body calling the LLVM-compiled body through the GOT after the mixed link reserves the target and the executor binds it (value-identical to the stock algorithm); a fully covered crate keeps the W46 covered-done gate and a fully refused crate keeps the whole-crate fallback; INV-03 determinism, INV-04 granularity, build-twice byte-identity hold. **Execution:** the emitter lowers each body independently (`CrateEmit { ingots, refused, retained, derived }`; `crate_ingots_with` keeps the all-or-nothing contract by returning the first refusal as `Err`); the plugin writes the partial index + `Tag::MixedEmit` (identity content key, covered count, refused bodies sorted by symbol) and the mixed diagnostic; `Image::link` patches a pending extern x86-64 direct call through its GOT entry (`CALL [RIP+disp32]`) and `link_crate_ingots_mixed` pre-reserves every unbound GOT-routed call target (`RelocKind::is_got_call`: Bl/AdrpLdrGot/GotIndirectCall/RipRel) and reports the sorted `externs`; the xtask coverage clause reads the mixed counter beside the ingot-write/fallback counters so a partial cycle is never relabeled as full coverage. Acceptance green: `m9_w58_mixed_backend` 3/3 (the mixed telemetry leg, the executed Forge→LLVM GOT call returning 19, the full-coverage/full-refusal regression controls) and `m9_w58_mixed_link` 4/4 (the record round-trip/determinism, the pending-extern reserve + bind, the rodata-never-reserves control). The x86-64 pending-call encoding is pinned by the same test suite's `Image::link` path; the AArch64 lane is the executed one on this host.

**Phase P15 authoring + execution ratchet (this session, 2026-12-24 — W59–W62, the competitor-response swarm).** The maintainer authors four orders against the brainstorm's smelt section, queued as a parallel swarm after W58 landed: **W59** (driver mixed hot-tier — a mixed unit's covered ingots link into the build session's shared image and export the `.ingot-link` artifact beside the rlib, so the mixed tier's hot patchable subset is the build's own artifact), **W60** (measured baselines ratchet — `perf/baselines.json` + `scripts/perf-ratchet.py` with real measured rows and a planted-regression control, S2), **W61** (`smelt wrap` RUSTC_WRAPPER wedge — the invisible-cargo cache mode, S5), and **W62** (store-level fleet gate — N concurrent worktree writers + lease/GC safety under the one store, S4's correctness half). **Execution (all four closed, integrated and gated on the merged tree):** W59 landed `link_crate_ingots_mixed_ride` + the once-per-cycle `resolve_mixed_units` pass in `sched.rs` (vouched mixed telemetry → shared image link → `.ingot-link` output beside the rlib; honest skip on any refusal) with `m9_w59_mixed_hot_tier` 4/4; W60 landed `perf/baselines.json` (three measured rows on this host: du-walk 19.972 ms, build-noop 190.469 ms, bounds no-op-rebuild 4 µs), `scripts/perf-ratchet.py`/`perf-measure.py` and `m9_w60_perf_ratchet` 5/5 (planted +15 % fails, missing → SKIP strict-fails); W61 landed `smelt wrap` (`crates/smelt/src/wrap.rs`, CLI dispatch) with `m9_w61_wrap` 5/5 + 1 ignored real-rustc smoke; W62 landed the fleet concurrency gate and fixed THREE real `FileStore` defects (torn-tail poisoning trimmed before commit, concurrent GC-rewrite adoption reconciled by head comparison, reader opens under a shared `flock`) with `m9_w62_fleet_store` 5/5. Merged-tree gates: fmt clean, clippy pedantic zero, allow-scan empty, and the `smelt-cas`/`smelt-image`/`smelt-codegen`/`smelt`/`smelt-driver`/`xtask` suites green; the per-order rows live in `docs/STATUS.md`.
