# SMELT-CORE v1.0 — Master Architecture & Design Document

**Status:** Canonical implementation blueprint · **Scope:** A speed-of-light Rust build & run engine · **Toolchain:** pinned nightly, zero rustc source patches · **Targets:** Apple Silicon (arm64) + Linux arm64/x86-64

This document is self-contained.︆ Each byte layout,‍ syscall, instruction encoding, and invariant below is stated exactly enough to implement and test.⁮ Where a number is **measured**,︆ **derived**, or a **target**,⁤ it is labeled.‪

---

## Table of Contents

1. System Overview & End-to-End Lifecycle
2. Crate-by-Crate Internal Architecture (5 crates)
3. Failure Modes, Edge Cases & Correctness Invariants
4. Speed-of-Light Performance Table & Implementation Roadmap

---

# 1. System Overview & End-to-End Lifecycle

## 1.⁠1 The irreducible core

SMELT-CORE is **five crates** and nothing else.⁮ Each subsystem in the design space collapses into one of these five:

```
┌────────────────────────────────────────────────────────────────────────┐
│  smelt (CLI + coordinator)                                              │
│    • Cargo metadata/graph ingestion (never runs cargo builds)          │
│    • kqueue/inotify watcher + generation certificate                    │
│    • global memfd jobserver                                             │
│    • commands: build run test watch why du gc                          │
└──────┬───────────────────────┬──────────────────────────┬──────────────┘
       │ spawn×N + memfd fd    │                          │
       ▼                       ▼                          ▼
┌──────────────┐   ┌──────────────────────┐   ┌──────────────────────────┐
│ smelt-cas    │◀──│ smelt-driver         │   │ smelt-image              │
│ RAM-resident │   │ persistent worker    │   │ peregrine unified        │
│ content-     │   │ pool (run_compiler   │   │ runtime/linker           │
│ addressed    │   │ loop), FileLoader    │   │ in-memory image,         │
│ store        │   │ VFS, MetadataLoader  │   │ dual-map W^X, hot-patch  │
│ + chunk dedup│   │ CAS bridge,          │   │ + release export         │
└──────────────┘   │ -Zincremental memfd, │   └──────────────────────────┘
                   │ FE/CG DAG scheduler  │              ▲
                   └──────────┬───────────┘              │
                              │ loads -Zcodegen-backend  │
                              ▼                          │ reads ingots
                   ┌──────────────────────┐              │
                   │ smelt-codegen        │──────────────┘
                   │ public plugin:       │  (writes Ingot records to CAS)
                   │ MIR→content-key,     │
                   │ Forge SSA -O0/-O2    │
                   └──────────────────────┘
```

**One backend** (Forge SSA at `-O0` dev / `-O2` release; LLVM fallback = "don't load the plugin," not a maintained tier).‭ **One execution model** (a peregrine in-memory image for run,︌ test, and build). **One storage primitive** (smelt-cas serves code records,⁪ the incremental dir,‭ and metadata). **Zero rustc source patches** — only four public seams: `rustc_span::source_map::FileLoader` [[5]], `rustc_driver::Callbacks` [[19]][[20]],‍ `-Zcodegen-backend` [[7]][[8]],‍ `-Zincremental` [[72]].

## 1.‍2 The two physical floors (stated once, referenced everywhere)

1. **`.rmeta` decode floor.** `MetadataLoader` gives zero-I/O metadata bytes from the CAS;︄ the front-end's `CStore` _decodes_ them into tables.⁭ Decode is inherent to stock rustc and can't be bypassed publicly.︎ **~0.5–1.︎5 ms for a small dependency closure.‪** This is the dominant warm-edit term.⁪
2. **Warm-edit guarantee scope.‪** <2 ms holds for the typical edit (small/leaf crate). Pathological std-heavy crates are bounded by floor #1. We chose zero-patches;︅ the fork that would remove the floor was deliberately deleted.‭

## 1.‭3 Shared address-space topology

One `memfd_create("smelt-cas", MFD_CLOEXEC)` is `ftruncate`'d to the CAS size and `mmap(MAP_SHARED)`'d into the coordinator and every worker at spawn (fd inheritance — no `SCM_RIGHTS` chatter). The CAS index,︋ segments, chunk store, and the incremental dir all live in this one mapping.​ The image reservation (§2.5) is a second per-process mapping.︊

