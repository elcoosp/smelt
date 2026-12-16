# W49 FINAL STATE — ship-validate handoff (re-established 2026-12-16)

This file is the W49 handoff's own operating note: the ship-validate steps
the delivery owes, the disk profile the gates must respect, and the flake
rerun rules. The sandbox recycled between sessions; the prior workspace,
its toolchain prefix, and this file itself did not survive, so the
re-establishing session recreates it from the recorded procedure (the
STATUS.md W49 row and the task's §2 Obligation 0) and re-proves every step
on the current host. Everything below is THIS session's own rerun.

## Tree

- Base: `7aa89020ca31af29a05795747c11351db5e2093f` (main carries the W49
  delivery as the landed `feat: corpus rg build` commit above the pinned
  `9e26aa22de7ccfd7f8376504a75ca44ce9e7a0f6`).
- The W49 delivery's ship.toml/pr-body were authored but ship validate
  never ran (the stable toolchain bootstrap + cargo install were
  interrupted by the disk/suite cycles). The validation is the session's
  FIRST obligation, before any new row.

## Ship-validate steps (this session's rerun)

1. **Nightly toolchain** (the workspace build): `scripts/tc-bootstrap.py`
   parses `https://static.rust-lang.org/dist/2026-12-06/channel-rust-nightly.toml`
   (manifest-version 2 — the flat top-level
   `channel-rust-nightly-2026-12-06.toml` is 404 on the CDN) for the exact
   tarball URLs + SHA256s, and extracts the components into the
   workspace-local prefix `/home/z/my-project/.toolchains/nightly-2026-12-06`
   (`rustc 1.102.0-nightly (522d96a57 2026-12-05)` — the same compiler
   report the W48-gates session recorded). Components: rustc, rust-std,
   cargo, clippy-preview, rustfmt-preview, rustc-dev (the six every gate
   exercises; `llvm-tools-preview` is pinned in `rust-toolchain.toml` but
   no gate command consumes it — re-extract it with the same script if a
   coverage lane ever needs it). `scripts/tc-repair.py` verifies the
   prefix clean (binaries answer, std sits in rustlib, the rustc-dev
   private crates are present).
2. **Stable toolchain** (the ship install — never install ship on the
   nightly): the same bootstrap over the current `channel-rust-stable.toml`
   into `/home/z/my-project/.toolchains/stable`
   (`rustc 1.100.1 (20ddd0171 2026-11-25)`), then **two tc-repair passes**
   (pass 1 repairs whatever fails verification; pass 2 is the independent
   re-verification that must exit 0) — the rust-std probe failed once on
   the first merge (a hash-suffixed `libstd-*.rlib` the pass-1 probe
   missed), the repair re-extracted, pass 2 verified clean.
3. **ship install** on the stable toolchain:
   `cargo install --git https://github.com/elcoosp/ship --locked`
   (separate `CARGO_HOME` from the workspace build's).
4. **ship validate** on the dirty tree (ship.toml at the repo root,
   pr_body = `.github/pr-body.md`, base_commit = the actual
   `git rev-parse HEAD`); fix every error and re-run until exit 0. The
   manifest lists exactly one [[commit]] per dirty file, dependency order
   (diagnosis → fix → measure → test → example → docs), Conventional
   Commits subjects ≤ 72.
5. **Zip**: `scripts/make-zip.sh <name>.zip` — `git ls-files` plus the
   explicit untracked enumeration (ship.toml, .github/pr-body.md, the
   final-state docs, the gate logs, vendor/); it never relies on
   `--others --exclude-standard`. Proof: the spine files
   (Cargo.toml/Cargo.lock/.gitignore/ci.yml) ride, no `.git/` or `target/`
   escape.

## Disk profile (this host)

- 9.9 GB rootfs; the two toolchain prefixes + the ship install leave
  ~5.4 GB free at session start. The gates run phase-split with
  `cargo clean` between legs, `CARGO_INCREMENTAL=0`, the ≥3 GB preflight,
  and dead-debris sweeps (`/tmp/smelt-*`, `/tmp/tc-*`) at every boundary —
  never mid-run deleting a live corpus or a gate's own scratch.
- The corpora are generated, never shipped in the zip: CORPUS-50 by
  `xtask corpus gen --crates 50 --loc 10000 --fanin 3`, CORPUS-RG by
  `xtask corpus rg` (the pinned ripgrep checkout + the fetched closure;
  byte-reproducible, the receipt + tree key ride the gate logs).

## Flake rerun rules (carried from the W47-gates precedent)

- A timing-arm red in a parallel batch reruns SOLO
  (`--test-threads=1` or the binary alone) before it is believed.
- The detector pair (`warm < lost`) reads the dedicated
  `session_wall_us` row, minimums over five fresh lineages — the
  estimator and the samples stay untouched; a fixture-tuning change to
  `LEAF_BODIES` (locked 6144) is forbidden.
- The reuse pair's 3×-contention fragility is the named W47 residual —
  W50's warm-load reduction attacks it; until the reduction lands green,
  no new row starts.
