#!/usr/bin/env python3
"""The five-way Rust build-engine comparator (W66, competitor plan S2).

One host, one project, five engines:

  * `cargo`    — stock `cargo build`
  * `kache`    — `RUSTC_WRAPPER=kache cargo build`
  * `whizzler` — `whizzler build`
  * `blaze`    — `blaze-* build`
  * `smelt`    — `smelt build` (the workspace's `target/debug/smelt`)

Each engine runs `--reps` independent cycles on a fresh copy of the project
(so every cold build starts clean), preceded by `--warmups` discarded cycles:

  * cold build wall  — first build in the clean copy
  * warm no-op wall  — the identical build again
  * edit wall        — one body edit in a library source, then a rebuild

The row reports the p50 of the measured samples in milliseconds. An engine
that is not installed (or whose build fails, times out, or produces no build
output) gets an honest `not installed` / `failed` cell — never a number.

Usage:
  python3 scripts/compare-engines.py [--project DIR] [--reps N]
      [--warmups N] [--smelt-bin PATH] [--timeout SECONDS] [--smoke]
      [--json]
"""

import argparse
import glob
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
REPORT_SCHEMA = "smelt.compare-engines.v1"
FIXTURE = os.path.join(REPO, "crates", "smelt", "fixtures", "two_crate")
ENGINES = ["cargo", "kache", "whizzler", "blaze", "smelt"]
DEFAULT_REPS = 5
DEFAULT_WARMUPS = 1
DEFAULT_TIMEOUT = 600.0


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
    parts = [
        "mac-mini" if platform.system() == "Darwin" else platform.node().lower().split(".")[0]
    ]
    if model:
        parts.append(model)
    parts.append("macos" if platform.system() == "Darwin" else platform.system().lower())
    parts.append(platform.machine().lower())
    return "-".join(parts)


def which(name):
    return shutil.which(name)


def find_kache():
    found = which("kache")
    if found:
        return found
    shim = os.path.expanduser("~/.local/share/mise/shims/kache")
    return shim if os.path.isfile(shim) else None


def find_whizzler():
    found = which("whizzler")
    if found:
        return found
    path = os.path.expanduser("~/.whizzler/bin/whizzler")
    return path if os.path.isfile(path) else None


def find_blaze():
    found = which("blaze")
    if found:
        return found
    candidates = []
    for path in glob.glob(os.path.expanduser("~/.cargo/bin/blaze-*")):
        base = os.path.basename(path)
        if base in ("blaze-fact-shim", "blaze-launcher"):
            continue
        if os.path.isfile(path) and os.access(path, os.X_OK):
            candidates.append(path)
    return sorted(candidates)[-1] if candidates else None


def find_smelt(explicit):
    if explicit:
        return explicit if os.path.isfile(explicit) else None
    env = os.environ.get("SMELT_BIN")
    if env:
        return env if os.path.isfile(env) else None
    local = os.path.join(REPO, "target", "debug", "smelt")
    if os.path.isfile(local):
        return local
    return which("smelt")


def resolve_engine(engine, smelt_bin):
    """Return (argv, env_extra, label) or None when the engine is absent."""
    if engine == "cargo":
        cargo = which("cargo")
        return None if not cargo else ([cargo, "build"], {}, "cargo build")
    if engine == "kache":
        cargo = which("cargo")
        kache = find_kache()
        if not cargo or not kache:
            return None
        return (
            [cargo, "build"],
            {"RUSTC_WRAPPER": kache},
            "RUSTC_WRAPPER=%s cargo build" % kache,
        )
    if engine == "whizzler":
        whizzler = find_whizzler()
        return None if not whizzler else ([whizzler, "build"], {}, "whizzler build")
    if engine == "blaze":
        blaze = find_blaze()
        return None if not blaze else ([blaze, "build"], {}, "%s build" % blaze)
    if engine == "smelt":
        smelt = find_smelt(smelt_bin)
        return None if not smelt else ([smelt, "build"], {}, "smelt build")
    raise ValueError("unknown engine: %s" % engine)


