#!/usr/bin/env python3
"""Verify (and optionally repair) a bootstrapped toolchain prefix.

The recorded tc-repair contract (W49-FINAL-STATE.md, steps 1-2): pass 1
repairs whatever fails verification (re-running the bootstrap for the
failing components), pass 2 is the independent re-verification that must
exit 0. Checks: the binaries answer, std sits in rustlib, the rustc-dev
private crates are present.

Usage:
  tc-repair.py --name <prefix-name> [--triple x86_64-unknown-linux-gnu]
      [--prefix-root /home/z/my-project/.toolchains] [--repair]
"""

import argparse
import os
import subprocess
import sys


def check(prefix: str, triple: str) -> list[str]:
    problems: list[str] = []
    rustc = os.path.join(prefix, "bin", "rustc")
    cargo = os.path.join(prefix, "bin", "cargo")
    clippy = os.path.join(prefix, "bin", "cargo-clippy")
    rustfmt = os.path.join(prefix, "bin", "rustfmt")

    def answers(binary: str, argv: list[str], needle: str, what: str) -> None:
        if not os.path.exists(binary):
            problems.append(f"{what}: binary missing at {binary}")
            return
        r = subprocess.run([binary] + argv, capture_output=True, text=True, check=False)
        if r.returncode != 0 or needle not in (r.stdout + r.stderr):
            problems.append(
                f"{what}: {os.path.basename(binary)} {' '.join(argv)} did not "
                f"answer as expected (rc={r.returncode}, out={r.stdout[:120]!r} "
                f"err={r.stderr[:120]!r})"
            )

    answers(rustc, ["--version"], "rustc", "rustc")
    answers(cargo, ["--version"], "cargo", "cargo")
    if os.path.exists(clippy):
        answers(clippy, ["--version"], "clippy", "clippy")
    if os.path.exists(rustfmt):
        answers(rustfmt, ["--version"], "rustfmt", "rustfmt")

    std_dir = os.path.join(prefix, "lib", "rustlib", triple, "lib")
    stds = [
        f for f in os.listdir(std_dir) if f.startswith("libstd-") and f.endswith(".rlib")
    ] if os.path.isdir(std_dir) else []
    if not stds:
        problems.append(f"rust-std: no libstd-*.rlib under {std_dir}")

    dev_needed = ("librustc_interface-", "librustc_metadata-", "librustc_driver-")
    if os.path.isdir(std_dir):
        names = os.listdir(std_dir)
        for needle in dev_needed:
            if not any(n.startswith(needle) for n in names):
                problems.append(f"rustc-dev: no {needle}* under {std_dir}")

    # The LD_LIBRARY_PATH shadowing repair (recorded 2026-12-16): cargo sets
    # LD_LIBRARY_PATH=<sysroot rustlib lib> for build scripts, and the
    # rustc-dev copy of librustc_driver-*.so there shadows the prefix/lib
    # copy whose $ORIGIN carries the LLVM libs — a build-script rustc then
    # dies on `libLLVM.so.*: cannot open shared object file`. The LLVM libs
    # must resolve from the rustlib dir too.
    if os.path.isdir(std_dir):
        for name in os.listdir(os.path.join(prefix, "lib")):
            if name.startswith("libLLVM"):
                link = os.path.join(std_dir, name)
                if not os.path.lexists(link):
                    os.symlink(os.path.join(prefix, "lib", name), link)
        llvm_linked = [
            n for n in os.listdir(std_dir) if n.startswith("libLLVM")
        ]
        if not llvm_linked:
            problems.append("llvm: no libLLVM* resolvable beside the rustlib driver copy")
    return problems


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--name", required=True)
    ap.add_argument("--triple", default="x86_64-unknown-linux-gnu")
    ap.add_argument("--prefix-root", default="/home/z/my-project/.toolchains")
    ap.add_argument("--repair", action="store_true")
    args = ap.parse_args()
    prefix = os.path.join(args.prefix_root, args.name)

    problems = check(prefix, args.triple)
    if problems and args.repair:
        print("[repair] problems found; re-run tc-bootstrap.py for a full re-extract:")
        for p in problems:
            print(f"  - {p}")
        script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "tc-bootstrap.py")
        manifest = os.environ.get("TC_MANIFEST")
        if manifest:
            subprocess.run(
                [sys.executable, script, "--manifest", manifest, "--name", args.name],
                check=False,
            )
            problems = check(prefix, args.triple)
        else:
            print("[repair] TC_MANIFEST not set; cannot repair automatically")
    if problems:
        print("[repair] FAIL")
        for p in problems:
            print(f"  - {p}")
        raise SystemExit(1)
    print("[repair] OK: binaries answer, std sits in rustlib, rustc-dev crates present")


if __name__ == "__main__":
    main()
