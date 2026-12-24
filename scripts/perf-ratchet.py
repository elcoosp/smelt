#!/usr/bin/env python3
"""The measured-baseline perf ratchet (W60).

Reads a report JSON (repeat `--report` to merge several) and `perf/baselines.json`, compares every baseline
row's measured p50 against its tolerance (`baseline * (1 + tolerance_pct /
100)`) and its absolute `floor_max`, prints a PASS/FAIL/SKIP table, and
exits non-zero on any FAIL. A baseline row the report carries no measured
value for is printed as SKIP (never a silent pass); `--strict` turns SKIP
into a non-zero exit, so a gate that wants every pinned row measured can
enforce it.

Report formats (auto-detected by the report's shape):

  * canonical report (`smelt.perf.report.v1`, what `scripts/perf-measure.py`
    emits): `{"schema": "smelt.perf.report.v1", "rows": [{"id": "du-walk",
    "value": 15.9, "unit": "ms"}]}` — the id is the row id verbatim.
  * the xtask bounds report (`perf/bounds.json`, `xtask bounds`): its
    `rows[]` entries become `"bounds:<bench>" -> duration_us`, and its
    `measurements[]` entries become `"bounds:<slug(metric)>" -> measured_us`
    (`"no-op rebuild"` -> `"bounds:no-op-rebuild"`); rows with a null
    measurement are absent. Bounds values are always microseconds, so a
    baseline row matching one declares `"unit": "us"`.

Matching convention: a baseline row matches the measurement whose `id` is
byte-identical to the row's `id`. `command` is the row's reproducible
recipe: it is printed with any FAIL and SKIP for the operator, never
executed by this script.
"""

import argparse
import json
import os
import re
import sys
import tempfile

SCHEMA = "smelt.perf.baselines.v1"
REPORT_SCHEMA = "smelt.perf.report.v1"
DEFAULT_TOLERANCE_PCT = 10.0
REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_BASELINES = os.path.join(REPO, "perf", "baselines.json")


def slug(text):
    """The bounds-metric slug: lowercase, every non-alphanumeric run -> `-`."""
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


def load_json(path):
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def measurements_from_report(report):
    """Return `{id: (value, unit or None)}` for either report format."""
    rows = {}
    if report.get("schema") == REPORT_SCHEMA:
        for row in report.get("rows", []):
            if row.get("value") is None:
                continue
            rows[row["id"]] = (float(row["value"]), row.get("unit"))
        return rows
    if isinstance(report.get("rows"), list) and isinstance(report.get("measurements"), list):
        for row in report["rows"]:
            if row.get("duration_us") is None:
                continue
            rows["bounds:" + slug(row["bench"])] = (float(row["duration_us"]), "us")
        for row in report["measurements"]:
            if row.get("measured_us") is None:
                continue
            rows["bounds:" + slug(row["metric"])] = (float(row["measured_us"]), "us")
        return rows
    raise SystemExit(
        "perf-ratchet: unrecognized report shape (expected %r or an xtask "
        "bounds report)" % REPORT_SCHEMA
    )


def evaluate(baselines, reports):
    """Return `[(row, measured, status, note)]` for every baseline row.

    `reports` is a list of loaded report JSONs; their measurements merge
    in order, later reports winning a duplicate id.
    """
    measured = {}
    for report in reports:
        measured.update(measurements_from_report(report))
    results = []
    for row in baselines["rows"]:
        entry = measured.get(row["id"])
        if entry is None:
            results.append((row, None, "SKIP", "no measured value in the report"))
            continue
        value, unit = entry
        if unit is not None and unit != row["unit"]:
            results.append(
                (row, value, "FAIL", "unit mismatch: report %r vs baseline %r" % (unit, row["unit"]))
            )
            continue
        tolerance = row.get("tolerance_pct", DEFAULT_TOLERANCE_PCT)
        limit = row["baseline_p50"] * (1.0 + tolerance / 100.0)
        floor = row.get("floor_max") or 0
        if value > limit:
            results.append(
                (
                    row,
                    value,
                    "FAIL",
                    "over tolerance: %.3f > baseline %.3f * (1 + %.1f%%) = %.3f"
                    % (value, row["baseline_p50"], tolerance, limit),
                )
            )
        elif floor and value > floor:
            results.append(
                (row, value, "FAIL", "over floor_max: %.3f > %.3f" % (value, floor))
            )
        else:
            results.append((row, value, "PASS", ""))
    return results


