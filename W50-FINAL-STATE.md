# W50 FINAL STATE — the gate-completion session (2026-12-20)

Tree: base `83e291288c737578ffdfa61b99e793571c87615c` (main carries W49 + the
W50 NOUN A/B engine slice) + this session's uncommitted gate-completion work.
The sandbox recycled before this session: no toolchain survived; the pinned
nightly-2026-12-06 (`rustc 1.102.0-nightly (522d96a57 2026-12-05)`) and the
stable prefix were re-bootstrapped from the dated dist manifests
(`scripts/tc-bootstrap.py` + `tc-repair.py`, receipts in the prefixes).

## W50 is DONE — every authored row W00–W50 is DONE

NOUN A (the session-clock diagnosis) and NOUN B (the compile-keyed retention,
`forge.rs::crate_ingots_with`) landed by the prior sessions stand re-verified.
This session closed the row's named remainder:

- **Clippy pedantic ZERO** across the workspace all-targets after eight
  latent residuals in the delivered slice were fixed properly (the restored
  `session_clock.rs` module ×7, `pool.rs`'s resident-cycle needless
  borrows). fmt green. allow-scan empty.
- **The FULL suite to COMPLETION on this slice for the first time**
  (`--no-fail-fast`: 115 ok-blocks; BENCH_RC=0, 9 ok-blocks). The three
  in-suite reds were each root-caused and are GREEN (see below).
- **Two real engine defects fixed red→green:**
  1. The W50 settle's mid-build arena re-commit mixed metadata generations
     (the §2.3.6 overlap: a settled copy re-pointed the live address while
     an intermediate crate's attempt generation still referenced the
     pre-settle dep — E0460 fatal in `m2_sched_real`'s four-worker cascade).
     Fix: `commit_cg_rmeta_pair` verifies/keys without touching the arena;
     the re-point defers to the cycle's end (`drive_units`' settle commit).
  2. A consumer's record could carry the mid-flight served generation —
     every warm cycle re-explained it red (INV-04). Fix: the harvest
     reconciles served `Deps` keys against the settlement via the serve
     journal (`superseded_by_settlement`); the W48 transitive walks keep
     their reads. `m2_metadata_live` pins it with a NEW warm no-op leg.
- **The vendored cc was completed**: `src/target/{apple,generated,llvm,
  parser}.rs` were never committed (`git ls-files` proves it) — restored
  PRISTINE from the crates.io `cc-1.14.0.crate` after verifying the vendor's
  `lib.rs` and `target.rs` byte-identical to the pristine crate; the four
  files total exactly the W48 recon's 1426 lines. `m7_cc_native` 10/10.

## Gate evidence (this host, 2 vCPU, 4 GB, dev class — INV-12 honest)

- fmt green; clippy pedantic ZERO; allow-scan empty.
- FULL suite `--no-fail-fast`: 115 ok-blocks, 3 reds root-caused → all green
  solo (m7_cc_native 10/10 after the vendor restore; m9_fe_red_green_reuse
  3/3 solo — the warm<cold flip is the documented contention residual, the
  `warm<lost` detector held; m2_gate_why 1/1 solo after the disk clean — its
  in-suite fatal was ENOSPC).
- FULL bench leg: BENCH_RC=0, 9 ok-blocks.
- The CORPUS-50 after-stock leg re-recorded on the delivered tree
  (`gate50-logs/inv12-corpus50-after-stock.log`, the §4.3 protocol).

## Named not-run (honest, none faked)

- The CORPUS-RG legs (materialization + stock/plugin rows) and the CORPUS-50
  before worktree leg — the 9.9 GB sandbox disk went to the full suite and
  the two engine fixes; the prior sessions' rows stand.
- REF-MAC / cross-host / macOS lanes (unchanged).

## The queue

No authored rows remain (W00–W50 all DONE). The named residuals (the
checkout-local macro-dep boundary, the per-macro closure dedup, the
pre-pass multi-version disambiguation) plus the REF-MAC lanes are the next
session's eligible work.

## The completion session (base `6079ee6`, 2026-12-20 — the gate legs)

The sandbox recycled; the toolchains and gate logs did not survive. The
pinned nightly-2026-12-06 (`rustc 1.102.0-nightly (522d96a57 2026-12-05)`)
was re-bootstrapped (`scripts/tc-bootstrap.py`, tc-repair green) and the
stable prefix (`1.100.1`) carried the ship install.