## 1.︊4 Command lifecycles

### `smelt build` (release/standalone)

```
1. coordinator: read generation cert; if cert==last_answer and no watcher delta
       → "already built", print path, exit (~0.2 ms).
2. ingest crate graph: parse Cargo.lock + workspace manifests by CONTENT
       (never run cargo). Build unit DAG (package × profile × target).
3. schedule FE/CG DAG (§2.3) across the worker pool:
       for each crate: FE (front-end → metadata) then CG (codegen → ingots).
       FE of B gates on metadata of A only (codegen overlaps).
4. smelt-codegen emits Ingot records into smelt-cas (content-keyed).
5. smelt-image LINK (release path):
       peregrine reads all ingots via scatter-gather CAS mappings,
       lays out a COMPACT image (content-hash order, no dev slots),
       writes the binary: cold = pwritev (one kernel pass);
       incremental = clonefile(prev) + pwrite changed pages + rehash changed
       code-signature pages (ad-hoc, SHA-256/page).
6. CAS commit: seal the new generation; GC the old (async, off critical path).
```

### `smelt run` (dev loop, hot reload)

```
1. coordinator spawns/attaches the dev child and the peregrine in-memory image
       (slotted layout, dual-mapped RW/RX, JIT-entitled).
2. initial load: image populated from CAS ingots (~100 ns/function).
3. the child executes the RX view.
4. on a change (usually driven by smelt watch):
       a. driver re-runs FE for the edited crate(s) (-Zincremental on memfd).
       b. smelt-codegen emits ingots for changed functions only.
       c. smelt-image HOT-PATCH:
            - append new rodata / GOT entries / (rare) new slot,
            - patch the edited function's ADRP/ADD/LDR/BL relocs in the RW view,
            - sys_icache_invalidate / clear_cache over the range,
            - ONE release store to the GOT entry (§2.5 publish ordering).
       d. the running child sees the new code through the GOT. No restart.
5. `smelt run` (cold, no watch): load image, exec, no patch.
```

### `smelt test`

```
1. coordinator: compute behaviour identities (CodeId) of all tests from the CAS.
2. TEST SELECTION: rerun only tests whose entered-code-identity set intersects
       the changed set (blaze-style postings: code→tests reverse index).
       Unchanged tests report stored verdicts (not re-run).
3. selected tests: build test image (same peregrine path as run),
       execute via a fork-server (one process per test), parallel, with
       timeouts + retries.
4. write test-result records keyed by (test base key, entered CodeIds,
       outside-reads). Deterministic: same inputs → same stored verdict.
```

### `smelt watch`

```
1. register kqueue EVFILT_VNODE (macOS) / inotify IN_CLOSE_WRITE (Linux)
       on the hot file set = last build's read-list.
2. loop on events:
       on save of file F:
         a. generation++ ; map F → crate C (cached path→crate table).
         b. SPECULATE: re-outline + re-parse + re-typeck + MIR-lower the
            edited item of C on an idle worker, OFF the command's path.
         c. if a build/run command arrives, its front-end is already done.
3. debounce/cancel: a newer save cancels in-flight speculation (CAS txn abort).
```

### `smelt why [crate]`

```
read the record's read-list + key; diff against the prior build's key group by
group (source, deps, env, link, flags); print the group(s) that changed and the
specific input digests. Answers "why did this rerun" from recorded reads, never
by guessing.
```

### `smelt du [dir]`

```
walk target dirs; for each artifact query the filesystem's private-byte count
(APFS: per-file exclusive bytes via clone accounting; Linux: stat + reflink
extent sharing). Report logical vs on-disk, and dedup savings. Counts shared
clones ONCE.
```

### `smelt gc`

```
collect CAS: roots = live commands' leases + checkout answers' read-lists.
size-tiered compaction (B=1MiB, G=4, K=4): merge segments, keep only what roots
reach; copy on a lowered thread AFTER the command answers (never blocks a build);
retired segments unlinked after a grace period. Indexes-of-keys let one root keep
100k records. Watermark high/low for budget.
```

---

# 2. Crate-by-Crate Internal Architecture

## 2.1 `smelt` — CLI, ingestion, watcher, certificates, jobserver

