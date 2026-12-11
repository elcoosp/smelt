# SMELT-CORE status handoff

Machine-readable reconciliation handoff so the next session does not re-audit
W00–W31. Base commit: `06b274c0951b14919e85e17a72225ac019fbf9ff`
(2026-12-11). The §5 per-order markers in `docs/ARCHITECTURE.md` are the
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
| **W33** | **DEFERRED** | — | — | cc native CAS (§3.3); deps W32 met; drive_native core exists to wrap |
| **W34** | **DEFERRED (stretch)** | — | — | proc-macro host path (§3.1); drive_sandbox core exists to wrap |

## This session's contribution (base `06b274c`)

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

## Not-run (honest, §0 environment honesty)

- REF-MAC launch-gate (G6) measurement — sandbox is REF-LNX-class.
- D-09 forge 4.13 s baseline re-measure — not run.
- macOS arm64 lane (W01/W18) — not run in sandbox.
- `cargo test --workspace --all-features` full suite — m2_sched_real
  (CORPUS-50) is slow; driver/cas/smelt/xtask lanes run green individually.
- W33 (cc native) / W34 (proc-macro host) — deferred; cores
  `drive_native`/`drive_sandbox` + `Tag::NativeObject`/`Method::Copy`/
  `FallbackRecord` exist to wrap.

## Gates (this session, base `06b274c`)

- `cargo fmt --all --check` — green.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings -W clippy::pedantic` — zero warnings.
- allow-scan (`grep -rnE '#!?\[(allow|expect)\(|cfg_attr\([^)]*_allow\(' crates/`) — empty (only the workspace `[lints.clippy]` `improper_ctypes_definitions` scoped allow with rationale).
- New + affected tests green: m7_build_script (5), w31_warm_edit (9), m2_driver, m2_incremental, m2_metadata_live, m2_gate_identity, m2_gate_why, smelt-cas lib (88), smelt lib (17).
