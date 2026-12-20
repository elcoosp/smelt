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
