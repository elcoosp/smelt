# perf/ — the measured-baseline ratchet (W60)

This directory holds the perf ratchet's pinned baselines. The rest of
§4.1's numbers are derived arithmetic; the rows here are real
measurements on one named host, re-measured by a script and checked by a
gate that fails when a row drifts.

## Files

| file | role |
|---|---|
| `baselines.json` | pinned rows: command, commit, host, p50, tolerance, floor |
| `../scripts/perf-measure.py` | measures the CLI rows and emits a canonical report |
| `../scripts/perf-ratchet.py` | reads a report + `baselines.json`, prints PASS/FAIL/SKIP, exits 1 on FAIL |

`perf/bounds.json` (when written by `xtask bounds`) is also a valid report
for the ratchet: see "Matching" below.

## `baselines.json` schema (`smelt.perf.baselines.v1`)

Top level:

| key | meaning |
|---|---|
| `schema` | `"smelt.perf.baselines.v1"` |
| `runner_class` | `"DEV"` — a developer host, not REF-MAC; no launch claim is read from these rows |
| `runner_class_notes` | prose on what the class means |
| `host` | the host label every row was pinned on (`mac-mini-m4-macos-arm64`) |
| `commit` | the pinned commit (`git rev-parse HEAD` at the measurement) |
| `protocol` | how the p50 is taken (3 warmups discarded, 21 measured samples) |
| `rows` | the pinned rows, below |

Each row:

| key | meaning |
|---|---|
| `id` | the match key; identical to the report row's id |
| `command` | the exact reproducible command that produces the measurement (informational: the ratchet prints it, never runs it) |
| `commit` | the commit this baseline was measured on (40-hex) |
| `unit` | `ms` or `us` — must match the report row's unit |
| `baseline_p50` | the measured p50 at the pinned commit |
| `tolerance_pct` | the band: `baseline_p50 * (1 + tolerance_pct / 100)` |
| `floor_max` | an absolute cap; `0` or absent means none |
| `host` | the host label the row was pinned on |
| `notes` | optional context |

A row FAILs when the measured value exceeds its tolerance limit **or**
its `floor_max`. A row with no measured value in the report is a SKIP
(never a silent pass); `--strict` makes a SKIP exit non-zero.

## Matching

* **Canonical report** (`smelt.perf.report.v1`, what `perf-measure.py`
  emits): `rows[].id` matches the baseline `id` verbatim; `unit` must
  agree with the baseline row.
* **xtask bounds report** (`perf/bounds.json`): `rows[].bench` becomes
  `bounds:<bench>` (value `duration_us`, unit `us`), and
  `measurements[].metric` becomes `bounds:<slug(metric)>` (value
  `measured_us`, unit `us`) — `"no-op rebuild"` is
  `bounds:no-op-rebuild`.

`--report` may be repeated; measurements merge, later reports winning a
duplicate id.

## The gate

```sh
# measure the CLI rows (needs target/debug/smelt built)
python3 scripts/perf-measure.py --out /tmp/smelt-perf-report.json

# the scoped bounds report carries the no-op probe row
DYLD_LIBRARY_PATH="$(rustc --print sysroot)/lib" ./target/debug/xtask bounds --bench du --perf /tmp/w60-bounds

# the ratchet: exit 1 on any FAIL; --strict also on any SKIP
python3 scripts/perf-ratchet.py --report /tmp/smelt-perf-report.json --report /tmp/w60-bounds/bounds.json --strict

# the planted controls (pass, over-tolerance, missing + strict)
python3 scripts/perf-ratchet.py --self-test
```

`cargo test -p xtask --test m9_w60_perf_ratchet` drives the same script
over synthetic reports, including the planted over-tolerance control.

## Rows

| id | unit | how |
|---|---|---|
| `du-walk` | ms | wall time of `smelt du crates/smelt-cas/benches` (includes spawn) |
| `build-noop` | ms | warm no-op `smelt build` in a fresh copy of `crates/smelt/fixtures/two_crate` |
| `bounds:no-op-rebuild` | us | the `no-op rebuild` measurement of an `xtask bounds` report |
| `replay` | ms | `smelt replay` over a recorded build of the fresh two-crate copy |
| `test-noop` | ms | warm no-op `smelt test` over the two-crate fixture's three stored verdicts |
| `wrap-hit` | ms | a `smelt wrap <rustc> …` cache hit over a one-file library compile |

Rows not listed here (the long-corpus warm-edit, cascade, 300-crate legs)
are deliberately not pinned on a DEV host: the ratchet prints them as
SKIP.
