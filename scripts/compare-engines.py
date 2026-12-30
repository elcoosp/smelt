#!/usr/bin/env python3
"""The five-way Rust build-engine comparator (W66, competitor plan S2).

One host, one project, five engines:

  * `cargo`    — stock `cargo build`
  * `kache`    — `RUSTC_WRAPPER=kache cargo build`
  * `whizzler` — `whizzler build`
  * `blaze`    — `blaze-* build`
  * `smelt`    — `smelt build` (the workspace's `target/release/smelt`, else
    `target/debug/smelt`)

Each engine runs `--reps` independent cycles on a fresh copy of the project
(so every cold build starts clean), preceded by `--warmups` discarded cycles:

  * cold build wall      — first build in the clean copy
  * warm no-op wall      — the identical build again
  * edit wall            — one body edit in a library source, then a rebuild
  * test-selection no-op — a second test invocation with nothing changed
  * edit-to-build wall   — the single-body edit through the first finished
    rebuild whose output reflects that edit

`test_noop_p50` runs `smelt test` with nothing changed for smelt. For the
cargo-family engines it runs `cargo test --no-run` (and the analogous
`whizzler` / `blaze` test form): an explicit analogue — a no-op test *build*
on the same fixture — not an equivalence to smelt's stored-verdict test
selection.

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
    # A release build is the honest comparison against the release cargo
    # binary; the debug build is ~10x slower at process startup alone
    # (W101: `--version` measures 37 ms debug vs 12 ms release).
    for profile in ("release", "debug"):
        local = os.path.join(REPO, "target", profile, "smelt")
        if os.path.isfile(local):
            return local
    return which("smelt")


def smelt_toolchain_env():
    """The pinned toolchain from rust-toolchain.toml, as the child env the
    smelt engine runs under (the fixture copy sits outside the checkout, so
    rustup would otherwise pick the default toolchain)."""
    path = os.path.join(REPO, "rust-toolchain.toml")
    try:
        with open(path, encoding="utf-8") as handle:
            for line in handle:
                text = line.strip()
                if text.startswith("channel"):
                    value = text.split("=", 1)[1].strip().strip('"').strip("'")
                    return {"RUSTUP_TOOLCHAIN": value}
    except OSError:
        pass
    return {}


def resolve_engine(engine, smelt_bin):
    """Return (build_argv, test_argv, env_extra, label) or None when absent."""
    if engine == "cargo":
        cargo = which("cargo")
        if not cargo:
            return None
        return ([cargo, "build"], [cargo, "test", "--no-run"], {}, "cargo build")
    if engine == "kache":
        cargo = which("cargo")
        kache = find_kache()
        if not cargo or not kache:
            return None
        return (
            [cargo, "build"],
            [cargo, "test", "--no-run"],
            {"RUSTC_WRAPPER": kache},
            "RUSTC_WRAPPER=%s cargo build" % kache,
        )
    if engine == "whizzler":
        whizzler = find_whizzler()
        if not whizzler:
            return None
        return (
            [whizzler, "build"],
            [whizzler, "test", "--no-run"],
            {},
            "whizzler build",
        )
    if engine == "blaze":
        blaze = find_blaze()
        if not blaze:
            return None
        return ([blaze, "build"], [blaze, "test"], {}, "%s build" % blaze)
    if engine == "smelt":
        smelt = find_smelt(smelt_bin)
        if not smelt:
            return None
        # The harness `smelt test` links needs the pinned nightly (the
        # `-Zcodegen-backend` flag is unstable), and the fixture copy lives
        # outside the checkout where rust-toolchain.toml does not reach.
        return ([smelt, "build"], [smelt, "test"], smelt_toolchain_env(), "smelt build")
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


def target_root(work, engine):
    root = os.path.join(work, "target")
    if engine == "smelt":
        root = os.path.join(root, "smelt")
    return root


def build_output_exists(work, engine):
    """True when the build actually left output in the project's target dir."""
    root = target_root(work, engine)
    return os.path.isdir(root) and any(os.scandir(root))


def newest_output_mtime(work, engine):
    """Newest mtime under the engine's target root (0.0 when absent)."""
    root = target_root(work, engine)
    newest = 0.0
    for dirpath, _dirs, files in os.walk(root):
        for name in files:
            try:
                newest = max(newest, os.path.getmtime(os.path.join(dirpath, name)))
            except OSError:
                pass
    return newest


