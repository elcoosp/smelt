<div align="center">
  <img src="https://cdn.jsdelivr.net/gh/elcoosp/smelt@main/docs/logo.png" alt="smelt logo" width="300"/>
  <p>
    <strong>A build-and-run engine for Rust that recompiles only what changed and hot-patches the running program in place.</strong><br/>
    smelt ingests your Cargo graph by content, compiles through four public seams on stock nightly rustc — zero source patches — and keeps every artifact in one RAM-resident content-addressed store. Changed functions are linked into a dual-mapped in-memory image and published with a single release store, so the running program picks up new code without a restart. It targets Rust workspaces where rebuilds dominate the loop, and budgets every step: ~0.2 ms no-ops, ~1.75 ms warm edits, ~1 µs hot-patches (derived design budgets, table below).
  </p>
  <p>
    <a href="https://github.com/elcoosp/smelt/blob/main/Cargo.toml"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue?style=flat-square" alt="License: MIT OR Apache-2.0"/></a>
    <a href="https://github.com/elcoosp/smelt/blob/main/Cargo.toml"><img src="https://img.shields.io/badge/rust-1.88%2B-orange?style=flat-square" alt="Rust 1.88+"/></a>
    <a href="https://github.com/elcoosp/smelt/blob/main/docs/ARCHITECTURE.md"><img src="https://img.shields.io/badge/platforms-Apple%20Silicon%20%2B%20Linux-lightgrey?style=flat-square" alt="Platforms: Apple Silicon and Linux"/></a>
    <a href="https://github.com/elcoosp/smelt/blob/main/docs/ARCHITECTURE.md"><img src="https://img.shields.io/badge/blueprint-ARCHITECTURE.md-informational?style=flat-square" alt="Blueprint: ARCHITECTURE.md"/></a>
  </p>
  <p>
    <a href="#quickstart">Quickstart</a> •
    <a href="#architecture">Architecture</a> •
    <a href="#performance">Performance</a> •
    <a href="#roadmap">Roadmap</a> •
    <a href="docs/ARCHITECTURE.md">Blueprint</a>
  </p>
</div>

## Quickstart

The storage core and its proof harness run today on stable Rust (1.88+, edition 2024).

```bash
git clone https://github.com/elcoosp/smelt && cd smelt
cargo test --workspace --all-features
cargo run -p smelt-cas --example cas_demo
```

That runs the M0–M6 acceptance suites, the refinement contract (an incremental build must equal a build from nothing, byte for byte), and the planted-bug controls that prove the deterministic-simulation oracles catch real violations.

<details>
<summary>Per-seam benches and more demos</summary>

```bash
cargo bench                                                # per-seam benches with §4.1 budget assertions
cargo run -p smelt-cas --example sync_core_demo            # §2.5.4 publish step
cargo run -p smelt-cas --example release_incremental_demo  # §2.5.6 clone + changed-pages export
```

</details>

## Features

The design, end to end — each bullet cites its blueprint section.

- **One storage primitive.** Code records, rustc metadata, and the incremental directory all live in a single RAM-resident content-addressed store: two-slot flip commit, interpolation index with zero-syscall lookup (§2.2).
- **Zero rustc patches.** The engine rides four public seams only: `FileLoader`, `rustc_driver::Callbacks`, `-Zcodegen-backend`, `-Zincremental` (§1.1).
- **O(1) edits by construction.** Every cross-function call goes through the GOT, rodata is append-only, text slots are fixed — a new function never moves its callers (§2.5.1).
- **Hot-patch without stopping the world.** Dual-mapped W^X pages, an icache invalidate, and one release store publish new code in ~1 µs while other threads keep executing (§2.5.2–2.5.4).
- **Content-defined dedup.** FastCDC chunks (avg 8 KiB) plus a CoW restore ladder (`clonefile`/`FICLONERANGE` → hardlink → copy). Measured on the prototype: six worktrees in 20.2 MB — 9.9× less than cargo (§4.1).
- **Tests rerun only when reached code changes.** Behaviour identities (`CodeId`) and a code-to-tests reverse index select exactly the affected tests; unchanged tests report stored verdicts (§1.4, §2.4.2).
- **Correctness checks with teeth.** Every concurrent or durable component is a sans-IO core under a deterministic simulator, and every invariant ships a planted-bug control the oracle must catch (§3.7).

