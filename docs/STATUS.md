# SMELT-CORE status handoff

Machine-readable reconciliation handoff so the next session does not re-audit
W00–W34. Base commit: `56d4b8c351e68415fbf10e9078c595ae608f06cd`
(2026-12-12). The §5 per-order markers in `docs/ARCHITECTURE.md` are the
frozen `eb5ebbf` (2026-12-07) baseline snapshot; this table is the live
truth. "stale-plan-done" = landed in code by the baseline audit while §5
still said NOT-STARTED/IN-PROGRESS (the drift the §5 front-matter ratchet
closes).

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
| W08 | DONE (stale-plan) | `eb5ebbf` | 2026-12-07 | trait real, unwired slice-1 (plugin = W11) |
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

## This session's contribution (base `56d4b8c351e68415fbf10e9078c595ae608f06cd`, 2026-12-12)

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
