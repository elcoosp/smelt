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

Re-baseline mode (`--update-baselines REPORT`): rewrite the baselines file
from a fresh canonical measurement report. Each matching row gets the
report's measured p50 as `baseline_p50`, the report's `commit`, and the
report's `host`; `tolerance_pct` and `floor_max` are kept, except that a
measurement crossing `floor_max` raises the floor to
`FLOOR_RAISE_MULTIPLE` (1.5) times the measured p50 and appends that fact to
the row's `notes`. Baseline rows missing from the report stay untouched and
are named in the output. Report rows missing from the baselines are reported
but not added unless `--add-new` is passed. A report measured on a different
host is refused unless `--host-change` is passed (a baseline is a per-host
ratchet). The output is a diff-style summary of every change.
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
FLOOR_RAISE_MULTIPLE = 1.5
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


def _delta(changes, prefix, row_id, field, old, new):
    changes.append("%s row %s: %s %s -> %s" % (prefix, row_id, field, old, new))


def _added_row(row_id, value, unit, commit, host, notes):
    command = "python3 scripts/perf-measure.py --only %s --out -" % row_id
    if row_id.startswith("bounds:"):
        command = (
            "DYLD_LIBRARY_PATH=$(rustc --print sysroot)/lib ./target/debug/xtask "
            "bounds --bench du --perf /tmp/bounds && python3 scripts/perf-ratchet.py "
            "--baselines perf/baselines.json --report /tmp/bounds/bounds.json"
        )
    return {
        "id": row_id,
        "command": command,
        "commit": commit,
        "unit": unit,
        "baseline_p50": round(float(value), 3),
        "tolerance_pct": DEFAULT_TOLERANCE_PCT,
        "floor_max": 0,
        "host": host,
        "notes": notes,
    }


def update_baselines(baselines_path, report_path, add_new, host_change, out=sys.stdout):
    """Re-baseline `baselines_path` from one canonical measurement report."""
    baselines = load_json(baselines_path)
    if baselines.get("schema") != SCHEMA:
        raise SystemExit("perf-ratchet: baselines schema must be %r" % SCHEMA)
    report = load_json(report_path)
    if report.get("schema") != REPORT_SCHEMA:
        raise SystemExit(
            "perf-ratchet: --update-baselines needs a %r report" % REPORT_SCHEMA
        )
    measured = measurements_from_report(report)
    report_host = report.get("host")
    base_host = baselines.get("host")
    if base_host is None and baselines["rows"]:
        base_host = baselines["rows"][0].get("host")
    if report_host and base_host and report_host != base_host and not host_change:
        print(
            "perf-ratchet: report host %r differs from baselines host %r; refusing to "
            "write (pass --host-change to re-pin the ratchet to a new host)"
            % (report_host, base_host),
            file=out,
        )
        return 1
    commit = report.get("commit") or baselines.get("commit") or ""
    new_host = report_host or base_host
    changes = []
    touched = set()
    lines = []
    for row in baselines["rows"]:
        entry = measured.get(row["id"])
        if entry is None:
            continue
        touched.add(row["id"])
        value, unit = entry
        if unit is not None and unit != row.get("unit"):
            lines.append(
                "  ! row %s: unit mismatch (report %r vs baseline %r), left untouched"
                % (row["id"], unit, row.get("unit"))
            )
            continue
        old_p50 = row.get("baseline_p50")
        new_p50 = round(float(value), 3)
        if old_p50 != new_p50:
            _delta(changes, "  ~", row["id"], "baseline_p50", old_p50, new_p50)
        row["baseline_p50"] = new_p50
        if commit and row.get("commit") != commit:
            _delta(changes, "  ~", row["id"], "commit", row.get("commit"), commit)
            row["commit"] = commit
        if new_host and row.get("host") != new_host:
            _delta(changes, "  ~", row["id"], "host", row.get("host"), new_host)
            row["host"] = new_host
        floor = row.get("floor_max") or 0
        if floor and value > floor:
            raised = round(float(value) * FLOOR_RAISE_MULTIPLE, 3)
            note = (
                "floor_max raised from %s to %s at re-baseline (%.1fx measured p50 %s)"
                % (floor, raised, FLOOR_RAISE_MULTIPLE, new_p50)
            )
            existing = row.get("notes") or ""
            row["notes"] = existing + "; " + note if existing else note
            _delta(changes, "  ~", row["id"], "floor_max", floor, raised)
            changes.append(
                "  ~ row %s: notes updated with the floor raise (%.1fx measured p50 %s)"
                % (row["id"], FLOOR_RAISE_MULTIPLE, new_p50)
            )
            row["floor_max"] = raised
    baseline_ids = {row["id"] for row in baselines["rows"]}
    missing = [row["id"] for row in baselines["rows"] if row["id"] not in touched]
    report_only = [row_id for row_id in measured if row_id not in baseline_ids]
    added = []
    if add_new:
        for row_id in report_only:
            value, unit = measured[row_id]
            unit = unit or "ms"
            row = _added_row(
                row_id,
                value,
                unit,
                commit,
                new_host,
                "added at re-baseline from %s" % os.path.basename(report_path),
            )
            baselines["rows"].append(row)
            added.append(row_id)
            changes.append(
                "  + added row %s: baseline_p50=%s unit=%s host=%s"
                % (row_id, row["baseline_p50"], unit, new_host)
            )
    else:
        for row_id in report_only:
            changes.append(
                "  + report row %s is not in the baselines (not added; pass --add-new)"
                % row_id
            )
    host_note = "unchanged"
    if report_host and base_host and report_host != base_host:
        baselines["host"] = report_host
        host_note = "re-pinned %s -> %s (--host-change)" % (base_host, report_host)
    summary = [
        "re-baseline: %s from %s" % (baselines_path, report_path),
        "host: %s" % host_note,
    ]
    summary.extend(changes if changes else ["  = no field changes"])
    if missing:
        summary.append("unchanged (absent from report): %s" % ", ".join(missing))
    else:
        summary.append("unchanged (absent from report): none")
    if report_only and add_new:
        summary.append("added from report: %s" % ", ".join(added))
    elif report_only:
        summary.append("not added (report-only): %s" % ", ".join(report_only))
    directory = os.path.dirname(os.path.abspath(baselines_path)) or "."
    fd, tmp_path = tempfile.mkstemp(prefix=".perf-baselines-", dir=directory)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            json.dump(baselines, handle, indent=2)
            handle.write("\n")
        os.replace(tmp_path, baselines_path)
    except BaseException:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise
    summary.append("wrote %s" % baselines_path)
    print("\n".join(summary), file=out)
    return 0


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
    parser.add_argument(
        "--update-baselines",
        metavar="REPORT",
        help="re-baseline --baselines from a fresh canonical report JSON",
    )
    parser.add_argument(
        "--add-new",
        action="store_true",
        help="with --update-baselines, add report rows missing from the baselines",
    )
    parser.add_argument(
        "--host-change",
        action="store_true",
        help="with --update-baselines, accept a report measured on a different host",
    )
    parser.add_argument("--self-test", action="store_true", help="run the planted controls and exit")
    args = parser.parse_args()
    if args.self_test:
        return self_test()
    if args.update_baselines:
        return update_baselines(
            args.baselines, args.update_baselines, args.add_new, args.host_change
        )
    if not args.report:
        parser.error("--report is required (or pass --update-baselines REPORT or --self-test)")
    return run(args.baselines, args.report, args.strict)


if __name__ == "__main__":
    sys.exit(main())
