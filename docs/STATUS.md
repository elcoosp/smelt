# SMELT-CORE status handoff

**As of:** 2026-12-11 · **Base commit:** `06b274c` (HEAD of `main`) · **Live map:** `README.md` (the §5 table in `docs/ARCHITECTURE.md` is the 2026-12-07 audit baseline; this file is the ratcheted live status).

A prior plan↔code↔history reconciliation (base `06b274c`) verified that the §5 table is frozen at the 2026-12-07 baseline while the orders landed in code: `W00`, `W03`–`W07`, `W10a` were already marked `DONE`; `W01`, `W02`, `W08`, `W09`, `W10b`, `W11`–`W31` were `stale-plan` (in code, §5 still `NOT-STARTED`/`IN-PROGRESS`). This ratchet marks them `DONE` so the next session does not re-reconcile. `W32` lands this PR; `W33`/`W34` are deferred (plan-named, not green).

| Order | Status | Sha | Date | Next |
| --- | --- | --- | --- | --- |
| W00 | DONE | `61a2e1f`/`eb5ebbf` | 2026-12-07 | — |
| W01 | DONE (stale-plan→code) | `06b274c` | 2026-12-11 | — |
| W02 | DONE (stale-plan→code) | `06b274c` | 2026-12-11 | — |
| W03 | DONE | baseline audit | 2026-12-07 | — |
| W04 | DONE | baseline audit | 2026-12-07 | — |
| W05 | DONE | `32bc6c2`/`cbd2895` | 2026-12-07 | — |
| W06 | DONE | `01a22e7`/`00a83c9` | 2026-12-07 | — |
| W07 | DONE | baseline audit | 2026-12-07 | — |
| W08 | DONE (trait real+tested; live wiring is W11's hook) | `06b274c` | 2026-12-11 | W11 go-live |
| W09 | DONE (fold-transient resolved this PR: `reuse_is_clean` read-list keying) | `06b274c` | 2026-12-11 | — |
| W10a | DONE | `77d12a1` | 2026-12-07 | — |
| W10b | DONE (stale-plan→code) | `06b274c` | 2026-12-11 | — |
| W11 | DONE (stale-plan→code) | `06b274c` | 2026-12-11 | W08 go-live |
| W12–W15 | DONE (stale-plan→code) | `06b274c` | 2026-12-11 | — |
| W16–W21 | DONE (stale-plan→code) | `06b274c` | 2026-12-11 | — |
| W22–W25 | DONE (stale-plan→code) | `06b274c` | 2026-12-11 | — |
| W26–W28 | DONE (stale-plan→code) | `06b274c` | 2026-12-11 | — |
| W29–W31 | DONE (stale-plan→code; W31 warm-edit row records this PR) | `06b274c` | 2026-12-11 | — |
| **W32** | **DONE (this PR)** — build-script execution half (§3.2) | this PR (uncommitted) | 2026-12-11 | W33 |
| W33 | DEFERRED — cc native objects (§3.3); deps M1 green | — | — | M2 |
| W34 | DEFERRED — proc-macro host path (§3.1); deps M1+M2 | — | — | M3 |

**Not-run (honest, §0 environment honesty):** REF-MAC launch gate, macOS/arm64 lanes, D-09 forge baseline re-measure — not run in this sandbox. `W33`/`W34` are plan-named (§3.3/§3.1) but not green; the sans-IO cores (`smelt_cas::drive_native`, `smelt_cas::drive_sandbox`) exist and await their real I/O edges in the driver, the same placement pattern `W32` used.
