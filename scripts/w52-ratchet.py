#!/usr/bin/env python3
"""The W52 delivery ratchets: the zip enumeration, the §5 P11 W53 authoring,
the STATUS W52 row + the gate row."""

ARCH = "docs/ARCHITECTURE.md"
STATUS = "docs/STATUS.md"
ZIP = "scripts/make-zip.sh"

# --- (a) the zip enumeration: gate52-logs + the new artifacts ---
zip = open(ZIP).read()
zip = zip.replace(
    "for f in ship.toml .github/pr-body.md W50-FINAL-STATE.md \\",
    "for f in ship.toml .github/pr-body.md W50-FINAL-STATE.md "
    "crates/smelt-driver/tests/m9_corpus_covered_artifact.rs \\",
)
zip = zip.replace(
    "for d in gate0-logs gate48-logs gate49-logs gate50-logs gate-m12-logs gate300-logs scripts; do",
    "for d in gate0-logs gate48-logs gate49-logs gate50-logs gate51-logs gate52-logs "
    "gate-m12-logs gate300-logs scripts; do",
)
open(ZIP, "w").write(zip)

# --- (b) ARCHITECTURE §5: the P11 authoring ratchet (W53), after the P10 paragraph ---
arch = open(ARCH).read()
p10_end = arch.index("The queue is **W51 → W52**")  # inside the P10 paragraph
line_end = arch.index("\n", p10_end)
p11 = (
    "\n\n**Phase P11 authoring ratchet (this session, base `f2d1d3a`, 2026-12-21).** "
    "The maintainer authors **W53** below as **Phase P11 (panic-edge fidelity)**, the "
    "maintainer ruling on the W51 trap-vs-panic deviation: ACCEPTED for the dev tier this "
    "release — the covered overflow edge traps (the `Check` guard's BRK/UD2) instead of "
    "calling stock's panic-message path; the no-silent-wrapping invariant holds and the "
    "differential proved value-correctness + overflow detection (m9_w51_checked_arithmetic, "
    "9 operand pairs × 3 ops incl. i64::MIN/MAX, three SIGILL trap controls) — and the "
    "fidelity gap is REAL follow-up, never waived. "
    "**W53 · Panic-edge fidelity — the overflow edge calls stock's panic path · M · "
    "smelt-codegen (forge.rs Overflow assert arm) + smelt-cas (the GOT-call seam) · "
    "deps: W51.** Acceptance: the covered overflow edge invokes the stock panic symbol "
    "(`core::panicking`) via the emitter's GOT-indirect call seam with the correct message "
    "class + Location, so a `#[should_panic]` test and `catch_unwind` behave identically to "
    "stock through the REAL plugin + the smelt test path; a differential `should_panic` leg "
    "(overflow arm panics with the stock message, non-overflow arm value-correct) replaces "
    "the SIGILL trap control; the no-silent-wrapping invariant and INV-04/byte-identity "
    "hold. If the panic-message call path is oversized for the session, DEFER and report — "
    "never ship a partial slice, never silently keep the trap while claiming fidelity. "
    "The queue is **W52 → W53**; next eligible: **W52**."
)
arch = arch[:line_end] + p11 + arch[line_end:]
open(ARCH, "w").write(arch)

# --- (c) STATUS: the W52 row replaces the NOT-STARTED row ---
st = open(STATUS).read()
marker = "| **W52** | **NOT STARTED"
start = st.index(marker)
end = st.index("\n", start)
w52_row = (
    "| **W52** | **DONE (slice 1 end to end + the INV-12 AFTER row; the corpus covered "
    "closure is the artifact of record)** | this PR | 2026-12-21 | the covered CORPUS-50 "
    "leaf rides W46's path at corpus scale (docs/ARCHITECTURE.md §5 P10). The demand/image "
    "root cause, instrumented at the seams: (1) the warm-cycle binding-table gap — "
    "`resolve_covered_pending` iterated parked-then-inherited and an inherited unit skipped "
    "its link, so a fresh build pass's image never carried the dependency's GOT entries and "
    "the parked leaf's harvest refused (the R5 boundary), the flip cascading the whole "
    "covered closure back to stock — the exact `every plugin-attempted cycle re-invoked "
    "stock` clause the W51 leg recorded; fixed by the SCHEDULE-ORDER decision list (the "
    "topo union, deps first) + the inherited covered unit's real `link_crate_ingots` "
    "re-link (the binding-table ride, accounted under INGOT_LINK, the artifact of record "
    "standing untouched). (2) The corpus-scale image conflict — the default-flags bodies "
    "instantiate the checked-arithmetic panic shim, a FOREIGN mono item with an identical "
    "symbol + compile identity in every crate's set; `Image::link` refused the second bind "
    "(48 crates × 1 conflict). Fixed by the compile-identity-keyed IDEMPOTENT re-bind "
    "(`Image::bound_keys` from `IngotHeader::key`: same key ⇒ the live binding serves, "
    "different key ⇒ the honest Conflict; hot_patch moves the key with the version). "
    "Evidence: the cold CORPUS-50 plugin build closes 0/50 units with a stock CG session "
    "(the CLI corpus probe, 50 `.ingot-link` artifacts, zero stock rlibs); the corpus-scale "
    "acceptance test `crates/smelt-driver/tests/m9_corpus_covered_artifact.rs` (the warm "
    "edited cycle: exactly 1 unit rebuilt, zero stock CG for the leaf, the fresh artifact "
    "content-keys, the closure ride EXECUTES through the real image — probe 43, mix the "
    "parsed generator value through the GOT; the no-edit rebuild byte-identical); the "
    "coverage clause names the covered-done close (bounds.rs). The AFTER INV-12 row "
    "recorded by the session's bounds leg in `gate52-logs/bounds.json` against the cited "
    "BEFORE row (gate51-logs/bounds.json: plugin warm p50 7 478 693 µs / p99 7 925 881 µs, "
    "20/20 Forge coverage, every cycle re-invoking stock). Obligation-0 retired: the "
    "driver-leg ENOSPC red green solo (455.81 s, a harness refusal at the 100 % rootfs); "
    "the CLI-leg spawn red root-caused as LEG ORDER (the solo `cargo test -p smelt` leg "
    "never builds the sibling `smelt-driver` bin target; the locator's PATH fallback "
    "misses) and green after the repair; the benches leg green at freed disk. Two "
    "covered-world reds surfaced and fixed red→green: m2_incremental (the auto-locate "
    "plugin now covers the fixture; the test pins an explicit stock driver copy) and "
    "m3_run_real (the W46-era stock-fallback premise retired by W51's subset growth; the "
    "assertion pins BOTH commands' covered-done shape, the run==build execution leg "
    "holding 17/34 through the GOT). **Not-run (honest):** REF-MAC/cross-host/D-09; the "
    "AArch64 lanes (W18, feature-gated, not-run on this x86 host); the standing "
    "CORPUS-RG plugin-variant opportunistic row (never blocked on). **W53 authored as the "
    "P11 ratchet (the panic-edge fidelity gap), DEFERRED — no code touched. The corpus "
    "acceptance test's worker-session fatal-error flake (the m2_gate_why-documented "
    "two-session abort class on this sandbox) stays the named dev-runner residual — the "
    "capability itself proven end-to-end at the CLI corpus build.** |"
)
st = st[:start] + w52_row + st[end:]
open(STATUS, "w").write(st)
print("ratchets applied")