## Architecture

Five crates, one backend, one execution model, one storage primitive — the definitive layout from the [SMELT-CORE v1.0 blueprint](docs/ARCHITECTURE.md). The LLVM fallback is stock rustc with the plugin unloaded, not a maintained second tier; run, test, and build all execute through the same peregrine in-memory image.

```mermaid
flowchart LR
  CLI["smelt<br/>CLI + coordinator"]
  CAS["smelt-cas<br/>RAM content-addressed store"]
  DRV["smelt-driver<br/>persistent rustc worker pool"]
  CG["smelt-codegen<br/>Forge SSA backend plugin"]
  IMG["smelt-image<br/>peregrine runtime + linker"]
  CLI -- "spawn xN + memfd fd" --> DRV
  CLI --> CAS
  DRV -- "sources + metadata, zero disk I/O" --> CAS
  DRV -- "-Zcodegen-backend" --> CG
  CG -- "Ingot records" --> CAS
  IMG -- "zero-copy ingot reads" --> CAS
  CLI --> IMG
```

| Crate | Role | Blueprint |
| --- | --- | --- |
| `smelt` | CLI + coordinator: Cargo graph ingestion by content (never runs cargo builds), watcher + generation certificate, global memfd jobserver | §2.1 |
| `smelt-cas` | The one storage primitive: two-slot head, segment index, FastCDC chunk tier, CoW restore ladder, remote CAS with signed statements | §2.2 |
| `smelt-driver` | N persistent worker processes looping `run_compiler`; `FileLoader` VFS, `MetadataLoader` CAS bridge, `-Zincremental` on memfd, two-phase FE/CG DAG scheduler | §2.3 |
| `smelt-codegen` | The one backend: MIR to compile/behaviour identities, Forge SSA at `-O0` (dev) and `-O2` (release), Ingot emission, per-crate LLVM fallback | §2.4 |
| `smelt-image` | [peregrine](https://github.com/elcoosp/peregrine) unified runtime/linker: 2 GiB slotted image, dual-map W^X, GOT release-store publish, hot-patch and release export | §2.5 |

## How it works

`smelt watch` registers kqueue/inotify on the last build's read-list and speculates the edited item on an idle worker, off the command's path. When a build or run command arrives, the front-end is already done: the driver re-enters a warm worker session, the backend emits ingots for changed functions only, and the image patches the edited function's relocations in the RW view, invalidates the icache, and publishes with one release store to the GOT. The running program sees new code through the GOT — no restart, no stop-the-world.

> [!IMPORTANT]
> Two honest boundaries (§1.2). Stock rustc must still decode `.rmeta` into tables (~0.5–1.5 ms for a small dependency closure) — no public trait removes that floor. The <2 ms warm-edit guarantee covers typical small-crate edits; pathological std-heavy crates are bounded by the decode floor.

## Performance

Design budgets from [§4.1](docs/ARCHITECTURE.md), labeled exactly as the blueprint labels them: **derived** from per-component costs, **target**, or **measured** on the prototype.

| Metric | cargo | forge | smelt | Basis |
| --- | --- | --- | --- | --- |
| No-op rebuild | 103 ms | 34 ms | ~0.2 ms (derived) | generation compare + one CAS probe; no stat sweep |
| Warm 1-line edit | 550 ms | 250 ms | ~1.75 ms typical (derived) | front-end decode floor dominates; codegen + publish ~50 µs |
| Hot-patch a running function | — | — | ~1 µs (derived) | ≤10 stores + icache over ≤64 B + one release store |
| 10,000-function link | — | — | ~1.2 ms serial, ~0.1 ms on 14 cores (derived) | ~120 ns/fn zero-copy ingot link |
| 50-crate cascade | — | — | ~5–8 ms (derived) | parallel front-ends, codegen overlapped |
| 300-crate cold build | baseline | 4.13 s | ≥2× forge (target) | fork-free workers, zero `.rlib` disk I/O |
| Disk, 6 worktrees | 198.6 MB | 138.3 MB | 20.2 MB — 9.9× cargo (measured, prototype) | chunk CAS; incremental dedups 13.6× |

<details>
<summary>Where the ~1.75 ms warm edit goes (500 kLOC workspace, small edited crate)</summary>

| Stage | Budget |
| --- | --- |
| Watcher | 100 µs |
| Session re-entry | 200 µs |
| Dep-metadata decode (floor #1) | 700 µs |
| Red-green dep-graph | 150 µs |
| Re-typeck the edited body | 350 µs |
| Borrowck + MIR | 200 µs |
| Plugin emit | 40 µs |
| Image patch | 10 µs |

</details>

## Commands

The command surface designed in §1.4 — Cargo stays your package manager; smelt replaces the compiler/linker stage. See [Status](#status) for what runs today.

| Command | What it does |
| --- | --- |
| `smelt build` | Release build: ingest the graph by content, schedule FE/CG, link a compact image, commit atomically |
| `smelt run` | Dev loop on the in-memory image; hot-patch on change, no restart |
| `smelt test` | Rerun only tests whose entered-code identity changed; stored verdicts for the rest |
| `smelt watch` | Watch the read-list; speculate re-parse/typeck/MIR on save, off the command path |
| `smelt why [crate]` | Explain a rerun from recorded reads, diffed group by group |
| `smelt du [dir]` | Logical vs on-disk bytes; shared clones counted once |
| `smelt gc` | Root-based collection and size-tiered compaction, never blocking a build |

## Roadmap

M0–M6 from [§4.2](docs/ARCHITECTURE.md). Each milestone ships a reference model, a refinement test, a planted-bug control, and a byte-identity check.

| Milestone | Deliverable | Gate |
| --- | --- | --- |
| M0 | `smelt-cas` core: two-slot head, segments, flip commit, compaction | DST clean honest / planted bug caught; 0-syscall lookup; byte-identical reopen |
| M1 | Chunk tier + CoW restore ladder + `smelt du` | measured dedup ratios reproduced; exec bit preserved across every restore rung |
| M2 | `smelt-driver` + `smelt-codegen` (content keys, Forge `-O0`) | cross-worktree byte identity; LLVM fallback fires; `smelt why` explains every rerun |
| M3 | `smelt-image`: dual-map W^X, AArch64/x86-64 patching, GOT publish | hot-patch soundness DST; `run` output == `build` output |
| M4 | Release path (clone + patch, page rehash) + `smelt gc` | build-twice byte identity; macOS/Linux cross-host identical bytes |
| M5 | Test selection + remote CAS | only affected tests rerun; remote hits verified by sampled recompute |
| M6 | `smelt watch` + speculate-on-save + bounds harness | every bound measured within 10%; no-op ≤0.5 ms; warm edit ≤2 ms |

## Status

> [!NOTE]
> Experimental. The content-addressed storage core, chunk/restore tiers, and the DST proof harness are implemented and tested today on stable Rust; the CLI, worker pool, backend plugin, and image runtime land per the roadmap above, on pinned nightly rustc. Targets: Apple Silicon (arm64) and Linux (arm64, x86-64). Bugs and questions: [issues](https://github.com/elcoosp/smelt/issues).

## Learn more

- [SMELT-CORE v1.0 architecture blueprint](docs/ARCHITECTURE.md) — every byte layout, syscall, and invariant, stated exactly enough to implement and test
- [Storage core source](crates/smelt-cas/src/) — one module per seam, each quoting its plan section
- [Examples](crates/smelt-cas/examples/) — one runnable demo per seam
- [peregrine](https://github.com/elcoosp/peregrine) — the deterministic Apple-arm64 linker behind `smelt-image`
