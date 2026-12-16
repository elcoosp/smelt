# smelt

The five-crate workspace behind SMELT-CORE, a speed-of-light Rust build &
run engine: `smelt-cas` (the one storage primitive and the sans-IO decision
cores), `smelt-driver` (the resident compile driver — it drives the pinned
nightly's `rustc_private` libraries, so `rustc-dev` is a required toolchain
component, date-pinned in `rust-toolchain.toml`), `smelt-codegen` (the
`-Zcodegen-backend` plugin dylib), `smelt-image` (the runtime image), and
`smelt` (the CLI + coordinator) — with `xtask` carrying the corpora, gates,
and benches. `docs/ARCHITECTURE.md` is the canonical blueprint (§1
lifecycle, §2 crate architecture, §3 invariants, §4 performance table and
M0–M6 roadmap, §5 orders and gates).

## Seams

| Plan section | Seam | Entry points |
| --- | --- | --- |
| §2.1 | The CLI contract's `--json` half: one schema'd JSON object per `du`/`why`/`build` invocation, `schema/cli.v1.json` drift-checked like the protocol schema (embedded byte-identical, version-handshaked, planted-drift controls) | `smelt::json`, `du_object`, `why_object`, `build_object`, `release_object`, `Schema`, `SCHEMA_TEXT`, `SCHEMA_VERSION` |
| §2.2.1–2.2.2 | Two-slot head, segments, interpolation index, flip commit | [`Store`], [`MemoryStore`], [`FileStore`], [`lookup`], [`ReferenceModel`] |
| §2.2.3 | FastCDC chunk tier (avg 8 KiB) | `cut`, `CHUNK_AVG` |
| §2.2.4 | CoW restore ladder (FICLONE/clonefile → hardlink → copy) | `restore_record`, `Method` |
| §2.2.6 | Leases + GC roots: `run/leases/<pid>.lease`, `kill(pid,0)` stale reaping, retired-segment grace | `Lease`, `scan`, `unify`, `collect`, `smelt gc` |
| §2.2.5 | Remote CAS: D-06 ed25519 statements (server signs, clients verify the public key), signed expiry + shard digest + index range, sampled recompute, machine-path scan | `drive_remote`, `Statement`, `SigningKey`, `VerifyKey`, `ServerId` |
| §2.1 | Jobserver, watcher + generation certificate, Cargo graph ingestion — the watcher's two platform legs are real: `inotify` `IN_CLOSE_WRITE` (Linux) and, since W29, `kqueue` `EVFILT_VNODE` (macOS); since W29's full-sweep rule, a history-lost watcher's delta is owned by the §2.1 full stat sweep (the git racy-clean content check, the degraded backend's poll re-deriving the save set from the filesystem) | `Jobserver`, `Watcher`, `Certificate`, `KqueueRegistration`, `decode_kevent`, `drive_sweep`, `Graph` |
| §2.3.6 | Two-phase FE/CG DAG scheduler | `drive_sched`, `dag_schedule` |
| §2.3.3–2.3.5 | FileLoader VFS, MetadataLoader bridge, `-Cincremental` on RAM | `CasFileLoader`, `CasMetadataLoader`, `CasIncrSession` |
| §2.4.2–2.4.3 | Compile identity, Forge SSA `-O0` emit, `-O2` pass pipeline | `compile_key`, `drive_forge`, `drive_pipeline` |
| §2.4.5 | Per-crate LLVM fallback record | `drive_fallback` |
| §2.5 | Image runtime: layout, dual-map W^X, encoders, publish ordering, §2.5.5 slot-overflow relayout, unwind/stackmap registration through the D-08 two-leg hand-off (`__register_frame` on Linux; the Apple compact unwind v1 `__unwind_info` section on macOS, round-tripped and resolved host-neutrally) | `Image`, `ImagePlan`, `drive_image`, `drive_relayout`, `relayout_schedule`, `register_image_unwind` |
| §2.5.4 | Sync-core membarrier publish step (Linux) | `sync_core_pipelines`, `Image::publish_journal` |
| §2.5.6 | Ingot record (code, relocs, rodata, unwind, stackmap) + release export + incremental `clonefile(prev)` + changed pages | `Ingot`, `IngotBuilder`, `Reloc`, `Release`, `Link`, `export_cold`, `ingots_of`, `incremental_export` |
| §3.1–3.3 | Proc-macro sandbox, build-script rerun, native `cc` keying contracts — since W32–W34 the driver's real execution halves beside the sans-IO cores: the spawned `build.rs` process with its `cargo:` directive keying (W32), the `CC` wrapper shim the build-script env injects (W33, the driver's `cc-shim` subcommand), the proc-macro host dylib the consumer binds as `--extern` (W34), and since the registry half the version-only (non-path) build dependencies — the lock's pinned registry rows resolved against the local cargo registry cache, refused (never guessed) when the cache carries only a neighboring version | `drive_sandbox`, `drive_rerun`, `drive_native`, `decide_registry_source`, `smelt_driver::build_script`, `smelt_driver::native`, `smelt_driver::proc_macro` |
| §3.7 | DST oracles with planted-bug controls | `planted_*` across modules |
| §4.2 | Launch-gate bounds harness — since W31 the launch half: the real §2.1 no-op probe under the §4.3 protocol, the blaze-rule µs rows, the runner-class launch verdict, the W31 deliverable checklist; and since the corpus-tier slice the measured corpus rows — the §4.1 warm-edit probe (leaf edit through the real driver, INV-04's unit granularity asserted, the §4.3 warmup rule absorbing the W09 fold transient), the §4.1 cascade probe (root edit reaching the whole DAG), and the §4.3 CORPUS-RG materializer (ripgrep at a pinned revision through the real git edge, its registry-closure ruling not-run honestly) | `drive_bounds`, `drive_launch_gate`, `BoundsReport`, `RunnerClass`, `probe_warm_edit`, `probe_cascade`, `CorpusReading`, `rg_source`, `materialize` |
| §2.4.2, §1.4 step 2 | Behaviour identity from live MIR + code→tests postings + selection: per-body compile-key→`CodeId` bindings, the `#[test]` items' entered sets (the harness's inert `rustc_test_marker`), cross-crate callees resolved from the dependency's record | `CodeId`, `Postings`, `SelectionRecord`, `select`, `selection_key`, `crate_selection` |
| §1.4 steps 3–4 | Fork-server test execution: resident server processes, one forked child per attempt (`fork`/`execv`/`waitpid`/`kill`), parallel pool width, deadline kills + retries, step-4 verdict records under `Tag::TestResult` | `smelt test`, `drive_exec`, `exec_schedule`, `ForkServerPool`, `AttemptRequest`, `AttemptReport`, `result_key` |
| §1.4 steps 2a–3 | Speculate-on-save (W30): the watcher delivers the save, the cached path→crate table maps it, the edited crate's front-end session runs on a real idle worker (`smelt-driver worker`, the build's own FE attempt), the record commits under the core's `speculation_key` beside the head pointer an arriving build probes, and the arrival serves it warm — the scheduler's reuse gate vouches the record's evidence (outputs by content key, VFS source reads, dep metadata keys, session shape) and adopts the speculated `.rmeta` (`SchedRun.speculated`) instead of dispatching a worker — or computes its own front-end; a newer save cancels in-flight, its record never stages | `smelt watch`, `WatchSession`, `speculate_unit`, `SpeculationRecord`, `speculation_head_key`, `speculation_fresh`, `drive_speculate`, `speculation_key` |