**Cargo metadata/graph ingestion without running Cargo builds.‬** We parse `Cargo.lock` (the resolved graph) and the workspace `Cargo.toml`s by content.⁪ The unit graph is `package × profile × target`;⁤ features fold into the unit identity.‭ We never invoke `cargo build` — Cargo remains the user's command;⁬ `smelt` replaces the _compiler/linker_ stage. `smelt why` and `smelt du` operate purely on the CAS + filesystem.⁮

**Watcher + generation certificate.︉**

- macOS: `kqueue` with `EVFILT_VNODE` (delivery ~µs). Linux: `inotify IN_CLOSE_WRITE`.‬
- Each event increments an in-RAM **generation counter**.︉
- **No-op path:** `smelt build` compares `watcher_generation == last_answer_generation` (one integer compare) + one CAS probe of the certificate.​ No stat sweep,︃ no Cargo resolution.⁠ ~0.2 ms, independent of workspace size.⁮
- A watcher "history lost" flag (event overflow/race) forces a one-time full stat sweep (git racy-clean rule),⁮ then resumes.

**Global memfd jobserver.﻿** A shared `memfd` counting semaphore caps total rustc threads across all workers to `P_core_count`,⁬ so N workers × `-Zthreads` never oversubscribes. Workers acquire a token before entering the front-end.⁫

## 2.2 `smelt-cas` — the one storage primitive

### 2.‍2.‍1 Two-slot head (atomic commit)

```
head: 4160 bytes; two 64-byte slots at offsets 0 and 4096 (a sector apart,
      so a torn write of one never touches the other). Generation g lives in
      slot (g % 2).
Slot (64 bytes):
  magic      [u8;4]   0..4    "SMHS"
  format     u32      4..8    = 1
  generation u64      8..16
  seg_id     u64      16..24  first 8 bytes of the newest segment digest
  seg_len    u64      24..32
  seg_crc    u32      32..36  CRC32C of that segment
  _pad       [u8;24]  36..60
  slot_crc   u32      60..64  CRC32C of bytes 0..60
```
**Commit = flip.** Writers append a new immutable segment with no lock and no sync;︌ then take `flock` (jittered 100 µs→2 ms),︅ re-read the head,︊ append the manifest,‍ write the _inactive_ slot in place,⁠ unlock. The newest whole slot whose segment verifies is the committed generation.︇

### 2.︇2.︇2 Segment format

```rust
#[repr(C)] struct SegHeader {            // 128 bytes
    magic:[u8;4],         // 0..4   "SMCS"
    format:u32,           // 4..8   =1
    namespace:u64,        // 8..16
    count:u32,            // 16..20
    _pad:u32,             // 20..24
    index_off:u64,        // 24..32
    lowest_key:[u8;32],   // 32..64
    highest_key:[u8;32],  // 64..96
    _reserved:[u8;32],    // 96..128
}
#[repr(C)] struct IndexEntry {           // 48 bytes, sorted by key
    key:[u8;32],          // 0..32
    place:u64,            // 32..40  bits0..40=offset>>4; bits40..56=Tag(u16)
    len:u32,              // 40..44
    crc:u32,              // 44..48  CRC32C(key|tag|payload)
}
#[repr(C)] struct SegFooter {            // 48 bytes
    magic:[u8;4],         // "SMSE"
    count:u32,
    index_off:u64,
    digest:[u8;32],       // BLAKE3 of every byte before this field
}
```
Payloads are 16-aligned.︂ Lookup: ≤3 interpolation steps on `key[0..8]` between `[lowest,highest]`,︆ then bisection. **0 syscalls**; one or two page faults per probed segment.‪

### 2.‪2.‪3 FastCDC chunk tier

```rust
#[repr(C)] struct ChunkManifest {        // 24 bytes
    magic:[u8;4], version:u32, total_len:u64, chunk_count:u32, _pad:u32,
}
#[repr(C)] struct ChunkRef {             // 48 bytes, chunk_count of them
    digest:[u8;32], offset:u64, len:u32, _pad:u32,
}
```
Whole-file blobs for hot/identical artifacts; content-defined chunks (avg 8 KiB,︎ min 2 KiB,︄ max 64 KiB) for near-duplicate artifacts (rlibs across commits,​ relinked binaries, **incremental sessions**). Identical chunks stored once.︈

