<div align="center">
  <img src="https://cdn.jsdelivr.net/gh/elcoosp/smelt@main/docs/logo.png" alt="smelt logo" width="300"/>
  <p>
    <strong>A Rust build and run engine that keeps rustc resident and every artifact content-addressed.</strong><br/>
    smelt drives the whole Rust lifecycle from one shared-memory store: <code>build</code>, <code>run</code>, <code>test</code>, <code>watch</code>, <code>why</code>, <code>du</code> and <code>gc</code> are seven commands over five engine crates. Resident worker processes loop rustc's driver entrypoint, the <code>-Zcodegen-backend</code> plugin lowers live MIR into Forge SSA, and a peregrine in-memory image links and hot-patches the result while it runs. It is aimed at Rust systems engineers who want to see and measure the whole path, from <code>Cargo.lock</code> ingestion to executing the linked image. The workspace is experimental and targets Apple Silicon and Linux (arm64/x86-64) on a pinned nightly.
  </p>
  <p>
    <a href=".github/workflows/ci.yml"><img src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS-blue?style=flat-square" alt="Platforms: Linux and macOS"/></a>
    <a href="rust-toolchain.toml"><img src="https://img.shields.io/badge/rust-nightly%20pinned-dea584?style=flat-square" alt="Rust: pinned nightly"/></a>
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-green?style=flat-square" alt="License: MIT OR Apache-2.0"/></a>
  </p>
  <p>
    <a href="#quickstart">Quickstart</a> •
    <a href="#features">Features</a> •
    <a href="#how-it-works">How it works</a> •
    <a href="#usage">Usage</a> •
    <a href="#workspace">Workspace</a> •
    <a href="#status">Status</a>
  </p>
</div>

## Quickstart

