#!/usr/bin/env python3
"""Measure the command-line rows of `perf/baselines.json` (W60).

Emits the canonical report (`smelt.perf.report.v1`) that
`scripts/perf-ratchet.py` reads: one row per measured id, carrying the p50
of N timed samples in that row's unit. The protocol is the §4.3 one —
`WARMUPS` discarded warmup calls, `REPS` measured samples, p50 (and the
raw samples for the record).

Rows this script measures (the ids match `perf/baselines.json`):

  * `du-walk` (ms): wall time of `smelt du crates/smelt-cas/benches`, the
    CAS du walk over a fixed, checked-in tree. The binary defaults to
    `target/debug/smelt`; `SMELT_BIN` overrides it.
  * `build-noop` (ms): wall time of a warm no-op `smelt build` in a fresh
    copy of `crates/smelt/fixtures/two_crate` (two warmups after the cold
    build, then the timed reps).

Usage: `python3 scripts/perf-measure.py [--only ROW]… [--out FILE]`.
`--out -` writes the report to stdout.
"""

import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REPORT_SCHEMA = "smelt.perf.report.v1"
WARMUPS = 3
REPS = 21
DU_TREE = os.path.join("crates", "smelt-cas", "benches")
FIXTURE = os.path.join(REPO, "crates", "smelt", "fixtures", "two_crate")


def smelt_bin():
    return os.environ.get("SMELT_BIN", os.path.join(REPO, "target", "debug", "smelt"))


def host_label():
    brand = ""
    if platform.system() == "Darwin":
        try:
            brand = subprocess.check_output(
                ["sysctl", "-n", "machdep.cpu.brand_string"], text=True
            ).strip()
        except (OSError, subprocess.CalledProcessError):
            brand = ""
    model = brand.lower().replace("apple", "").strip().replace(" ", "")
    parts = ["mac-mini" if platform.system() == "Darwin" else platform.node().lower().split(".")[0]]
    if model:
        parts.append(model)
    parts.append("macos" if platform.system() == "Darwin" else platform.system().lower())
    parts.append(platform.machine().lower())
    return "-".join(parts)


def timed(argv, cwd=None):
    """Wall time of one invocation, in milliseconds."""
    start = time.perf_counter()
    proc = subprocess.run(argv, cwd=cwd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    elapsed_ms = (time.perf_counter() - start) * 1000.0
    if proc.returncode != 0:
        raise SystemExit(
            "perf-measure: %s failed (%d): %s"
            % (" ".join(argv), proc.returncode, proc.stderr.decode("utf-8", "replace").strip())
        )
    return elapsed_ms


def p50(samples):
    return statistics.median(samples)


def measure_du_walk():
    argv = [smelt_bin(), "du", DU_TREE]
    for _ in range(WARMUPS):
        timed(argv, cwd=REPO)
    samples = [timed(argv, cwd=REPO) for _ in range(REPS)]
    return samples


def measure_build_noop():
    tmp = tempfile.mkdtemp(prefix="smelt-perf-build-noop-")
    try:
        work = os.path.join(tmp, "two_crate")
        shutil.copytree(FIXTURE, work)
        argv = [smelt_bin(), "build"]
        for _ in range(WARMUPS):
            timed(argv, cwd=work)
        return [timed(argv, cwd=work) for _ in range(REPS)]
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


ROWS = {
    "du-walk": ("ms", measure_du_walk),
    "build-noop": ("ms", measure_build_noop),
}


def main():
    parser = argparse.ArgumentParser(description="measure the command-line perf rows (W60)")
    parser.add_argument("--only", action="append", choices=sorted(ROWS), help="measure only this row")
    parser.add_argument("--out", default="-", help="report path (`-` for stdout)")
    args = parser.parse_args()
    selected = args.only or sorted(ROWS)
    rows = []
    for row_id in selected:
        unit, measure = ROWS[row_id]
        samples = measure()
        rows.append(
            {
                "id": row_id,
                "unit": unit,
                "value": round(p50(samples), 3),
                "reps": len(samples),
                "samples": [round(sample, 3) for sample in samples],
            }
        )
    commit = subprocess.check_output(["git", "-C", REPO, "rev-parse", "HEAD"], text=True).strip()
    report = {
        "schema": REPORT_SCHEMA,
        "generated_by": "scripts/perf-measure.py",
        "commit": commit,
        "host": host_label(),
        "warmups": WARMUPS,
        "reps": REPS,
        "rows": rows,
    }
    text = json.dumps(report, indent=2) + "\n"
    if args.out == "-":
        sys.stdout.write(text)
    else:
        with open(args.out, "w", encoding="utf-8") as handle:
            handle.write(text)
        print("report: %s" % args.out, file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