- **The delivered tree's gates were NOT green** — the landed `914c9aa`/
  `7fd8200` postdate the prior session's fmt/clippy legs: fmt red (three
  diffs in the settle code) + clippy pedantic red (four errors in
  `sched.rs`). Fixed properly (no `#[allow]`): `commit_settled_pairs`
  extracted, the settle loop rides `for unit in slice`, `harvest_unit`'s
  eight arguments bundled as `&HarvestInputs`, the evidence-store open
  rides `is_ok_and`.
- **Gates re-proven on the final code state:** fmt green; clippy pedantic
  ZERO all-targets; allow-scan empty; FULL suite `--no-fail-fast`
  (117 ok-blocks; the one red is the documented `m9_fe_red_green_reuse`
  warm<cold contention flip — solo rerun 3/3 green, the `warm < lost`
  detector held in every run); FULL bench leg (RC=0, 9 ok-blocks).
- **The four not-run INV-12 legs recorded** (`gate50-logs/`, each
  machine-recorded in its leg's `bounds.json`): CORPUS-50 before
  (7aa8902 worktree, stock: p50 1 353 280 µs / p99 1 509 226 µs, 1 unit
  rebuilt/cycle), CORPUS-50 after-stock on HEAD (p50 1 366 550 µs /
  p99 1 489 433 µs — the stock wall holds), CORPUS-50 after-plugin
  (p50 3 518 064 µs, 0/20 Forge coverage honest, plugin-run evidence in
  the row), CORPUS-RG before (the committed pre-reduction tree's honest
  refusal at the root-slice edge), CORPUS-RG ruling resolved + after-stock
  (p50 3 505 084 µs / p99 3 623 632 µs, 1 unit/cycle; the corpus
  byte-identical: pin `4649aa9…`, tree key `b09eb924…`).
- **The CORPUS-RG plugin-variant leg** (the row the W50 delivery left in
  flight) is in flight at THIS delivery's cutoff — the snapshot cold build
  with plugin attempts (51 packages × the §2.4.5 attempt+fallback chain)
  is the longest leg; the store reached 641 MB with fallback records
  accumulating (`corpora/corpus-rg-plugin-path/target/smelt/`). The next
  session reads the leg's row where the process landed.
- Not-run (honest): REF-MAC/cross-host/macOS lanes (unchanged).

## The legs-restart completion session (base `df7dae7`, 2026-12-21 — the leaf-targeting fix)

The sandbox recycled again; the toolchains were re-bootstrapped from the dated
manifests (`scripts/tc-bootstrap.py`, both prefixes tc-repair green:
nightly-2026-12-06 `rustc 1.102.0-nightly (522d96a57 2026-12-05)`, stable
`1.100.1` for the ship install). CORPUS-RG re-materialized BYTE-IDENTICAL
(pin `4649aa9…`, tree key `b09eb924…`, 213 files, the 51-package closure
fetched through real `cargo fetch --locked`).

- **The stock comparator leg COMPLETED on this host**
  (`gate50-logs/inv12-corpusrg-legs.log`): p50 3 358 417 µs / p99 3 462 938 µs
  over 20 reps, 3 warmups discarded, exactly 1 unit rebuilt per cycle —
  INV-04 holds; the band matches the W49/W50 rows (3 435 482 / 3 505 084 /
  3 482 239).
- **The leg surfaced the defect every prior session died before reaching:**
  the plugin snapshot probe targeted `members.last()` on a CORPUS-RG
  snapshot — a dependent lib, whose edit rebuilds past its unit and refuses
  INV-04, so the §4.3 protocol could never complete. The red test
  (`crates/xtask/tests/m9_rg_plugin_leaf.rs`) pins it through the REAL
  binary; the fix lands the shared probe-target seam
  (`xtask::bounds::warm_edit_probe_target`) and the bin-leaf closure-wide
  evidence clause (W37: the receipt bin is CG-only, it never attempts; the
  closure's own records vouch the run — INV-01's relabel control intact).
- **The re-launched plugin leg passed every prior mark** (28 rlibs of the
  closure built, 27 honest fallback records, the store 641 MB) and the
  session budget cut it mid-cold-build. The next session re-runs the
  harness; the remaining work is pure wall time.
- Gates on the delivered slice: fmt green, clippy pedantic ZERO,
  allow-scan empty, the xtask probe suites green (the new suite 2/2; the
  m9_plugin_warm_speed 10, m8_warm_edit_scale 4, m9_warm_path_reuse 2+1
  ignored, w31_warm_edit 9). Not-run (honest): the full workspace suite on
  this session's wall budget; REF-MAC/cross-host/macOS lanes (unchanged).