Every concurrent or durable component is a sans-IO decision core driven by a
deterministic oracle (`drive_*`) with a planted-bug control (`planted_*`)
proving the checks have teeth (§3.7). Real syscall seams (`memfd`, `inotify`,
`FICLONERANGE`, `membarrier`, dual-map W^X — the Linux memfd two-mmap and,
since W18, the macOS `mach_vm_remap` RW alias with its `sys_icache_invalidate`
clean and ad-hoc signing steps, and since W29 the macOS `kqueue`
`EVFILT_VNODE` watcher leg) live beside their cores and
degrade honestly where the kernel or platform refuses them; each module's
doc names its deferrals — the §2.5.2 macOS legs stay platform-honest (the
dual-map alias on hosts without the seam; the `__unwind_info` section the
W21 D-08 hand-off composes is the macOS lane's registered artifact, its
OS-consumed path riding the macos-14 lane exactly like the alias), and the
W30 deferral named in the watch module landed: the speculation records'
integration into the scheduler's reuse gate — the arriving build probes
the head pointer, vouches the record against its current inputs
(`speculation_fresh`), and serves the front-end warm (§1.4 2c).

## Layout

- `crates/smelt-cas/src/` — one module per seam, each quoting its plan section.
- `crates/smelt-cas/tests/` — acceptance tests per milestone (M0–M6) plus
  cross-cutting contracts (`refinement.rs` pins §3.6 invariant 2: incremental
  build == build-from-nothing).
