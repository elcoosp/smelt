#!/usr/bin/env python3
"""A cross-checkout identity probe (W87).

The same source tree must derive the same content keys no matter where it
sits on disk. This probe copies one fixture project into two temporary
directories whose absolute paths differ in depth and name, runs the real
`smelt build` (and `smelt why --json`) in each, and compares the content keys
the two runs recorded:

  * the build's JSON `units[].output_key` (the recorded output key), and
  * the why's JSON `units[].unit_key` (the recorded unit identity key).

A key present in one run and absent from the other is a path leak — the bug
this probe exists to catch — and the table names every offending key with
the run(s) it came from. Exit 0 only when the two key sets are identical and
non-empty; exit 1 when they differ; exit 2 when the probe could not run
(missing smelt binary, a failed invocation, unreadable JSON).

Usage:
  python3 scripts/identity-probe.py [--project DIR] [--smelt-bin PATH]
      [--smelt BIN] [--with-test] [--timeout SECONDS] [--json]
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
REPORT_SCHEMA = "smelt.identity-probe.v1"
FIXTURE = os.path.join(REPO, "crates", "smelt", "fixtures", "two_crate")
DEFAULT_TIMEOUT = 600.0


def find_smelt(explicit):
    if explicit:
        return explicit if os.path.isfile(explicit) else None
    env = os.environ.get("SMELT_BIN")
    if env:
        return env if os.path.isfile(env) else None
    local = os.path.join(REPO, "target", "debug", "smelt")
    if os.path.isfile(local):
        return local
    return shutil.which("smelt")


def clean_env():
    """The host environment minus the cargo vars a test harness may set."""
    env = dict(os.environ)
    for name in (
        "CARGO",
        "CARGO_TARGET_DIR",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTFLAGS",
    ):
        env.pop(name, None)
    return env


def run_json(argv, cwd, timeout):
    """Run one invocation and parse its stdout as one JSON object."""
    try:
        proc = subprocess.run(
            argv,
            cwd=cwd,
            env=clean_env(),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as error:
        raise RuntimeError("timed out after %.0f s" % timeout) from error
    except OSError as error:
        raise RuntimeError("could not start: %s" % error) from error
    if proc.returncode != 0:
        detail = proc.stderr.decode("utf-8", "replace").strip().splitlines()
        tail = detail[-1] if detail else "no stderr"
        raise RuntimeError(
            "`%s` exited %d: %s"
            % (" ".join(argv), proc.returncode, tail[:200])
        )
    try:
        return json.loads(proc.stdout.decode("utf-8", "replace"))
    except ValueError as error:
        raise RuntimeError(
            "`%s` did not print one JSON object: %s"
            % (" ".join(argv), error)
        ) from error


def run_status(argv, cwd, timeout):
    """Run one invocation; return (ok, exit code, last stderr line)."""
    try:
        proc = subprocess.run(
            argv,
            cwd=cwd,
            env=clean_env(),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        return False, -1, "timed out after %.0f s" % timeout
    except OSError as error:
        return False, -1, "could not start: %s" % error
    detail = proc.stderr.decode("utf-8", "replace").strip().splitlines()
    return proc.returncode == 0, proc.returncode, (detail[-1] if detail else "")


def collect_keys(root, smelt, timeout, with_test):
    """The build, why (and optional test) walk in one checkout copy."""
    roles = {}

    def add(key, role):
        if isinstance(key, str) and key:
            roles.setdefault(key, set()).add(role)

    build = run_json([smelt, "build", "--json"], root, timeout)
    for unit in build.get("units", []) or []:
        label = "%s:%s" % (unit.get("package", "?"), unit.get("name", "?"))
        add(unit.get("output_key"), "build:output_key:%s" % label)

    why = run_json([smelt, "why", "--json"], root, timeout)
    for unit in why.get("units", []) or []:
        label = "%s:%s" % (unit.get("package", "?"), unit.get("name", "?"))
        add(unit.get("unit_key"), "why:unit_key:%s" % label)

    # W103: the metadata bytes themselves — the `deps` read key is the hash
    # of a dependency's `.rmeta`, so a path leaking into those bytes (the
    # W87 finding) would show here even when every recorded key matches.
    out_dir = os.path.join(root, "target", "smelt", "out")
    if os.path.isdir(out_dir):
        for name in sorted(os.listdir(out_dir)):
            if not name.endswith(".rmeta"):
                continue
            path = os.path.join(out_dir, name)
            try:
                with open(path, "rb") as handle:
                    digest = hashlib.sha256(handle.read()).hexdigest()
            except OSError:
                continue
            add(digest, "artifact:rmeta:%s" % name)

    test = None
    if with_test:
        ok, code, tail = run_status([smelt, "test"], root, timeout)
        test = {"ok": ok, "exit": code, "detail": tail}
        if not ok:
            raise RuntimeError(
                "`%s test` exited %d: %s" % (smelt, code, tail)
            )

    return {"root": root, "keys": roles, "build": build, "test": test}


def render_table(run_a, run_b):
    keys_a = run_a["keys"]
    keys_b = run_b["keys"]
    only_a = sorted(set(keys_a) - set(keys_b))
    only_b = sorted(set(keys_b) - set(keys_a))
    lines = [
        "run a: %s (%d keys)" % (run_a["root"], len(keys_a)),
        "run b: %s (%d keys)" % (run_b["root"], len(keys_b)),
    ]
    if not only_a and not only_b:
        lines.append("no differing keys: both runs derived the same %d keys"
                     % len(keys_a))
        return "\n".join(lines), only_a, only_b
    lines.append("")
    lines.append("| key | only in run a | only in run b |")
    lines.append("|---|---|---|")
    for key in sorted(set(only_a) | set(only_b)):
        side_a = ", ".join(sorted(keys_a.get(key, ()))) if key in keys_a else "-"
        side_b = ", ".join(sorted(keys_b.get(key, ()))) if key in keys_b else "-"
        lines.append(
            "| %s | %s | %s |"
            % (key, side_a if key in only_a else "-", side_b if key in only_b else "-")
        )
    return "\n".join(lines), only_a, only_b


def main():
    parser = argparse.ArgumentParser(
        description="compare smelt content keys from two checkout paths"
    )
    parser.add_argument("--project", default=FIXTURE, help="target Rust project directory")
    parser.add_argument("--smelt-bin", "--smelt", dest="smelt_bin", default=None,
                        help="path to the smelt binary (else SMELT_BIN, target/debug/smelt)")
    parser.add_argument("--with-test", action="store_true",
                        help="also run `smelt test` in both checkouts")
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT,
                        help="per-invocation timeout in seconds")
    parser.add_argument("--json", action="store_true", help="emit the report JSON")
    args = parser.parse_args()

    project = os.path.abspath(args.project)
    if not os.path.isdir(project):
        parser.error("project directory does not exist: %s" % project)
    smelt = find_smelt(args.smelt_bin)
    if smelt is None:
        sys.stderr.write(
            "identity-probe: smelt binary not found (pass --smelt-bin or "
            "set SMELT_BIN; looked at target/debug/smelt and PATH)\n"
        )
        return 2
    smelt = os.path.abspath(smelt)

    tmp = tempfile.mkdtemp(prefix="smelt-identity-")
    try:
        # Two paths that differ in depth and name.
        root_a = os.path.join(tmp, "a", "checkout-one")
        root_b = os.path.join(tmp, "deeper", "nested", "second-checkout-long-name")
        shutil.copytree(project, root_a)
        shutil.copytree(project, root_b)

        try:
            run_a = collect_keys(root_a, smelt, args.timeout, args.with_test)
            run_b = collect_keys(root_b, smelt, args.timeout, args.with_test)
        except RuntimeError as error:
            sys.stderr.write("identity-probe: %s\n" % error)
            return 2

        table, only_a, only_b = render_table(run_a, run_b)
        keys_a = sorted(run_a["keys"])
        keys_b = sorted(run_b["keys"])
        identical = bool(keys_a) and keys_a == keys_b
        if not keys_a or not keys_b:
            sys.stderr.write(
                "identity-probe: one run derived no content keys "
                "(run a: %d, run b: %d); refusing to claim identity\n"
                % (len(keys_a), len(keys_b))
            )

        report = {
            "schema": REPORT_SCHEMA,
            "generated_by": "scripts/identity-probe.py",
            "project": project,
            "smelt": smelt,
            "run_a": {
                "root": run_a["root"],
                "keys": keys_a,
            },
            "run_b": {
                "root": run_b["root"],
                "keys": keys_b,
            },
            "only_in_a": only_a,
            "only_in_b": only_b,
            "identical": identical,
            "status": "identical" if identical else "different",
        }
        if args.json:
            sys.stdout.write(json.dumps(report, indent=2) + "\n")
        else:
            print(table)
        if identical:
            return 0
        if keys_a and keys_b:
            sys.stderr.write(
                "identity-probe: %d key(s) only in run a, %d key(s) only in run b; "
                "a path leaked into a content key\n" % (len(only_a), len(only_b))
            )
        return 1
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