def render(results):
    """The PASS/FAIL/SKIP table plus the notes for the non-PASS rows."""
    width = max([len("ID")] + [len(row["id"]) for row, _, _, _ in results])
    lines = ["%-*s  %-10s  %-10s  %-10s  %-8s  %-10s  %s" % (
        width, "ID", "BASELINE", "MEASURED", "LIMIT", "FLOOR", "UNIT", "STATUS")]
    notes = []
    for row, value, status, note in results:
        tolerance = row.get("tolerance_pct", DEFAULT_TOLERANCE_PCT)
        limit = row["baseline_p50"] * (1.0 + tolerance / 100.0)
        floor = row.get("floor_max") or 0
        lines.append("%-*s  %-10.3f  %-10s  %-10.3f  %-8s  %-10s  %s" % (
            width,
            row["id"],
            row["baseline_p50"],
            "%.3f" % value if value is not None else "-",
            limit,
            "%.3f" % floor if floor else "-",
            row["unit"],
            status,
        ))
        if status != "PASS":
            notes.append("%s %s: %s\n  command: %s" % (status, row["id"], note, row["command"]))
    return "\n".join(lines + ([""] + notes if notes else []))


def verdict(results, strict):
    fails = [row["id"] for row, _, status, _ in results if status == "FAIL"]
    skips = [row["id"] for row, _, status, _ in results if status == "SKIP"]
    if fails:
        return 1
    if skips and strict:
        return 1
    return 0


def run(baselines_path, report_paths, strict, out=sys.stdout):
    baselines = load_json(baselines_path)
    if baselines.get("schema") != SCHEMA:
        raise SystemExit("perf-ratchet: baselines schema must be %r" % SCHEMA)
    results = evaluate(baselines, [load_json(path) for path in report_paths])
    print(render(results), file=out)
    code = verdict(results, strict)
    print(
        "verdict: %s (%d pass, %d fail, %d skip)%s"
        % (
            "clean" if code == 0 else "FAILED",
            sum(1 for _, _, status, _ in results if status == "PASS"),
            sum(1 for _, _, status, _ in results if status == "FAIL"),
            sum(1 for _, _, status, _ in results if status == "SKIP"),
            " — strict: SKIP is a failure" if strict else "",
        ),
        file=out,
    )
    return code


def self_test():
    """Planted controls: a pass passes, +15 % over the 10 % band fails, a
    missing row is SKIP and fails under --strict."""
    baselines = {
        "schema": SCHEMA,
        "rows": [
            {
                "id": "du-walk",
                "command": "perf-measure.py --only du-walk",
                "commit": "0" * 40,
                "unit": "ms",
                "baseline_p50": 100.0,
                "tolerance_pct": 10.0,
                "floor_max": 0,
                "host": "self-test",
            }
        ],
    }
    with tempfile.TemporaryDirectory(prefix="perf-ratchet-self-test-") as tmp:
        baselines_path = os.path.join(tmp, "baselines.json")
        with open(baselines_path, "w", encoding="utf-8") as handle:
            json.dump(baselines, handle)
        cases = [
            ("pass", {"schema": REPORT_SCHEMA, "rows": [{"id": "du-walk", "value": 105.0, "unit": "ms"}]}, False, 0),
            ("over-tolerance", {"schema": REPORT_SCHEMA, "rows": [{"id": "du-walk", "value": 115.0, "unit": "ms"}]}, False, 1),
            ("missing-default", {"schema": REPORT_SCHEMA, "rows": []}, False, 0),
            ("missing-strict", {"schema": REPORT_SCHEMA, "rows": []}, True, 1),
        ]
        failed = False
        for name, report, strict, expected in cases:
            report_path = os.path.join(tmp, name + ".json")
            with open(report_path, "w", encoding="utf-8") as handle:
                json.dump(report, handle)
            got = run(baselines_path, [report_path], strict, out=sys.stderr)
            ok = got == expected
            print("self-test %-16s exit %d (expected %d) %s" % (name, got, expected, "ok" if ok else "MISMATCH"))
            failed = failed or not ok
    return 1 if failed else 0


def main():
    parser = argparse.ArgumentParser(description="measured-baseline perf ratchet (W60)")
    parser.add_argument("--baselines", default=DEFAULT_BASELINES, help="perf/baselines.json")
    parser.add_argument(
        "--report",
        action="append",
        help="a measured report JSON (canonical or xtask bounds); repeatable, measurements merge",
    )
    parser.add_argument("--strict", action="store_true", help="fail on a SKIP (missing measured row)")
    parser.add_argument("--self-test", action="store_true", help="run the planted controls and exit")
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    if not args.report:
        parser.error("--report is required (or pass --self-test)")
    return run(args.baselines, args.report, args.strict)


if __name__ == "__main__":
    sys.exit(main())
