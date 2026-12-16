#!/usr/bin/env python3
"""Bootstrap a pinned Rust toolchain from a dated dist manifest (no rustup).

Re-establishes the procedure the W48-gates/W49 sessions recorded
(W49-FINAL-STATE.md, Ship-validate steps 1-2): the flat
channel-rust-nightly-YYYY-MM-DD.toml is 404 on the CDN, so the dated
channel-rust-nightly.toml (manifest-version 2) is parsed for the exact
tarball URLs + SHA256s, the components are downloaded, hash-verified and
extracted into a workspace-local prefix, and the prefix is repaired/verified
by tc-repair.py.

Usage:
  tc-bootstrap.py --manifest <url-or-path> --name <prefix-name> \
      [--components rustc,rust-std,cargo,clippy-preview,rustfmt-preview,rustc-dev] \
      [--triple x86_64-unknown-linux-gnu] [--prefix-root /home/z/my-project/.toolchains]
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import urllib.request

DEFAULT_COMPONENTS = [
    "rustc",
    "rust-std",
    "cargo",
    "clippy-preview",
    "rustfmt-preview",
    "rustc-dev",
]


def fetch(url: str, dest: str) -> None:
    print(f"[bootstrap] fetching {url}", flush=True)
    with urllib.request.urlopen(url, timeout=120) as resp, open(dest, "wb") as fh:
        shutil.copyfileobj(resp, fh, length=1 << 20)


def sha256(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def component_spec(manifest: dict, name: str, triple: str) -> dict:
    pkg = manifest.get("pkg", {}).get(name)
    if pkg is None:
        raise SystemExit(f"[bootstrap] manifest has no pkg.{name}")
    tgt = pkg.get("target", {}).get(triple)
    if tgt is None or not tgt.get("available", False):
        raise SystemExit(f"[bootstrap] pkg.{name}.target.{triple} unavailable")
    return {
        "url": tgt.get("xz_url") or tgt["url"],
        "hash": tgt.get("xz_hash") or tgt["hash"],
    }


def extract_into(tarball: str, prefix: str) -> None:
    """Merge the tarball's component dir(s) into the prefix (the rustup
    assembly shape: topdir/rustc/* -> prefix/*, topdir/rust-std-<triple>/*
    -> prefix/*, ...)."""
    with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR", "/tmp")) as td:
        with tarfile.open(tarball, "r:xz") as tf:
            tf.extractall(td, filter="data")
        top = os.listdir(td)
        if len(top) != 1:
            raise SystemExit(f"[bootstrap] unexpected tarball top level: {top}")
        topdir = os.path.join(td, top[0])
        for entry in os.listdir(topdir):
            src = os.path.join(topdir, entry)
            if os.path.isdir(src):
                # A component dir (rustc/, cargo/, rust-std-<triple>/, ...):
                # its CONTENTS merge into the prefix (bin/, lib/, ...).
                for child in os.listdir(src):
                    csrc = os.path.join(src, child)
                    cdst = os.path.join(prefix, child)
                    if os.path.isdir(csrc):
                        if not os.path.isdir(cdst):
                            shutil.copytree(csrc, cdst, symlinks=True)
                        else:
                            for root, dirs, files in os.walk(csrc):
                                rel = os.path.relpath(root, csrc)
                                target = os.path.join(cdst, rel)
                                os.makedirs(target, exist_ok=True)
                                for d in dirs:
                                    os.makedirs(os.path.join(target, d), exist_ok=True)
                                for f in files:
                                    s = os.path.join(root, f)
                                    d2 = os.path.join(target, f)
                                    if os.path.lexists(d2):
                                        os.unlink(d2)
                                    if os.path.islink(s):
                                        os.symlink(os.readlink(s), d2)
                                    else:
                                        shutil.copy2(s, d2)
                    else:
                        shutil.copy2(csrc, cdst)
            else:
                shutil.copy2(src, os.path.join(prefix, entry))


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--manifest", required=True)
    ap.add_argument("--name", required=True)
    ap.add_argument("--components", default=",".join(DEFAULT_COMPONENTS))
    ap.add_argument("--triple", default="x86_64-unknown-linux-gnu")
    ap.add_argument("--prefix-root", default="/home/z/my-project/.toolchains")
    args = ap.parse_args()

    if args.manifest.startswith("http"):
        with tempfile.NamedTemporaryFile(suffix=".toml", delete=False) as nf:
            fetch(args.manifest, nf.name)
            manifest_path = nf.name
    else:
        manifest_path = args.manifest
    with open(manifest_path, "rb") as fh:
        manifest = tomllib.load(fh)

    prefix = os.path.join(args.prefix_root, args.name)
    os.makedirs(prefix, exist_ok=True)
    receipt = {"name": args.name, "triple": args.triple, "components": {}}

    for comp in [c.strip() for c in args.components.split(",") if c.strip()]:
        spec = component_spec(manifest, comp, args.triple)
        with tempfile.NamedTemporaryFile(suffix=".tar.xz", delete=False) as nf:
            tarball = nf.name
        fetch(spec["url"], tarball)
        got = sha256(tarball)
        if got != spec["hash"]:
            raise SystemExit(
                f"[bootstrap] sha256 mismatch for {comp}: got {got}, "
                f"want {spec['hash']}"
            )
        print(f"[bootstrap] sha256 ok: {comp}", flush=True)
        extract_into(tarball, prefix)
        os.unlink(tarball)
        receipt["components"][comp] = {"url": spec["url"], "sha256": got}

    receipt["version"] = (
        subprocess.run(
            [os.path.join(prefix, "bin", "rustc"), "--version"],
            capture_output=True,
            text=True,
            check=False,
        ).stdout.strip()
        or "unknown"
    )
    with open(os.path.join(prefix, "bootstrap-receipt.json"), "w") as fh:
        json.dump(receipt, fh, indent=2)
    print(f"[bootstrap] prefix assembled: {prefix}", flush=True)
    print(f"[bootstrap] {receipt['version']}", flush=True)


if __name__ == "__main__":
    main()