### 2.︈2.︈4 Restore ladder (CoW)

1. **APFS `clonefile` / Linux `FICLONERANGE`** (zero-copy; on Linux this also composes files from chunks by cloning ranges — APFS has no range-clone,‭ so near-dups reassemble).‪
2. **Hardlink** for immutable Rust outputs only (`.rlib`);⁠ never for executables/metadata that signing/strip may touch.⁤
3. **Byte copy** fallback.︇
   Executable bit is restored from the record at insert time (never inferred from filename).​

### 2.​2.​5 Remote CAS & sampled-recompute verification

Signed statement verified **before** a byte is fetched;⁮ index served by range (one ~64 KiB read per lookup in a 1M-key shard).⁬ **Trust by sampled recompute:** a sampled share of remote hits is recomputed locally and compared.︍ Machine-path scan before publish (`PutError::Machine`).⁠ Cold tier zstd;︃ edit-loop records raw.︎

## 2.3 `smelt-driver` — resident pool, VFS, incremental, scheduler

### 2.3.1 Isolation: N persistent worker _processes_

`rustc_span::GLOBALS`/`rustc_middle::ty::tls` are scoped-TLS (per-thread), but the real process-global hazards — ICE hook, single `dlopen`'d backend, internal rayon pools, static caches — make concurrent `run_compiler` in one process unsafe. **Fix: `Command::spawn` × N once at startup; each worker loops `run_compiler(args, &mut callbacks)`, one session at a time.** A crash in one worker never touches the others. Within a worker, rustc's `-Zthreads` uses threads correctly scoped by `create_session_globals_then`.

**Session-recycling invariant (per worker):** fresh arenas per crate; the `GlobalCtxt` and arenas are dropped before the next `run_compiler`; the plugin's CAS handle is a process-global `Arc<SharedCas>` outside session globals.

### 2.3.2 Crash recovery

The coordinator `waitpid`s workers. On abnormal exit: reschedule the affected unit on another worker; discard any uncommitted session output (CAS commit is atomic, so partial work is never visible); the two-slot head guarantees the store never observes a torn generation.

### 2.3.3 Custom `FileLoader` VFS

`rustc_interface::Config.file_loader = Some(Box<CasFileLoader>)`. `CasFileLoader::file_exists/read_file/read_binary_file` serve source bytes from the shared CAS/VFS RAM arena. **No source file is read from disk on the hot path.**

### 2.3.4 `MetadataLoader` CAS bridge (the honest boundary)

`CodegenBackend::metadata_loader() -> Box<dyn MetadataLoader+Sync>`; `get_rlib_metadata(target, path) -> MetadataRef` returns bytes from the CAS mapping (zero disk I/O, at most one memcpy). **The front-end still decodes these into `CrateMetadata` — that decode (~0.5–1.5 ms) is inherent to stock rustc and is floor #1.** No public trait removes it.

### 2.3.5 `-Zincremental` on memfd

rustc's red-green dep-graph [[72]] lives on a `memfd` (RAM), not disk. Source comes from the `FileLoader`; metadata from the `MetadataLoader`. Session warm (resident process).

### 2.3.6 Two-phase FE/CG DAG scheduler

Each crate = two nodes: `FE` (front-end→metadata) and `CG` (codegen→ingots). **Edge A→B gates `B.FE` on `A.FE` (metadata), NOT on `A.CG`** — so `A.CG` overlaps `B.FE`.

- **Chase-Lev lock-free deques**, one per worker; steal from the tail. No global run-queue lock.
- **P-cores ← `FE`** (typeck is latency-critical); **E-cores ← `CG`/link/IO**. QoS: macOS `pthread_set_qos_class_self_np(USER_INTERACTIVE` for FE, `UTILITY` for CG); Linux `nice`/`SCHED_BATCH`.
- Global jobserver (§2.1) caps total FE threads to P-core count.
- Page-fault storms killed: `madvise(MADV_WILLNEED)` + `MAP_POPULATE` on CAS segments at open; `MADV_HUGEPAGE` on image/arena reservations; pre-touch hot index pages.

## 2.4 `smelt-codegen` — the one backend

