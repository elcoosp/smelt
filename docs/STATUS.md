# SMELT-CORE status handoff

Machine-readable reconciliation handoff so the next session does not re-audit
W00–W38. Base commit: `3baaf722871ae1d2950cc83a2cc82417ee0530a2`
(2026-12-13; advanced from `e94d68e` by the W37/W38 delivery's front-matter
ratchet). The §5 per-order markers in `docs/ARCHITECTURE.md` carry the
2026-12-13 Phase P8 authored snapshot (W35–W39, acceptance lines verbatim
from the authoring); this table is the live truth. "stale-plan-done" =
landed in code by the baseline audit while §5 still said
NOT-STARTED/IN-PROGRESS (the drift the §5 front-matter ratchet closes).

| Order | Status | Sha / ref | Date | Next |
| --- | --- | --- | --- | --- |
| W00 | DONE | `61a2e1f`/`eb5ebbf` | 2026-12-07 | — |
| W01 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | REF-MAC lane not-run in sandbox |
| W02 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W03 | DONE | baseline audit | 2026-12-07 | — |
| W04 | DONE | baseline audit | 2026-12-07 | — |
| W05 | DONE | `32bc6c2`/`cbd2895` | 2026-12-07 | — |
| W06 | DONE | `01a22e7`/`00a83c9` | 2026-12-07 | — |
| W07 | DONE | baseline audit | 2026-12-07 | — |
| W08 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W09 | DONE (this session) | `06b274c` | 2026-12-11 | fold-transient root-caused + closed (see §5 note); REF-MAC budget not-run |
| W10a | DONE | `77d12a1` | 2026-12-07 | — |
| W10b | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W11 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W12 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W13 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W14 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W15 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | — |
| W16–W21 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | image/run/macOS lanes not-run in sandbox |
| W22–W25 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | release/gc; cross-host identity not-run |
| W26–W28 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | remote CAS ed25519; REF-MAC not-run |
| W29–W31 | DONE (stale-plan; W31 closed this session) | `eb5ebbf` / `06b274c` | 2026-12-07 / 2026-12-11 | launch-gate REF-MAC measurement not-run |
| **W32** | **DONE (this session)** | `06b274c` | 2026-12-11 | build-script execution half (§3.2); m7_build_script green |
| **W33** | **DONE (this PR)** | this PR | 2026-12-12 | cc native execution half (§3.3); real `cc`-crate fixture (vendored) + shim passthrough + build-dep slice; m7_cc_native green (10) |
| **W34** | **DONE (this PR)** | this PR | 2026-12-12 | proc-macro host path (§3.1); §3.1 checkout-local clause live in the real path (manifest-reader classification + checkout identity); m7_proc_macro green (6) |
| **W35** | **DONE (this PR)** | this PR | 2026-12-13 | multi-file crate sources + per-manifest edition (§5 Phase P8); full src/ tree ingest, `[lib] path`, VFS-served mod/`#[path]`/include, edition in unit key + argv; m8_multi_file_sources green (4, planted read-list control) |
| **W36** | **DONE (this PR)** | this PR | 2026-12-13 | registry closure for normal dependencies (§5 Phase P8); external lib units scheduled + resolved via decide_registry_source (recursive, version-pinned, honest cache-miss refusal); m8_registry_closure green (3, neighbor-version planted control); the closure ruling records `resolved`/precise refusal (xtask bounds) |
| **R1 (rider)** | **DONE (this PR)** | this PR | 2026-12-13 | W14 overlap witness re-pinned structural: harness `workers: 4`, the Waiting arm's FE gate no longer waits on dependency codegen (the §2.3.6 edge rule at the queuing level), the joint `(Fe, Ok)` harvest defers to the CG when `cg_open` does not hold, and the plugin's records-store commits take a cross-process `flock` (two concurrent front-ends no longer clobber each other's fallback records); the assert fires on this 2-core host |
| **R2 (rider)** | **DONE (this PR)** | this PR | 2026-12-13 | README intro rewritten to the five-crate pinned-nightly reality; the two `### Phase P7` headers merged into one (frozen-snapshot wording kept); this table's base sha advanced to `e94d68e` |
| **W37** | **DONE (this PR)** | this PR | 2026-12-13 | bin targets through the stock path (autobin/`[[bin]] path`/`src/bin` discovery, own-lib edges, CG-only stock bins, cross-checkout-exe byte identity); `smelt run` executes the real binary cold (spawned child, observed stdout + exit status); `smelt build` loads the plugin by default (the maintainer decision, `--no-plugin` escape, recorded stock fallback); m8_bin_targets green (7) |
| **W38** | **DONE (this PR)** | this PR | 2026-12-13 | the no-plugin CORPUS-50 measurement surfaced a pre-existing mid-flight-probe bug (length-only stability → torn metadata commits → rustc `StableCrateId` collisions at width ≥2); the probe now compares content keys; the all-P pool shaping landed on the measured rows (see `m8_small_host_shape`); W14 witness stays pinned at workers: 4 |
| **R1 (rider)** | **DONE (this PR)** | this PR | 2026-12-13 | the plugin's `CommitLock` lock path crossed the FFI without a NUL terminator (latent open-failure UB the plugin-default build exercises on every lib unit); it rides a `CString` now, with the errno named |
| **W39** | AUTHORED (queued) | §5 Phase P8 | 2026-12-13 | warm-edit measurement scale-up — NEXT session executes, do not STOP for lack of eligible work |

## Prior session's contribution (base `06b274c`, 2026-12-11)

- **W32 · build-script execution half (§3.2) — DONE.** Real spawned process
  (`build.rs` → host binary via worker → sandboxed spawn), `cargo:` directive
  parsing, `drive_rerun` decision layer, `OUT_DIR` → CAS, reader-key join.
  Acceptance: `crates/smelt-driver/tests/m7_build_script.rs` (5 tests, real
  rustc/build-script processes; 10/10 reliable).
- **W09/W31 warm-edit fold-transient — root-caused + closed (perf).**
  `materialize_metadata_container` skip, `restore_rlib_from_cas`, FE-defer
  to CG harvest. `xtask bounds --warm-edit` records the row
  (units_rebuilt==1, warmup_anomalies==0) on CORPUS-9-DEV fanin-3.
  `a_reuse_clean_warm_path_measures_the_row` requires Ok;
  `a_fanin3_warm_edit_rebuilds_exactly_the_leaf` added.

## This session's contribution (base `e94d68e922727a19691005c61c9f84c65da7dc49`, 2026-12-13)

- **W35 · multi-file crate sources + per-manifest edition (§5 Phase P8) —
  DONE.** `smelt_cas::ingest` carries the per-manifest facts: `Edition`
  (2015/2018/2021/2024, cargo's 2015 default, unknown spellings refuse),
  `TargetSpec.path` (the `[lib] path` override) and `TargetSpec.proc_macro`,
  the edition folded into the unit key (a manifest that moves editions
  lands in a new generation), and cargo's naming rules (`[lib]` takes the
  package name even under a path override; a `[[bin]]` takes the path
  stem). `pool.rs::ingest_sources` ingests each scheduled unit's whole
  source tree (the lib root's directory plus the cargo-default `src/`)
  under canonical checkout-relative names, so the CAS VFS serves `mod
  foo;`/`#[path]`/`include_str!` resolution and the unit's Source
  read-list covers every file; `rustc_args` compiles with the unit's own
  edition. Acceptance: `crates/smelt-driver/tests/m8_multi_file_sources.rs`
  (4 tests: the mod-tree/`#[path]`/`include_str!`/mixed-editions workspace
  builds through real workers; warm no-op + one-module edit rebuilds
  exactly its reach; cross-checkout byte identity over the multi-file
  crates; planted control — a generation record missing a module's read
  is detected and rebuilds).
- **W36 · registry closure for normal dependencies (§5 Phase P8) — DONE.**
  `schedule()` admits the closure's external lib units (the lock's edges
  already reach them); `ingest_sources` resolves a unit whose package is
  not checkout-local through `decide_registry_source` against the local
  cargo registry cache — recursive through the graph's own edges, version-
  pinned, refusing (never guessing) when the cache lacks the exact version —
  and carries the resolved manifest's facts onto the unit (the true edition,
  and the crate name cargo compiles under: a package name's dashes normalize
  to underscores, `find-msvc-tools` compiles as `find_msvc_tools`; a true
  lib rename refuses). One crate name links per build: two scheduled units
  under one `--crate-name` collide and refuse. `xtask bounds`' ruling is a
  REAL resolution attempt now (`corpus_closure_ruling` replaces the blanket
  `corpus_external_closure`): CORPUS-RG records `resolved` with the named
  W37+ boundaries (proc-macro crates, bin targets, feature resolution) or
  the precise refusing package/version. Acceptance:
  `crates/smelt-driver/tests/m8_registry_closure.rs` (3 tests: the
  `cc`→`shlex`+`find-msvc-tools`+`jobserver`+`libc` closure builds cold
  through real workers; warm no-op + member edit rebuilds exactly the
  member; planted control — a lock pinning `libc 0.2.999` against the
  cached `0.2.191` neighbor refuses naming both).