- `crates/smelt-cas/benches/` — one bench per seam; each prints its §4.1
  budget against its measurement and asserts the honest drive is clean.
- `crates/smelt-cas/examples/` — one runnable demo per seam (`*_demo.rs`).
- `crates/smelt-driver/` — the resident compile driver (§2.3): persistent
  worker processes looping the rustc driver entrypoint, the CAS-backed
  FileLoader VFS, the `rustc_metadata::MetadataLoader` bridge (live through
  the plugin since W08: each unit's `.rmeta` is committed into the shared
  arena and served to dependent sessions at one memcpy, with the served
  keys recorded under the `deps` group), and the incremental store
  enabled by default since W09 — one per-root store beside the outputs,
  subdivided per config kind, so a warm session re-opens the loaded
  dep-graph and answers green (measured constraint: a store on a
  different filesystem than the outputs defeats rustc's work-product
  reuse, which is why D-07's tmpfs preference is the W09 completion
  notes' reported plan drift). `BuildRequest.flags` carries the extra
  per-build rustc flags the codegen tiers drive (W12/W13), folded into
  the unit's `Flags` read-list group. Nightly + `rustc-dev` (pinned in
  `rust-toolchain.toml`).
- `crates/smelt/` — the CLI + coordinator (§2.1): `smelt du [dir]` (row M1),
  `smelt build` / `smelt why [crate]` (row M2 slice 1), `smelt run`
  (row M3, W20: the cold path loads the emitted ingots into the §2.5.1
  dev image and executes through the §2.5.4 GOT publish; the hot-reload
  loop rebuilds per watcher delta and hot-patches — running readers see
  new code through unchanged GOT entries), `smelt build --release`
  (row M4, W22: the same §1.4 lifecycle at the release profile — the
  release-tier `-Copt-level=2` flags and the release-profile unit slice —
  exporting the emitted ingots as the §2.5.6 compact-layout release image
  through the one-`pwritev`-pass cold write; since W23 the next export is
  incremental, the previous release cloned and only the changed pages
  written, staged and verified before the rename; `smelt::release::
  execute_artifact` reopens the exported file — its bytes are the only
  code source — and executes through the §2.5.4 GOT publish), and
  `smelt gc` (row M4, W24: collects the records store down to the live
  leases' and the checkout answer's roots, reaps the stale leases a dead
  pid left behind, and retires the replaced tip segment for the §7 D-05
  grace period), and `smelt test` (row M5, W27: diffs the lib sessions'
  selection records against the run's baseline for the changed set, folds
  the harness sessions' entered sets into the postings, selects, and
  executes through the fork-server — resident server processes, one
  forked child per attempt, deadline kills and retries — storing the
  step-4 verdict records; unchanged tests serve their stored verdicts)
  and `smelt watch` (row M6, W30: the §1.4 watch lifecycle — the real
  watcher delivers the save, the cached path→crate table maps it, the
  edited crate's front-end session runs on a real idle worker
  (`crates/smelt-driver/src/speculate.rs`, the stock FE attempt), the
  record commits under the cas core's `speculation_key` beside the head
  pointer an arriving build probes, an arriving command serves it warm —
  the two-phase scheduler's reuse gate vouches the record (`crates/smelt-
  driver/src/sched.rs`, `speculation_fresh`) and adopts the speculated
  `.rmeta` instead of dispatching a worker (`SchedRun.speculated`) — or
  computes its own front-end, and a newer save cancels the in-flight
  session — its record never stages, the §1.4 3 txn abort — with the
  loop's own ops replaying clean through the §3.7 oracle; since W29's
  full-sweep rule, a history-lost watcher's idle polls own the delta: the
  §2.1 full stat sweep re-derives the save set from the filesystem and
  feeds it through the same 2a–3 path)
  over the
  `smelt-cas` and `smelt-image` seams; all seven §1.1 commands are real.
  The §2.1 contract's `--json` half is real too: `du`, `why`, and `build`
  answer as one schema'd JSON object (`crates/smelt/src/json.rs`,
  `schema/cli.v1.json` embedded byte-identical and drift-checked like the
  protocol schema) instead of the text report.
- `crates/smelt/fixtures/two_crate/` — the 2-crate fixture the M2 slice-1
  acceptance compiles through real workers.
- `vendor/cc_vendor/` — the pinned vendored
  `cc` crate (cc 1.14.0 + shlex + find-msvc-tools, its deps path-patched)
  the W33 acceptance's real `cc`-build-dependency fixture resolves offline:
  the §3.2 build-script compile's build-dependency slice compiles it to
  host rlibs through real workers and the `cc-shim` routes its `$CC`
  calls — compiles through the §3.3 cache, queries and probes through to
  the real compiler.
- `crates/smelt-codegen/` — the one backend (§2.4, orders W11/W08/W10b/
  W12/W13): the `-Zcodegen-backend` plugin dylib (`__rustc_codegen_backend`),
  the D-03 `SMELT_CAS` handle contract, the §2.3.4 `metadata_loader()`
  bridge live (W08: committed `.rmeta` records serve from the mapping at
  one memcpy, every serve journaled; `tests/m2_metadata_live.rs` in the
  driver crate pins the acceptance), the §2.4.2 compile identity derived
  from live MIR (W10b: the per-crate record is the sorted key set, no item
  names; `tests/m2_identity.rs` pins the INV-04 gate), the §2.4.5
  per-crate fallback record the driver verifies before re-invoking stock
  rustc, and the D-04 v1 subset emitter (W12/W13): the live MIR lowers
  into Forge SSA (`src/forge.rs`), the cas `-O0` pipeline emits one
  §2.5.6 ingot per forge-covered body under its compile key plus the
  crate's `Tag::IngotIndex` (W12; `tests/m2_forge_real.rs` pins the
  acceptance, with the interim encoder-level execution test through the
  cas image), and the release tier runs the plan's pass pipeline over the
  same SSA with the tier flag in the compile key (W13;
  `tests/m2_forge_o2.rs` pins the differential). The stock rlib remains
  the artifact of record until W16 links ingots, so the §2.4.5 fallback
  still fires per crate — the ingot index is the coverage evidence
  (`tests/m2_plugin_load.rs` pins the stock re-invocation acceptance).
- `crates/xtask/` — the workspace task runner (§4.3, order W02): the
  deterministic corpus generator behind CORPUS-50/CORPUS-300
  (`corpus gen --crates 50 --loc 10000 --fanin 3`, byte-for-byte
  reproducible, layered DAG, no proc-macros), the bounds harness
  skeleton (`bounds [--check]` runs the cas benches and records
  `perf/bounds.json` with the INV-12 tuple per row; since W31 the same
  report carries the launch half — it probes the real §2.1 no-op seam
  under the §4.3 protocol (3 warmups discarded, 20 measured reps, p50
  and p99), judges every §4.1 µs row by the blaze rule, rules the
  §4.3 runner-class launch verdict (`drive_launch_gate`: a DEV-SANDBOX
  run is recorded, `pending-ref-mac`, never green), and walks the W31
  deliverable checklist over the real filesystem — the REF-MAC-gated
  bound rows stay pending and the D-09 forge baseline stays not-run, so
  a development-class checklist never claims complete; the corpus tier
  adds the §4.1 warm-edit and cascade probes over real driver builds of
  a materialized corpus (`bounds --warm-edit`, `bounds --cascade`) and
  the CORPUS-RG materializer (`corpus rg` pins ripgrep through the real
  git edge; `bounds --rg-dir` records its status) — the warm-edit probe
  records the §4.1 row when a measured cycle rebuilds exactly the edited
  unit (INV-04), and refuses (never recording a granularity breach as a
  number) when one reran past it; the W09 fold transient that once made the
  fanin-3 shape refuse is resolved (the reuse decision keys on the read-list,
  §3.6 INV-01, so a non-recompiling sibling no longer rebuilds on a
  non-deterministic rlib), the row-M2 gate
  harness (W15: `gate g2` audits the stage registry, then runs the three
  §5 W15 acceptance edges — cross-checkout identity, planted-item
  fallback, why-explains-every-rerun on CORPUS-50 edit fixtures), and
  the row-M3 gate harness (W20: `gate g3` runs the two §5 W20 acceptance
  edges — run==build on CORPUS-2, and the edit-while-running loop whose
  target also drives the skipped-publish DST control), and the row-M4
  gate harness (W25: `gate g4` runs the §5 W25 cross-host byte-identity
  acceptance — the real two-build cross-checkout release export edge in
  `smelt`, plus the target-normalization rules' decision core: byte
  identity, path stripping, UUID derivation, emit coverage, with a
  planted path-leak control).
- `crates/smelt-image/` — the peregrine runtime crate (§2.5, W16–W20):
  the real store→image link (`link_crate_ingots` probes the `Tag::IngotIndex`
  the W12 emit published, vouches every record, casts the §2.5.6 layout in
  place), execution and hot-patching through the §2.5.4 GOT release store
  under both §2.5.3 dialects (`Isa::Aarch64` default, `Isa::X86_64` for the
  W19 lane), the §2.5.2 macOS leg — the `mach_vm_remap` RW alias, the
  `sys_icache_invalidate` clean, the ad-hoc signing steps
  (`macos_alias_demo`) — with the alias/signing decisions test-driven on
  every host (`m3_macos_plan.rs`) and the real path on the macos-14 lane
  (`m3_macos.rs`), since W20 the hot-reload loop's reload edge
  (`reload_crate_ingots` partitions the replaced derivation: new symbols
  link, changed compile keys hot-patch through their stable symbol's GOT
  entry, callers of moved callees re-publish against the new slots), and
since W21 the §2.5.5 relayout follow-through and the D-08 host edge
(`unwind` registers the image's `.eh_frame` FDE chains with the host
unwinder — `__register_frame` on Linux — so a backtrace through a
patched frame resolves; since the W21 completion the same hand-off
composes the macOS leg's Apple compact unwind v1 `__unwind_info`
section over the registered ranges — `unwind_info_section`,
`parse_unwind_info_section`, `resolve_unwind_info`,
`register_image_unwind`; `unwind_info_demo` walks the hand-off,
`relayout_demo` walks the whole loop). Since
  W22 the crate owns the release artifact's execution edge
  (`link_release`): the §2.5.6 release image the cold export wrote is
  parsed record by record, vouched for by the compile key each header
  carries, and linked in the deterministic callee-first order the
  artifact's own call graph induces — the exported bytes are the only
  code source.

## Commands

```sh
cargo test --workspace --all-features   # acceptance tests (also: --benches)
cargo bench                             # per-seam benches with budget assertions
cargo run -p smelt-cas --example sync_core_demo   # §2.5.4 publish step demo
cargo run -p smelt-cas --example sweep_demo       # the §2.1 history-lost full stat sweep demo
cargo run -p smelt-cas --example release_incremental_demo  # §2.5.6 export demo
cargo run -p smelt-image --example real_link_demo          # the W16 link demo
cargo run -p smelt-image --example x86_64_link_demo        # the W19 dialect demo
cargo run -p smelt-image --example macos_alias_demo        # the W18 macOS alias demo
cargo run -p smelt-image --example unwind_info_demo        # the W21 D-08 hand-off: both legs register the publish's ranges

cargo run -p smelt -- du <dir>          # §1.4 filesystem accounting (M1)
cargo run -p smelt -- build             # compile the unit graph through the worker pool (M2 slice 1)
cargo run -p smelt -- build --release   # the release lifecycle: build, export the §2.5.6 release image (M4, W22/W23)
cargo run -p smelt -- why [crate]       # explain a rerun from recorded reads (M2 slice 1)
cargo run -p smelt -- run               # §1.4 run lifecycle: build → image → execute, hot-reload per save (M3, W20)
cargo run -p smelt -- gc                # collect the records store from live leases + the answer of record (M4, W24)
cargo run -p smelt -- watch             # the §1.4 watch lifecycle: speculate-on-save, warm hand-off, cancel (M6, W30)
cargo run -p smelt --example du_command_demo      # the du command surface demo
cargo run -p smelt --example json_cli_demo        # the §2.1 --json surface: one schema'd object, the cli.v1 drift check, the planted control
cargo run -p smelt --example run_demo             # the W20 cold path + one hot-reload cycle
cargo run -p smelt --example release_export_demo  # the W22 cold export + the W23 incremental cycle
cargo run -p smelt --example gc_command_demo      # the W24 collection with live and stale leases
cargo run -p smelt --example test_command_demo    # the W27 selection + fork-server execution cycle
cargo run -p smelt --example watch_demo           # the W30 speculate-on-save cycle: cold start → save → settle → warm serve (record + reuse gate) → cancel
cargo run -p smelt --example build_command_demo   # the M2 slice-1 build lifecycle: cold rebuild → no-op answer → one-edit rerun (text + --json)
cargo run -p smelt --example why_command_demo     # the recorded-reads explanation: pre-build refusal → build → edit → the group-by-group diff (text + --json)

cargo run -p xtask -- corpus gen --crates 50 --loc 10000 --fanin 3  # §4.3 CORPUS-50 (W02)
cargo run -p xtask -- bounds --check          # run the cas benches, probe the no-op seam, rule the launch verdict, record perf/bounds.json (W02/W31)
cargo run -p xtask -- corpus rg               # materialize CORPUS-RG: ripgrep at the pinned revision, through the real git edge (W31 corpus tier)
cargo run -p xtask -- bounds --warm-edit      # the §4.1 warm-edit row over a real driver build (leaf edit, INV-04 granularity, W31 corpus tier)
cargo run -p xtask -- bounds --cascade        # the §4.1 cascade row: a root edit reaching every unit (W31 corpus tier)
cargo run -p xtask --example corpus_demo      # the corpus generator demo
cargo run -p xtask -- gate g2                 # the row-M2 gate harness: identity, fallback, why (W15)
cargo run -p xtask -- gate g3                 # the row-M3 gate harness: run-build, hot-edit (W20)
cargo run -p xtask -- gate g4                 # the row-M4 gate harness: cross-checkout byte identity (W25)
cargo run -p smelt-image --example relayout_demo   # the W21 slot-overflow relayout + D-08 registration demo

cargo run -p smelt-driver --example metadata_bridge_demo  # the W08 live bridge demo
cargo run -p smelt-driver --example incremental_demo      # the W09 warm dep-graph demo
cargo run -p smelt-driver --example build_script_demo     # the W32 build-script execution half (§3.2)
cargo run -p smelt-driver --example registry_build_dep_demo  # the §3.2 registry half: version-only build deps from the local cache
cargo run -p smelt-driver --example native_demo           # the W33 cc-native execution half (§3.3)
cargo run -p smelt-driver --example proc_macro_demo       # the W34 proc-macro host path (§3.1)
cargo run -p smelt-codegen --example identity_demo        # the W10b identity record demo
cargo run -p smelt-codegen --example selection_demo       # the W26 selection record + postings demo
cargo run -p smelt-codegen --example forge_ingots_demo    # the W12/W13 ingot-record + tier demo
cargo run -p xtask --example warm_edit_scale_demo         # the W39 warm-edit rows, both variants, with the plugin-run evidence
cargo run -p xtask --example ref_kit_demo                 # the W39 measurement kit end-to-end on a dev-sized battery
cargo run -p smelt-driver --example poll_tick_demo        # the W39 FE-boundary poll-latency row over the two-crate fixture
```

### Measuring (the §4.3 protocol)

`cargo run -p xtask -- bounds [--check] [--warm-edit] [--plugin] [--cascade]`
runs the cas benches through the real `cargo bench` edge, probes the §2.1
no-op seam, and records `perf/bounds.json` with the INV-12 tuple (commit,
runner class, corpus, command) per row — development-class numbers gate
nothing (§4.3/INV-12). `--warm-edit` records the §4.1 warm-edit row over a
generated corpus (the stock path); `--plugin` adds the plugin-path variant:
the `-Zcodegen-backend` dylib located through the CLI's own locator, the real
two-phase warm cycle (FE plugin attempt + CG stock re-invocation), and the
plugin-run evidence — the fallback/identity records the plugin's own
sessions wrote into the corpus's records store — named in the row. A
granularity breach refuses to record; the INV-04 rule is never relaxed into
a number.

#### The one-command measurement kit (`xtask ref-kit`)

The maintainer's reference run is one command on the reference Mac:

```
cargo run -p xtask -- ref-kit --out perf
```

The kit runs the full §4.3 battery — the cas benches, the no-op probe, the
warm-edit row in BOTH variants on the plan's CORPUS-50 (`--crates 50 --loc
10000` by default), the cascade row, the row-M4 cross-checkout gate, and the
§2.3.6 FE-boundary poll-latency row — detects the runner class (`REF-MAC`
only on the reference macOS arm64 host, detected, never claimed) and writes
`perf/ref-kit.json` with the INV-12 tuple per leg. Any other host records
`DEV-SANDBOX` honestly; the REF-MAC/D-09/cross-host numbers stay not-run
until the maintainer's run (§0).

## Posture

Zero telemetry, local-only — the posture the §5 G6 gate line names
("zero-telemetry/local-only posture documented"), stated here:

- The seven CLI commands (`build run test watch why du gc`) read and write
  only what the checkout and its `target/` hold: the CAS arena, the
  incremental stores, the `run/leases/` protocol files, locally spawned
  `smelt-driver worker` processes, shared-memory mappings (`memfd`/`mmap`),
  and the watcher's `inotify`/`kqueue` descriptors. The binary takes no
  endpoint argument and dials nothing; the tree carries no crash reporter,
  update check, or usage counter (its only socket code is
  `crates/smelt-cas/src/remote.rs`).
- The one network seam is §2.2.5's remote CAS, opt-in operator machinery:
  the client dials only the address the caller passes, verifies the D-06
  statement before any payload byte (INV-11), samples recomputes the hits,
  and machine-path-scans before publish; the matching server binds where
  the operator — or the tests, on loopback — points it. Unused, nothing
  listens and nothing dials.
- `xtask corpus rg` fetches the pinned ripgrep revision (`RG_PIN`) through
  the real git edge — operator-invoked corpus materialization (§4.3), not
  telemetry. Everything else is local files, local processes, local memory;
  measurement artifacts land in the checkout's `perf/` and nowhere else.


Toolchain: `rust-toolchain.toml` pins nightly (the plan's own header: "pinned
nightly, zero rustc source patches") with the `rustc-dev` component for the
driver crates; the cas and CLI crates stay on the workspace
`rust-version = 1.88`, edition 2024. Clippy pedantic is denied
workspace-wide; the tree carries no `#[allow]`/`#[expect]` attributes.

[`Store`]: crates/smelt-cas/src/engine.rs
[`MemoryStore`]: crates/smelt-cas/src/memory.rs
[`FileStore`]: crates/smelt-cas/src/filemap.rs
[`lookup`]: crates/smelt-cas/src/index.rs
[`ReferenceModel`]: crates/smelt-cas/src/model.rs
[`Image`]: crates/smelt-cas/src/image.rs
[`ImagePlan`]: crates/smelt-cas/src/image.rs
[`Image::publish_journal`]: crates/smelt-cas/src/image.rs
[`Release`]: crates/smelt-cas/src/release.rs
[`Link`]: crates/smelt-cas/src/release.rs
[`Graph`]: crates/smelt-cas/src/ingest.rs
[`Jobserver`]: crates/smelt-cas/src/jobserver.rs
[`Watcher`]: crates/smelt-cas/src/watch.rs
[`Certificate`]: crates/smelt-cas/src/watch.rs
[`CasFileLoader`]: crates/smelt-cas/src/vfs.rs
[`CasMetadataLoader`]: crates/smelt-cas/src/metadata.rs
[`CasIncrSession`]: crates/smelt-cas/src/incremental.rs
[`BoundsReport`]: crates/smelt-cas/src/bounds.rs