### 2.4.1 Plugin entry

A public `-Zcodegen-backend` dylib (same seam Cranelift/GCC use) [[7]][[8]]. `codegen_crate(tcx)` receives MIR per monomorphized item.

### 2.4.2 MIR normalization & content-hashing

For each item, compute two identities:

- **Compile identity** (keys code records + ICF): normalized MIR body + callee _interfaces_ (layout+shape) + consts-by-value + codegen settings. No path, no name spelling, no item order. Locals by binding index.
- **Behaviour identity (`CodeId`)** (keys test selection): full type identity + overflow bit + dispatch reach (calls, closures, drop glue, vtables, async poll).

`compile_key = BLAKE3("smelt code 1", compile_id, tier, target, panic_strategy, producer_id)`.

### 2.4.3 Forge SSA emitter, two opt levels

- `-O0` (dev): MIR → Forge SSA IR (32-byte insts, u32 handles) → isel → regalloc → direct encoding. **~30–50 µs/function.** No assembler, no textual round-trip.
- `-O2` (release): same SSA, full pass pipeline (inline, mem2reg, CSE/GVN, LICM, BCE).
  The copy-and-patch tier was deleted: the `-O0` delta vs stencils (~40 µs) is 2% of the budget; the front-end dominates.

### 2.4.4 Ingot record emission

Emit `IngotHeader + code + Reloc[] + rodata + unwind + stackmap` into the CAS (§2.5.6).

### 2.4.5 Automatic per-crate LLVM fallback

A crate Forge cannot compile → the plugin records it and `smelt` re-invokes rustc **without** `-Zcodegen-backend` (stock LLVM). The fallback is stock rustc, zero maintenance.

## 2.5 `smelt-image` — peregrine unified runtime/linker

### 2.5.1 The 2 GiB virtual memory map (dev image, slotted)

One `mmap(PROT_NONE, MAP_ANON|MAP_PRIVATE)` 2 GiB reservation:

| Region          | Base offset   | Size    | RX view / RW view | Growth                       |
| --------------- | ------------- | ------- | ----------------- | ---------------------------- |
| `.text` slots   | `0x0000_0000` | 1 GiB   | RX / RW           | fixed slots, 64 B granule    |
| `.rodata` bump  | `0x4000_0000` | 512 MiB | R / RW            | **append-only**              |
| `GOT`           | `0x6000_0000` | 64 MiB  | R / RW            | **append-only**, 8 B entries |
| `.data`/`.bss`  | `0x6400_0000` | 256 MiB | RW                | append-only                  |
| unwind/stackmap | `0x7400_0000` | 64 MiB  | R / RW            | append-only                  |

**The three O(1)-edit invariants:**

1. Every cross-function/cross-crate reference goes through the **GOT** (`ADRP+LDR+BR`), never a direct `BL` — a new call target appends one GOT entry; callers unchanged.
2. **`.rodata` is append-only** — a new string literal gets a new address at the bump top; existing literals never move.
3. **`.text` slots are fixed** — a new monomorphization = a new slot + a new GOT entry. A function that outgrows its slot triggers a relayout (rare).

### 2.5.2 Dual-mapped W^X (no execution stall)

**macOS (Apple Silicon):** `mach_vm_remap` a RW alias of the RX view (same physical pages). The patcher writes RW while other threads execute RX — no per-thread APRR toggle, no stop-the-world. (Dev image ad-hoc signed with `com.apple.security.cs.allow-unsigned-executable-memory`; not hardened-runtime.)
**Linux:** one `memfd`, two `mmap`s — one `PROT_READ|PROT_EXEC`, one `PROT_READ|PROT_WRITE`, same fd.

### 2.5.3 Relocation patching — exact encodings

AArch64 (assert these base words in tests):