def one_rep(project, engine, build_argv, test_argv, env_extra, timeout):
    """One fresh copy: cold, warm no-op, test no-op, edit, edit-to-build (ms)."""
    tmp = tempfile.mkdtemp(prefix="smelt-compare-%s-" % engine)
    try:
        work = os.path.join(tmp, "project")
        shutil.copytree(project, work)
        cold = timed(build_argv, work, env_extra, timeout)
        if not build_output_exists(work, engine):
            raise RuntimeError("exit 0 but the build produced no target output")
        warm = timed(build_argv, work, env_extra, timeout)
        timed(test_argv, work, env_extra, timeout)
        test_noop = timed(test_argv, work, env_extra, timeout)
        edit_started = time.perf_counter()
        edited = edit_source(work)
        edit = timed(build_argv, work, env_extra, timeout)
        edit_to_build = (time.perf_counter() - edit_started) * 1000.0
        if newest_output_mtime(work, engine) < os.path.getmtime(edited):
            raise RuntimeError(
                "the rebuild finished but its output does not reflect the edit"
            )
        return cold, warm, edit, test_noop, edit_to_build
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def empty_row(engine, status):
    return {"engine": engine, "status": status, "command": None,
            "cold_p50": None, "warm_p50": None, "edit_p50": None,
            "test_noop_p50": None, "edit_to_build_p50": None, "samples": None}


def measure_engine(engine, project, reps, warmups, smelt_bin, timeout):
    resolved = resolve_engine(engine, smelt_bin)
    if resolved is None:
        return empty_row(engine, "not installed")
    build_argv, test_argv, env_extra, label = resolved
    try:
        for _ in range(warmups):
            one_rep(project, engine, build_argv, test_argv, env_extra, timeout)
        cold, warm, edit, test_noop, edit_to_build = [], [], [], [], []
        for _ in range(reps):
            c, w, e, t, etb = one_rep(
                project, engine, build_argv, test_argv, env_extra, timeout
            )
            cold.append(round(c, 3))
            warm.append(round(w, 3))
            edit.append(round(e, 3))
            test_noop.append(round(t, 3))
            edit_to_build.append(round(etb, 3))
    except RuntimeError as error:
        row = empty_row(engine, "failed")
        row["command"] = label
        row["error"] = str(error)
        return row
    return {
        "engine": engine,
        "status": "ok",
        "command": label,
        "cold_p50": round(statistics.median(cold), 3),
        "warm_p50": round(statistics.median(warm), 3),
        "edit_p50": round(statistics.median(edit), 3),
        "test_noop_p50": round(statistics.median(test_noop), 3),
        "edit_to_build_p50": round(statistics.median(edit_to_build), 3),
        "samples": {
            "cold": cold,
            "warm": warm,
            "edit": edit,
            "test_noop": test_noop,
            "edit_to_build": edit_to_build,
        },
    }


def cell(row, key):
    if row["status"] == "ok":
        return "%.1f" % row[key]
    if row["status"] == "not installed":
        return "not installed"
    return "failed"


def render_markdown(report):
    lines = [
        "| engine | cold build p50 (ms) | warm no-op p50 (ms) | one-body-edit p50 (ms)"
        " | test no-op p50 (ms) | edit-to-build p50 (ms) | status |",
        "|---|---|---|---|---|---|---|",
    ]
    for row in report["engines"]:
        status = row["status"]
        if status == "failed":
            status = "failed: %s" % row.get("error", "unknown error")
        lines.append(
            "| %s | %s | %s | %s | %s | %s | %s |"
            % (
                row["engine"],
                cell(row, "cold_p50"),
                cell(row, "warm_p50"),
                cell(row, "edit_p50"),
                cell(row, "test_noop_p50"),
                cell(row, "edit_to_build_p50"),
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
    parser.add_argument("--markdown", nargs="?", const="-", default=None, metavar="FILE",
                        help="also write the Markdown table to FILE (stdout keeps its answer)")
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
    table = render_markdown(report)
    if args.markdown is not None and args.markdown != "-":
        with open(args.markdown, "w", encoding="utf-8") as handle:
            handle.write(table + "\n")
    if args.json:
        sys.stdout.write(json.dumps(report, indent=2) + "\n")
    else:
        print(table)
    return 0


if __name__ == "__main__":
    sys.exit(main())