- **R1 · the W14 overlap witness re-pinned structural — the assert fires on
  this 2-core host.** Root causes fixed, in the order they were found: (1)
  the two concurrent front-ends' plugin records-store commits clobbered
  each other (a snapshot-per-commit store with two writer processes loses
  the first writer's fallback record, and INV-01's worker-side check then
  refuses the fallback the diagnostic announced) — the plugin's five
  env-edge record paths now take a cross-process `flock` on a sibling
  `<store>.lock` spanning open→insert→commit→flush; (2) the Waiting arm's
  FE gate was `fe_open && cg_open` — the FE waited for its dependency's
  CODEGEN, the exact over-synchronization §2.3.6 forbids, so the trace was
  fully serialized at any pool width — the FE gate is `fe_deps` alone now
  (the joint `(Fe, Ok)` harvest defers to the CG re-invocation when
  `cg_open` does not hold, keeping the read-list complete); (3) the
  harness runs `workers: 4` (two P-class FE slots). `A.CG ∥ B.FE` overlaps
  recorded on the two-crate probe (`overlaps: [(0, 1)]`, zero violations)
  and on CORPUS-50; the `trace_fully_serialized` single-execution-host
  honesty guard stays. W38 still owns the small-host pool-shape
  measurement.
- **R2 · doc ratchets.** The README intro's monolith-era claim ("this crate
  implements its durable, stable seams on stable Rust") is rewritten to the
  five-crate pinned-nightly + rustc-dev reality; the two `### Phase P7`
  headers in `docs/ARCHITECTURE.md` are merged into one (frozen-snapshot
  wording kept); §5 gains the Phase P8 authoring ratchet and the W35–W39
  orders (acceptance lines verbatim); this table's base sha advances to
  `e94d68e`.