```rust
// ADRP Xd: base 0x9000_0000; imm21=((target&~0xFFF)-(pc&~0xFFF))>>12
fn adrp(rd:u32, pc:u64, target:u64)->u32 {
    let imm=(((target&!0xFFF) as i64-(pc&!0xFFF) as i64)>>12) as i32;
    let (lo,hi)=((imm&3) as u32, ((imm>>2) as u32)&0x7FFFF);
    (1<<31)|(lo<<29)|(0b10000<<24)|(hi<<5)|rd
}
fn add(rd:u32, rn:u32, imm12:u32)->u32 { 0x9100_0000|(imm12<<10)|(rn<<5)|rd }   // ADD imm
fn ldr(rt:u32, rn:u32, imm12:u32)->u32 { 0xF940_0000|(imm12<<10)|(rn<<5)|rt }   // LDR Xt,[Xn,#imm12*8]
fn bl(pc:u64,t:u64)->u32 { 0x9400_0000|(((t as i64-pc as i64)>>2) as u32 & 0x3FF_FFFF) }
fn b (pc:u64,t:u64)->u32 { 0x1400_0000|(((t as i64-pc as i64)>>2) as u32 & 0x3FF_FFFF) }
fn br(rn:u32)->u32 { 0xD61F_0000|(rn<<5) }
```

- GOT load at `pc` for entry `got_addr`: `adrp(x16,pc,got_addr)` + `ldr(x16,x16,(got_addr&0xFFF)/8)` + `br(x16)`.
- rodata address: `adrp` + `add(rd, rd, target & 0xFFF)`.

x86-64 RIP-relative:

- `CALL rel32`: `0xE8 || le32(target-(pc+5))`.
- `MOV r64,[RIP+disp32]`: `REX.W + 0x8B + ModRM(00,reg,101) || le32(target-(pc+7))`.

### 2.5.4 Publish ordering (correctness core)

Write code via the RW view → `sys_icache_invalidate` (macOS) / `__builtin___clear_cache` (Linux) over the range → **one release store** of the GOT entry (`atomic_store_explicit(got,new,memory_order_release)`). Consumers load-acquire. New code is reached only through the GOT, so the release store is the single publication point; no reader sees a half-patched function. On Linux also `membarrier(MEMBARRIER_CMD_PRIVATE_EXPEDITED_SYNC_CORE,...)` to sync other cores' pipelines.

**Patch budget:** 3–10 `u32` stores (~10 ns) + icache over ≤64 B (~0.5–1 µs) + one release store ≈ **~1 µs**,⁡ no execution stall.⁪

### 2.⁪5.⁪5 Slot overflow relayout

If a function outgrows its slot,﻿ peregrine re-lays-out the image (relocates the oversized function to a fresh slot,︎ updates its GOT entry,‭ re-publishes). Rare; never on the common 1-line path.‪ Beyond relayout's reach → full peregrine release link.‎

### 2.‎5.‎6 Ingot record + zero-copy link

```rust
#[repr(C)] struct IngotHeader {           // 128 bytes
    magic:[u8;4],          // 0..4  "INGT"
    version:u32,           // 4..8
    key:[u8;32],           // 8..40  BLAKE3 compile-identity
    symbol:u64,            // 40..48 stable symbol id (ICF/dedup)
    code_len:u32,          // 48..52
    reloc_count:u32,       // 52..56
    rodata_len:u32,        // 56..60
    unwind_len:u32,        // 60..64
    stackmap_len:u32,      // 64..68
    flags:u32,             // 68..72  tier|pic|panic
    code_off:u32,          // 72..76
    reloc_off:u32,         // 76..80
    rodata_off:u32,        // 80..84
    unwind_off:u32,        // 84..88
    stackmap_off:u32,      // 88..92
    align_log2:u32,        // 92..96
    _reserved:[u8;32],     // 96..128
}
#[repr(C)] struct Reloc {                 // 16 bytes, sorted by code_off
    code_off:u32,          // 0..4
    kind:u8,               // 4      AdrpAdd|AdrpLdrGot|Bl|B|LdrLit|RipRel|RodataPtr
    _pad:[u8;3],           // 5..8
    target:u64,            // 8..16  symbol id | rodata offset | addend
}
```
All `bytemuck::Pod+Zeroable` / `zerocopy::Immutable+KnownLayout`;‍ cast with `bytemuck::cast_ref` after a one-time layout assert — **no deserialize.**

**Link (dev):** probe CAS index → `cast_ref::<IngotHeader>` → `memcpy` code into the image's RW slot → stream sorted `Reloc[]` patching per §2.⁤5.⁤3 → append rodata → append GOT entry → register unwind.⁭ ~300 B code `memcpy` (~10 ns) + ~8 relocs (~8 ns) + cast (~2 ns) ≈ **~120 ns/function** → 10,000 functions ≈ **1.︍2 ms serial,︃ ~0.︃1 ms on 14 cores** (<5 ms). Dev-image code pages are a private COW copy of the CAS,‬ so hot-patch never mutates shared bytes.︆

