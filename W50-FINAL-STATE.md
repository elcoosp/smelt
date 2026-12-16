# W50 FINAL STATE — the 2026-12-16 second session's slice (carried forward)

Tree: base `f7e7a8227120c5e1f6095aef4815cafe4f12a0a4` (main carries the W50
NOUN A/B engine slice) + this session's uncommitted W50 work. The sandbox
recycled between sessions: the toolchains, scripts/, gate50-logs/, and the
untracked session files died — this session re-established everything and
re-proved it on the current host.

## Landed (all green on the current host)

- `crates/smelt-cas/src/session_clock.rs` restored (the committed
  `f7e7a82` declared the module without the file — the tree did not even
  compile). The rows: `fe_attempt`, `fe_evidence` (+ the
  `prior_store_open`/`retention_walk` split), `incr_save`, `incr_publish`,
  `evidence_retained`, `evidence_derived` — env-named clock file
  (`SMELT_SESSION_CLOCK`, pid fallback), the fallback-records rule.
- The NOUN A/B records rebuilt: `m9_warm_load_diagnosis` 2/2, 
  `m9_warm_load_reduction` 1/1 (cold derives 6146 / retains 0 → warm 1 /
  6145, full coverage preserved, INV-04 holds).
- The detector pair re-proven 10/10: `m9_fe_red_green_reuse` isolated RC=0
  + three 3×-concurrent copies all RC=0 (LEAF_BODIES=6144, estimator
  untouched).
- CORPUS-50 §4.3 legs on BOTH commits (gate50-logs/inv12-corpus50-*.log):
  before stock p50 1 410 329 µs; after stock 1 382 405 / plugin 3 276 946
  (0/20 Forge coverage — the generated leaf's `checked_add` bodies refuse
  the D-04 v1 subset; the retention cannot engage on this corpus's leaf).

## Engine fixes the legs surfaced (each with the failing shape recorded)

1. The CG stock re-invocation emits `link,metadata` + re-commits the pair
   at harvest — the attempt's stale `.rmeta` shadowed the fresh rlib in
   every `-L` metadata walk (rustc's locator prefers the standalone
   `.rmeta`) — the E0460 the BEFORE plugin leg refused at 7aa8902.
2. The phantom implicit-lib removal generalized past `len() == 1`
   (ripgrep's root manifest declares `[[bin]]` + `[[test]]` beside the
   parser's default — the W49 probe's CORPUS-RG shape; the committed W49
   `rg-net` probe leg FAILS at its own base without it, so the W49 row's
   probe numbers rode uncommitted code).
3. The corpus snapshot copies symlinks (ripgrep's `HomebrewFormula`).

## Named remainder (none faked)

- NOUN C2: the CORPUS-RG legs — the next boundary is the closure's
  build-script spawn refusal (`gate50-logs/inv12-corpusrg-after.log`).
- FULL suite + bench to completion; clippy pedantic zero-warn
  confirmation; the diagnosis flake re-confirmation under the suite shape.
- The demo run (`crates/smelt-driver/examples/warm_load_reduction_demo.rs`
  — written, not yet executed).
- ship validate on stable (the stable toolchain is bootstrapped at
  /home/z/my-project/.toolchains/stable, tc-repair green ×2; the
  `cargo install --git https://github.com/elcoosp/ship` step did not fit
  the session's remaining budget).
- REF-MAC / cross-host / macOS lanes (unchanged).