def timed(argv, cwd, env_extra, timeout):
    """Wall time of one invocation in ms; raises RuntimeError on failure."""
    env = dict(os.environ)
    env.update(env_extra)
    start = time.perf_counter()
    try:
        proc = subprocess.run(
            argv,
            cwd=cwd,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as error:
        raise RuntimeError("timed out after %.0f s" % timeout) from error
    except OSError as error:
        raise RuntimeError("could not start: %s" % error) from error
    elapsed_ms = (time.perf_counter() - start) * 1000.0
    if proc.returncode != 0:
        detail = proc.stderr.decode("utf-8", "replace").strip().splitlines()
        tail = detail[-1] if detail else "no stderr"
        raise RuntimeError("exit %d: %s" % (proc.returncode, tail[:160]))
    return elapsed_ms


def edit_source(work):
    """Append one edited body to a library source; returns its path."""
    candidates = []
    for root, dirs, files in os.walk(work):
        dirs[:] = [d for d in dirs if d != "target" and not d.startswith(".")]
        for name in files:
            if name.endswith(".rs"):
                candidates.append(os.path.join(root, name))
    if not candidates:
        raise RuntimeError("no .rs source to edit in the project")
    preferred = [p for p in candidates if p.endswith(os.path.join("liba", "src", "lib.rs"))]
    target = sorted(preferred or candidates)[0]
    stamp = time.time_ns()
    with open(target, "a", encoding="utf-8") as handle:
        handle.write("\npub fn __compare_edit_anchor() -> u64 {\n    %d\n}\n" % stamp)
    return target


def build_output_exists(work, engine):
    """True when the build actually left output in the project's target dir."""
    root = os.path.join(work, "target")
    if engine == "smelt":
        root = os.path.join(root, "smelt")
    return os.path.isdir(root) and any(os.scandir(root))


def one_rep(project, engine, argv, env_extra, timeout):
    """One fresh copy: cold, warm no-op, one-body-edit rebuild (ms)."""
    tmp = tempfile.mkdtemp(prefix="smelt-compare-%s-" % engine)
    try:
        work = os.path.join(tmp, "project")
        shutil.copytree(project, work)
        cold = timed(argv, work, env_extra, timeout)
        if not build_output_exists(work, engine):
            raise RuntimeError("exit 0 but the build produced no target output")
        warm = timed(argv, work, env_extra, timeout)
        edit_source(work)
        edit = timed(argv, work, env_extra, timeout)
        return cold, warm, edit
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def measure_engine(engine, project, reps, warmups, smelt_bin, timeout):
    resolved = resolve_engine(engine, smelt_bin)
    if resolved is None:
        return {"engine": engine, "status": "not installed", "command": None,
                "cold_p50": None, "warm_p50": None, "edit_p50": None, "samples": None}
    argv, env_extra, label = resolved
    try:
        for _ in range(warmups):
            one_rep(project, engine, argv, env_extra, timeout)
        cold, warm, edit = [], [], []
        for _ in range(reps):
            c, w, e = one_rep(project, engine, argv, env_extra, timeout)
            cold.append(round(c, 3))
            warm.append(round(w, 3))
            edit.append(round(e, 3))
    except RuntimeError as error:
        return {"engine": engine, "status": "failed", "command": label,
                "error": str(error), "cold_p50": None, "warm_p50": None,
                "edit_p50": None, "samples": None}
    return {
        "engine": engine,
        "status": "ok",
        "command": label,
        "cold_p50": round(statistics.median(cold), 3),
        "warm_p50": round(statistics.median(warm), 3),
        "edit_p50": round(statistics.median(edit), 3),
        "samples": {"cold": cold, "warm": warm, "edit": edit},
    }


def cell(row, key):
    if row["status"] == "ok":
        return "%.1f" % row[key]
    if row["status"] == "not installed":
        return "not installed"
    return "failed"


def render_markdown(report):
    lines = [
        "| engine | cold build p50 (ms) | warm no-op p50 (ms) | one-body-edit p50 (ms) | status |",
        "|---|---|---|---|---|",
    ]
    for row in report["engines"]:
        status = row["status"]
        if status == "failed":
            status = "failed: %s" % row.get("error", "unknown error")
        lines.append(
            "| %s | %s | %s | %s | %s |"
            % (
                row["engine"],
                cell(row, "cold_p50"),
                cell(row, "warm_p50"),
                cell(row, "edit_p50"),
                status.replace("|", "/"),
            )
        )
    return "\n".join(lines)


def commit_label():
    try:
        return subprocess.check_output(
            ["git", "-C", REPO, "rev-parse", "HEAD"], text=True, stderr=subprocess.DEVNULL
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def main():
    parser = argparse.ArgumentParser(description="compare five Rust build engines on one host")
    parser.add_argument("--project", default=FIXTURE, help="target Rust project directory")
    parser.add_argument("--reps", type=int, default=None, help="measured reps per metric")
    parser.add_argument("--warmups", type=int, default=None, help="discarded cycles")
    parser.add_argument("--smelt-bin", default=None, help="path to the smelt binary")
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT,
                        help="per-invocation timeout in seconds")
    parser.add_argument("--smoke", action="store_true", help="1 rep, no warmups")
    parser.add_argument("--json", action="store_true", help="emit the report JSON")
    args = parser.parse_args()

    project = os.path.abspath(args.project)
    if not os.path.isdir(project):
        parser.error("project directory does not exist: %s" % project)
    if args.smoke:
        reps = 1 if args.reps is None else args.reps
        warmups = 0 if args.warmups is None else args.warmups
        timeout = min(args.timeout, 120.0)
    else:
        reps = DEFAULT_REPS if args.reps is None else args.reps
        warmups = DEFAULT_WARMUPS if args.warmups is None else args.warmups
        timeout = args.timeout
    if reps < 1:
        parser.error("--reps must be at least 1")

    rows = []
    for engine in ENGINES:
        rows.append(measure_engine(engine, project, reps, warmups, args.smelt_bin, timeout))

    report = {
        "schema": REPORT_SCHEMA,
        "generated_by": "scripts/compare-engines.py",
        "commit": commit_label(),
        "host": host_label(),
        "project": project,
        "warmups": warmups,
        "reps": reps,
        "unit": "ms",
        "engines": rows,
    }
    if args.json:
        sys.stdout.write(json.dumps(report, indent=2) + "\n")
    else:
        print(render_markdown(report))
    return 0


if __name__ == "__main__":
    sys.exit(main())