## Prior delivery's contribution (base `56d4b8c351e68415fbf10e9078c595ae608f06cd`, 2026-12-12)

- **W33 · cc native execution half (§3.3) — completed to its acceptance
  line.** The shim routes non-compile invocations through (`route_cc_argv` /
  `ShimRun::Passthrough`: `--version` queries, `-E`/`-c`-without-`-o` flag
  probes reach the real compiler verbatim, exit status propagated); the
  §3.2 build-script compile gained its build-dependency slice
  (`resolve_build_deps`/`compile_build_dep` — vendored path deps compile to
  host rlibs through real workers, `-C metadata` disambiguating the
  sysroot's own `shlex` rmeta) and the sandbox whitelist carries the cargo
  target facts (`TARGET`/`HOST`/`OPT_LEVEL`/`DEBUG`). Acceptance fixture:
  the real `cc` crate (vendored, pinned cc 1.14.0 + shlex + find-msvc-tools,
  offline path deps) — `crates/smelt-driver/tests/m7_cc_native.rs` 10 tests
  green (real rustc/cc processes).
- **W34 · proc-macro host path (§3.1) — the checkout-local clause went live
  in the real path.** `manifest_reader` classifies from the recorded
  read-list; the real checkout identity (`checkout_key`) replaces the
  sentinel; the reuse gate and the stored expansion key through one
  `drive_sandbox` decision; `ProcMacroOutcome.checkout_local` reports it.
  The loader normalizes `..`/`.` lexically (`vfs.rs::normalize`) so a
  relative `include_str!("../Cargo.toml")` resolves through the CAS.
  Byte-identical checkouts of a manifest-reading macro derive distinct
  expansion keys; a plain macro stays content-only reusable.
  `crates/smelt-driver/tests/m7_proc_macro.rs` 6 tests green (red→green:
  the manifest-reading fixture could not even build through the landed
  path). `benches/proc_macro.rs` carries the checkout-local decide row;
  `examples/proc_macro_demo.rs` walks the clause; `benches/native.rs`
  carries the routing row and `examples/native_demo.rs` the passthrough.

## Not-run (honest, §0 environment honesty)

- REF-MAC launch-gate (G6) measurement — sandbox is REF-LNX-class.
- D-09 forge 4.13 s baseline re-measure — not run.
- macOS arm64 lane (W01/W18) — not run in sandbox.
- `cargo test --workspace --all-features` full suite — m2_sched_real
  (CORPUS-50) is slow; run green in this sandbox.
- W34's Wasmtime/micro-VM sandbox ideal (§3.1) — deferred research, flagged.
- Registry build dependencies (non-path) — the §3.2 build-dep slice
  compiles vendored path deps; a registry build dep refuses honestly
  (its source is not in the checkout).
  **Resolved after this table was written** (`7c896fe`–`278afb1`,
  2026-12-12): the lock's pinned registry rows now resolve against the
  local cargo registry cache (`decide_registry_source`,
  `crates/smelt-driver/src/build_script.rs`), refused (never guessed) when
  the cache carries only a neighboring version; recursive registry-dep
  walks resolve the same way. Acceptance:
  `crates/smelt-driver/tests/m7_registry_build_dep.rs` (5 tests); demo:
  `examples/registry_build_dep_demo.rs`. The bullet above is kept as the
  pre-landing record.

## Gates (this session, base `56d4b8c`)

- `cargo fmt --all --check` — green.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings -W clippy::pedantic` — zero warnings.
- allow-scan (`grep -rnE '#!?\[(allow|expect)\(|cfg_attr\([^)]*_allow\(' crates/`) — empty (only the workspace `[lints.clippy]` `improper_ctypes_definitions` scoped allow with rationale).
- `cargo test --workspace --all-features` — green; `cargo test --workspace --benches --all-features` — green.
- New + affected tests: m7_cc_native (10), m7_proc_macro (6), m7_build_script (5), smelt-driver lib (27), benches (native routing row, proc_macro checkout-local row).