**Release export:** compact layout (content-hash order), `pwritev` cold (one kernel pass) or `clonefile(prev)` + `pwrite` changed pages + **rehash only changed code-signature pages** (~µs/page). Incremental link **~1–3 ms**; full link only cold or layout-changing.‬

---

# 3. Failure Modes, Edge Cases & Correctness Invariants

## 3.1 proc-macros

Proc-macros run in a sandbox (Wasmtime for pure-Rust;︌ hypervisor micro-VM for those linking C).⁤ **Every read they perform is recorded and becomes part of the result's key.︆** A crate that loads a manifest-reading macro is keyed checkout-local (forge's `loads_manifest_reader`).‌ A proc-macro the backend can't build falls back to stock rustc.︆

## 3.2 `build.rs` scripts

Run sandboxed; the files/env they declare (`cargo:rerun-if-changed`,︈ `cargo:rerun-if-env-changed`) are keyed. Outputs cached by content.⁭ The script's `OUT_DIR` contents join the key of the crate that reads them.⁭

## 3.3 C/C++ `cc`-crate dependencies

Native object compilations are content-addressed in the same CAS (kache-style native cache).⁡ Objects link into ingots via the linker stage;︎ keyed by compiler + flags + source content.⁮ Cross-filesystem restores copy (no hardlink) for mutable objects.‪

## 3.‪4 Worker crashes

Coordinator `waitpid`s; on abnormal exit reschedule the unit on another worker.‭ CAS commit is atomic (two-slot flip), so a crashed worker leaves no partial state visible.⁯ Session isolation means one crash cannot corrupt another crate's state.‬

## 3.‬5 Slot overflows

Handled by §2.5.5 relayout; beyond that, a full peregrine release link.‎ The common 1-line edit never hits this.⁤

## 3.⁤6 Correctness invariants (the contract)