Prerequisites: [rustup](https://rustup.rs) and a C toolchain (the `zstd` dependency builds C code). The pinned `nightly-2026-12-06` toolchain and its `rustc-dev` component are read from `rust-toolchain.toml`, so rustup installs them on the first `cargo` invocation.

```bash
git clone https://github.com/elcoosp/smelt.git
cd smelt
cargo run -p smelt -- --help
cargo run -p smelt -- --version
```

```text
smelt — SMELT-CORE CLI (docs/ARCHITECTURE.md §1.1)
commands: build run test watch why du gc clean wrap replay stats verify repair doctor
  --json (du, why, build, replay, stats, verify, doctor)  one schema'd JSON object instead of the text report (schema/cli.v1.json, §2.1)
  du [dir]     walk a directory tree; report logical vs on-disk bytes and dedup savings (real, M1)
  build        build the crate graph through the driver pool (real, M2 slice 1; W37: bin targets compile through the stock path, the plugin is attempted by default, --no-plugin escapes)
  build --release  the release lifecycle: build, export the §2.5.6 release image (real, M4 — §5 W22)
  build --timings [FILE]  write a self-contained HTML timing report (units + phase rows, W92)
  why [crate]  explain a rerun from recorded reads (real, M2 slice 1)
  run          the §1.4 run lifecycle: build, execute — a bin workspace spawns the real binary cold (observed stdout + exit status); an image workspace links the ingots and hot-reloads per save (real, M3 — §5 W20; W37 adds the bin cold path)
  gc           collect the records store from live leases and the answer of record (real, M4 — §5 W24; --dry-run reports without reaping, W86)
  clean        remove smelt's own artifacts under target/ (store, wrap cache, incremental sessions; --dry-run, --json — W86)
  test         select and run tests from CodeId postings through the fork-server (real, M5 — §5 W27; --json since W96)
  watch        the §1.4 watch lifecycle: speculate-on-save on an idle worker, warm hand-off, cancel (real, M6 — §5 W30)
  wrap <rustc> <args...>  RUSTC_WRAPPER cache mode: content-addressed replay under target/smelt/wrap-cas (real, W61; SMELT_WRAP_MAX_BYTES keeps a byte budget, W70)
  replay       re-run a recorded generation from its recorded reads and print a receipt (real, W63)
  stats        cumulative usage snapshot: wrap cache, records store, last generation's reuse counts (real, W69; --json)
  verify       walk the records store arena and report integrity findings (real, W75; exit 3 on findings)
  repair       repair a damaged store: trim a torn tail, reset a bad head slot, report bad records (real, W80)
  doctor       check the environment: toolchain pin, rustc-dev, plugin dylib, store writability (real, W75)
```

The first real win is the filesystem accounting walk:

```bash
cargo run -p smelt -- du .
```

`du` prints logical bytes, on-disk bytes, the dedup savings and a note on shared clones (counted once), for the tree you point it at. Then compile the checkout through the driver pool:

```bash
cargo run -p smelt -- build
```

> [!NOTE]
> The first build is the slow one: it compiles the workspace and the worker pool. The toolchain is a pinned nightly because the driver links rustc's private crates (`rustc_driver`, `rustc_interface`, `rustc_metadata`); the plan carries zero rustc source patches.

## Features

- **One storage primitive.** A single mapping holds the two-slot head, immutable segments, the chunk tier and every record the engine stores. A commit flips the inactive head slot only after the segment digest and CRC32C are in place, so a torn write is ignored and never served.
- **A resident compiler driver.** Worker processes loop rustc's driver entrypoint over a CAS-backed `FileLoader` and `MetadataLoader` bridge, and a two-phase FE/CG scheduler gates a crate's front-end on its dependencies' metadata, never their codegen, so codegen overlaps the next front-end.
- **A real codegen backend, with per-function backend mixing.** The `-Zcodegen-backend` plugin lowers covered MIR bodies into Forge SSA and emits ingot records; a body outside the covered subset is recorded per body and stays on the stock LLVM tier (the covered set is D-04 v8: checked add/sub/mul, the bitwise trio and bitwise not, shifts, div/rem with their panic edges, the comparisons and unary negation), and the mixed link routes the covered body's call into the LLVM-compiled body through the GOT — one crate, two backends, no silent wrong answer. A mixed unit in a build session links its covered ingots into the shared dev image and exports a `.ingot-link` artifact beside the stock rlib (W59), so the mixed hot tier is the build's own artifact.
- **An in-memory execution image.** Dual-mapped W^X pages, a GOT release store, hot-patching while a process runs, and a deterministic release export that reopens and executes its own bytes.
- **Tests selected by behaviour, not by name.** Per-body compile keys and entered code identities mean only tests whose code changed rerun; unchanged tests serve stored verdicts through a fork-server.
- **Speculate on save.** The watcher maps a save to its crate, runs the front-end on an idle worker, and an arriving build either serves that record warm or cancels it when a newer save lands.
- **Sans-IO cores with teeth.** Every concurrent or durable component is a decision core driven by a deterministic oracle and pinned by a planted-bug control, so the checks are proven to catch their own bugs.

## How it works

The crate graph is read from `Cargo.lock` and the workspace manifests by content; cargo is never asked to build. Units are scheduled front-end and codegen across the worker pool, the plugin emits ingots for the bodies it covers, and the image runtime links those ingots, publishes their GOT entries and hot-patches them in place.

```mermaid
flowchart TB
  CLI["smelt<br/>CLI + coordinator"]
  CAS["smelt-cas<br/>content-addressed store"]
  DRV["smelt-driver<br/>resident rustc workers"]
  CG["smelt-codegen<br/>-Zcodegen-backend plugin"]
  IMG["smelt-image<br/>in-memory runtime"]
  CLI --> CAS
  CLI --> DRV
  CLI --> IMG
  DRV --> CAS
  DRV --> CG
  CG --> CAS
  IMG --> CAS
```

Every concurrent or durable seam is split the same way: a sans-IO decision core, a deterministic `drive_*` oracle, and a `planted_*` control proving the oracle has teeth. Real syscall edges (`memfd`, `inotify`/`kqueue`, `FICLONERANGE`, `membarrier`, dual-map W^X) live beside their cores and degrade honestly where the kernel or platform refuses them.

## Usage

| Command | What it does |
| --- | --- |
| `smelt build` | Compiles the unit graph through the worker pool. The plugin is attempted by default; `--no-plugin` forces the stock path. |
| `smelt build --release` | The same lifecycle at the release profile, exporting the emitted ingots as the release image. |
| `smelt build --timings [FILE]` | Writes a self-contained HTML timing report — one bar per unit (wall, reused/rebuilt) and per phase row. |
| `smelt run` | Builds, links the image and executes it. A binary workspace spawns the real binary; an image workspace hot-reloads per save. |
| `smelt test` | Diffs selection records for the changed set, selects tests by code identity, and executes them through the fork-server (`--json` emits the selection and verdict rows). |
| `smelt watch` | Speculate-on-save: warm hand-off to an arriving build, cancel on a newer save. |
| `smelt why [crate]` | Explains a rerun from recorded reads, group by group. |
| `smelt du [dir]` | Logical vs on-disk bytes and dedup savings for a tree. |
| `smelt gc` | Collects the records store down to live leases and the answer of record, reaping stale leases. `--dry-run` reports the same numbers without reaping. |
| `smelt clean` | Removes smelt's own artifacts under `target/` — the records store, the wrap cache and the incremental session directories — never anything outside `target/` (`--dry-run`, `--json`). |
| `smelt wrap <rustc> <args...>` | `RUSTC_WRAPPER` cache mode: content-addressed replay of rustc outputs under `target/smelt/wrap-cas`. `SMELT_WRAP_MAX_BYTES` caps the cache with oldest-first eviction. |
| `smelt replay` | Re-runs a recorded generation from its recorded reads and prints a receipt. |
| `smelt stats` | Cumulative usage: wrap cache entries/bytes, records store bytes/records, and the last generation's reused/rebuilt counts (`--json`). |
| `smelt verify` | Walks the records store arena and reports head, segment, record-CRC, content-address and torn-tail findings. Clean or absent store exits 0, findings exit 3. |
| `smelt repair` | Repairs a damaged store: trims a torn tail, resets a CRC-failed head slot to the surviving one, reports (never drops) damaged records. Exits 3 when findings remain. |
| `smelt doctor` | Environment readiness: the pinned toolchain, the `rustc-dev` component, the codegen plugin dylib, the store path and the wrap cache. |

`--json` turns `du`, `why`, `build`, `test`, `replay`, `stats`, `verify`, `repair`, `doctor`, `clean` and `gc --dry-run` into one schema'd JSON object (`schema/cli.v1.json`). Exit codes: `0` success, `1` build failure, `2` usage error, `3` store corruption.

More than 80 runnable demos live under each crate's `examples/` directory, one per seam:

```bash
cargo run -p smelt-cas --example sched_demo        # two-phase FE/CG scheduling core
cargo run -p smelt-image --example real_link_demo  # link real CAS ingots into an image
cargo run -p xtask -- corpus gen --crates 50 --loc 10000 --fanin 3  # the CORPUS-50 generator
cargo run -p xtask -- bounds --check               # run the benches and record the bounds report
```

## Workspace

| Crate | Role |
| --- | --- |
| `smelt` | CLI and coordinator: argv dispatch for the seven commands plus the `wrap` cache mode, the `--json` surface, and the build/run/test/watch/gc/why/du lifecycles. |
| `smelt-cas` | The storage primitive and the sans-IO cores: store, chunking, GC, remote CAS, Cargo graph ingestion, FE/CG scheduler, VFS, metadata bridge, incremental sessions, Forge SSA, the `MixedEmit` record and test selection. |
| `smelt-driver` | The resident compile driver: worker pool, two-phase scheduler, the mixed hot-tier resolution, and the build-script, proc-macro and native `cc` execution halves. |
| `smelt-codegen` | The one codegen backend: the `-Zcodegen-backend` plugin dylib, per-body MIR-to-Forge lowering, and the per-body refusal / mixed-emit records. |
| `smelt-image` | The in-memory runtime: dual-map W^X image, ingot linking (covered and mixed), GOT publish, hot-patch, release export and unwind registration. |
| `xtask` | Workspace task runner: corpus generation, the bounds harness, the gate harnesses and the reference measurement kit. |

## Status

> [!NOTE]
> Experimental and unreleased. The workspace is version `1.0.0` with `publish = false`, and the repository has no tagged release yet. Every authored work order (`W00`–`W99`) is closed; what remains is measurement and rider rows tracked in `docs/STATUS.md`, and the next order needs maintainer authoring.

- CI runs `fmt`, `clippy` (pedantic, denied), tests and benches on `ubuntu-latest` and `macos-14` (arm64).
- Measured performance rows are recorded with their INV-12 tuple (commit, runner class, corpus, command); reference-Mac numbers stay pending until the maintainer runs the kit.
- Targets are Apple Silicon (arm64) and Linux arm64/x86-64; the pinned nightly plus `rustc-dev` is required, while the CAS and CLI crates declare `rust-version = 1.88` and edition 2024.
- `docs/STATUS.md` is the live truth for per-order state; `docs/ARCHITECTURE.md` is the canonical blueprint.

**Posture:** zero telemetry, local-only. The seven commands read and write only the checkout and its `target/` tree (CAS arena, incremental stores, `run/leases/` protocol files, spawned workers, shared memory, watcher descriptors). The one network seam is the opt-in remote CAS; unused, nothing listens and nothing dials.

## Learn more

- [Architecture blueprint](docs/ARCHITECTURE.md) - invariants, crate-by-crate design, performance table and roadmap.
- [Status handoff](docs/STATUS.md) - the live per-order reconciliation.
- [CLI JSON schema](schema/cli.v1.json) - the `--json` contract.
- `examples/` in each crate - one runnable demo per seam.