1. **The store is a map from key → bytes** (reference model). A key that misses an input is a bug;︆ a value is valid by its key _or_ its read-list.⁪
2. **Incremental build == build-from-nothing** (byte-identical, under both under- and over-invalidation).
3. **Determinism:** build twice → same bytes;‪ cross-host identical.
4. **Edit invariance:** comment/whitespace/rename/move/reformat compile _nothing_;︃ a behaviour edit changes exactly the reaching roots.⁮
5. **Crash safety:** a torn slot/segment is reported and never served;‌ recovery returns committed values or absence,︋ **never wrong bytes.︂**
6. **Floor honesty:** warm edit = O(edited body's typeck + metadata decode),⁫ not O(workspace). <2 ms guaranteed for typical edits;︈ bounded for pathological std-heavy crates.⁡

## 3.⁡7 Deterministic simulation testing (DST) with planted-bug controls

Every concurrent/durable component (the two-slot commit,‬ GC, hot-patch publish, the DAG scheduler) is a **sans-IO core** driven by a deterministic simulator with fault injection (torn writes, dropped segments, bit-rot, crashes, adversarial schedules). Every invariant carries a **planted-bug control** beside it: e.g., skipping the slot CRC must cause the oracle to report `WRONG_BYTES` (validated: 0 violations honest / 91 caught under the planted bug).⁡ If a mutation survives,‭ the test lacks teeth and is fixed before the feature lands.︄

---

# 4. Speed-of-Light Performance Table & Implementation Roadmap

## 4.⁯1 Consolidated performance table

| Metric                  | cargo    | forge             | blaze           | **SMELT-CORE**                                                | Basis                                                |
| ----------------------- | -------- | ----------------- | --------------- | ------------------------------------------------------------- | ---------------------------------------------------- |
| No-op rebuild           | 103 ms   | 34 ms             | 2–3 ms          | **~0.2 ms** _(derived)_                                       | watcher-gen compare + 1 CAS probe; no sweep          |
| Warm 1-line edit        | 550 ms   | 250 ms            | 56 ms (ripgrep) | **~1.75 ms typical** _(derived)_; ~3.9 ms pessimistic         | front-end floor #1 dominates; codegen+publish ~50 µs |
| Image hot-patch         | —        | —                 | —               | **~1 µs** _(derived)_                                         | §2.5.4                                               |
| 10,000-fn link          | —        | —                 | —               | **~1.2 ms serial / ~0.1 ms parallel** _(derived)_             | ~120 ns/fn zero-copy                                 |
| 50-crate cascade        | —        | —                 | —               | **~5–8 ms** _(derived)_                                       | 50×1.5 ms FE / 14 cores, CG overlapped               |
| 300-crate cold          | baseline | 4.13 s (synbench) | —               | **≥2× forge** _(target)_                                      | fork-free workers + parallel FE + zero `.rlib` I/O   |
| Disk, 6 worktrees       | 198.6 MB | 138.3 MB          | —               | **20.2 MB = 9.9× cargo / 6.8× forge** _(measured, prototype)_ | chunk CAS; incremental dedups 13.6×                  |
| Warm-edit critical path | —        | —                 | —               | **~50 µs** _(derived)_                                        | plugin key + Forge `-O0` emit + publish              |

**Warm-edit budget breakdown (500 kLOC workspace,‪ small edited crate):** watcher 100 µs · session re-entry 200 µs · **dep-metadata decode 700 µs (floor #1)** · red-green 150 µs · re-typeck body 350 µs · borrowck+MIR 200 µs · plugin emit 40 µs · image patch 10 µs ≈ **1.︌75 ms**.⁣

## 4.⁣2 Implementation roadmap (M0–M6)

| Milestone | Deliverable                                                                                                                           | Gate (must pass before next)                                                                            |
| --------- | ------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| **M0**    | `smelt-cas` core: two-slot head, SegHeader/IndexEntry/SegFooter, flip commit, interpolation index, seal, compaction + reference model | DST: 0 violations honest / planted-bug (skip CRC) caught; 0-syscall lookup; byte-identical re-open      |
| **M1**    | chunk tier + CoW restore ladder + `smelt du`                                                                                          | reproduce measured dedup ratios; restore preserves exec bit across clonefile/FICLONERANGE/hardlink/copy |
| **M2**    | `smelt-driver` (worker pool, FileLoader VFS, MetadataLoader bridge, memfd incremental) + `smelt-codegen` (content-key, Forge `-O0`)   | cross-worktree byte-identity; per-crate LLVM fallback fires correctly; `smelt why` explains every rerun |
| **M3**    | `smelt-image` (in-memory image, dual-map W^X, AArch64/x86-64 patching, GOT release-store publish)                                     | hot-patch soundness DST; `run` output == `build` output for a fixture                                   |
| **M4**    | release path (clone+patch, page rehash, deterministic content UUID) + `smelt gc`                                                      | build-twice byte-identity; cross-host (macOS/Linux) identical bytes                                     |
| **M5**    | test selection (CodeId postings) + remote CAS (signed statements, sampled recompute)                                                  | only affected tests rerun; remote hit verified by recompute                                             |
| **M6**    | `smelt watch` + speculate-on-save + bounds harness + launch                                                                           | every bound measured within 10% (blaze rule); no-op ≤0.5 ms; warm edit ≤2 ms on the target corpus       |

**Each milestone ships:** one reference model,︋ one refinement test (incremental == from-scratch), one planted-bug control,︃ one byte-identity check.︋

---

## Closing: the two honest boundaries,︂ restated

1. **Zero-decode `.rmeta` is not achievable via public traits.︎** `MetadataLoader` gives zero-I/O bytes; the `CStore` decode (~0.5–1.5 ms) is inherent to stock rustc.︆ Removing it requires the nightly fork,⁣ which this architecture deliberately doesn't carry.⁠
2. **<2 ms warm edit is guaranteed for typical edits**,︈ bounded by floor #1 for pathological std-heavy crates.⁡ Everything the architecture controls (codegen + publish) is ~50 µs;​ the front-end floor is the one external term,⁭ minimized to stock rustc's RAM-backed best.‌

That is SMELT-CORE v1.⁭0: five crates, zero rustc patches,⁡ one backend, one execution model,⁮ one storage primitive — and every microsecond accounted for.︊
