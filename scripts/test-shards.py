#!/usr/bin/env python3
"""Run the workspace's compiled test binaries in bounded parallel shards.

`cargo test --workspace --all-features` builds every test binary and runs
them one after the other. The binaries are independent processes: each
owns its scratch tree (PID-named temp dirs) and each pins process-global
env for itself, so the single-threaded-per-binary contract the suite
documents is preserved while separate binaries execute concurrently. The
build matches `cargo test` (same feature flags, same set of test targets
and doc tests); each binary still runs under `RUST_TEST_THREADS=1` and in
its own package directory with the same runtime env cargo would pass it.

The CORPUS-50 gates (50 ten-kLOC crates, ~2 GB scratch target each) are
the one measured exception: they build whole corpora through the driver
and a concurrent second corpus build has been observed to abort a session
under the runner's memory budget (`m2_gate_why.rs`'s INV-12 comment).
Those binaries run one at a time on their own lane while the remaining
binaries share the other lane(s).

Concurrency is capped at 2 by default (bounded CPU/memory on the 2-3
vCPU CI runners); override with `SMELT_TEST_SHARDS`.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time

LIBMARK = "DYLD_LIBRARY_PATH" if sys.platform == "darwin" else "LD_LIBRARY_PATH"

EXCLUSIVE_BINARIES = {
    "m2_gate_why",
    "m2_sched_real",
    "m9_corpus_covered_artifact",
    "m9_w55_covered_warm_load",
    "m8_small_host_shape",
}


def shard_count():
    override = os.environ.get("SMELT_TEST_SHARDS")
    if override:
        return max(1, int(override))
    return min(2, max(1, os.cpu_count() or 1))


def build_test_binaries(cargo):
    """Build all test targets and return (name, executable, manifest dir)."""
    cmd = [
        cargo,
        "test",
        "--workspace",
        "--all-features",
        "--no-run",
        "--message-format=json-render-diagnostics",
    ]
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True)
    binaries = []
    for line in proc.stdout:
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if (
            message.get("reason") == "compiler-artifact"
            and message.get("executable")
            and message.get("profile", {}).get("test")
        ):
            binaries.append(
                (
                    message["target"]["name"],
                    message["executable"],
                    os.path.dirname(message["manifest_path"]),
                )
            )
    if proc.wait() != 0:
        sys.exit(proc.returncode)
    return binaries


def resolve_toolchain(repo):
    """The repo's active toolchain name and concrete cargo/rustc binaries.

    `rustup which` ignores rust-toolchain.toml, so resolve the active
    toolchain explicitly (the repo's pinned nightly) and export its name
    as RUSTUP_TOOLCHAIN: invoking the concrete cargo binary bypasses the
    rustup proxy, which would otherwise leave cargo's `rustc` call
    resolving the runner's default toolchain instead of the pinned one.
    """
    rustup = shutil.which("rustup")
    if rustup:
        active = subprocess.run(
            [rustup, "show", "active-toolchain"],
            cwd=repo,
            capture_output=True,
            text=True,
            check=False,
        )
        if active.returncode == 0 and active.stdout.strip():
            toolchain = active.stdout.split()[0]
            binaries = {}
            for name in ("cargo", "rustc"):
                resolved = subprocess.run(
                    [rustup, "which", "--toolchain", toolchain, name],
                    cwd=repo,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if resolved.returncode != 0:
                    break
                binaries[name] = resolved.stdout.strip()
            if len(binaries) == 2:
                return toolchain, binaries["cargo"], binaries["rustc"]
    return None, shutil.which("cargo") or "cargo", shutil.which("rustc") or "rustc"


def main():
    repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    os.chdir(repo)
    toolchain, cargo, rustc = resolve_toolchain(repo)
    if toolchain:
        os.environ["RUSTUP_TOOLCHAIN"] = toolchain
    sysroot = subprocess.check_output([rustc, "--print", "sysroot"], text=True).strip()

    started = time.time()
    binaries = build_test_binaries(cargo)
    if not binaries:
        print("test-shards: no test binaries were produced", file=sys.stderr)
        return 1
    print(
        f"test-shards: {len(binaries)} test binaries built in "
        f"{time.time() - started:.1f}s; running with {shard_count()} shard(s)",
        flush=True,
    )

    lock = threading.Lock()
    failures = []
    timings = []

    def run_binary(name, executable, manifest_dir):
        target_debug = executable
        while target_debug and os.path.basename(target_debug) != "debug":
            target_debug = os.path.dirname(target_debug)
        deps = os.path.join(target_debug, "deps") if target_debug else ""
        env = dict(os.environ)
        env["RUST_TEST_THREADS"] = "1"
        env["CARGO"] = cargo
        env["RUSTC"] = rustc
        previous = env.get(LIBMARK, "")
        paths = [deps, os.path.join(sysroot, "lib"), previous]
        env[LIBMARK] = ":".join(part for part in paths if part)
        begin = time.time()
        with tempfile.TemporaryFile() as log:
            rc = subprocess.call(
                [executable], stdout=log, stderr=subprocess.STDOUT, env=env, cwd=manifest_dir
            )
            log.seek(0)
            output = log.read().decode("utf-8", "replace")
        elapsed = time.time() - begin
        with lock:
            timings.append((elapsed, name))
            if rc == 0:
                print(f"  ok   {elapsed:7.1f}s {name}", flush=True)
            else:
                print(f"  FAIL {elapsed:7.1f}s {name} (exit {rc})", flush=True)
                failures.append((name, output))

    exclusive = [entry for entry in binaries if entry[0] in EXCLUSIVE_BINARIES]
    general = [entry for entry in binaries if entry[0] not in EXCLUSIVE_BINARIES]
    shards = shard_count()

    def worker(queue, queue_lock):
        while True:
            with queue_lock:
                if not queue:
                    return
                name, executable, manifest_dir = queue.pop()
            run_binary(name, executable, manifest_dir)

    threads = []
    if shards == 1 or not exclusive:
        threads.append(threading.Thread(target=worker, args=(list(binaries), threading.Lock())))
    else:
        threads.append(threading.Thread(target=worker, args=(exclusive, threading.Lock())))
        general_lock = threading.Lock()
        for _ in range(shards - 1):
            threads.append(threading.Thread(target=worker, args=(general, general_lock)))
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()

    for name, output in failures:
        print(f"\n=== {name} output ===\n{output}", flush=True)

    doc = subprocess.call(
        [cargo, "test", "--workspace", "--all-features", "--doc"],
        env={**os.environ, "RUST_TEST_THREADS": "1"},
    )
    if doc != 0:
        failures.append(("doc tests", ""))

    timings.sort(reverse=True)
    print("\ntest-shards: slowest binaries:")
    for elapsed, name in timings[:10]:
        print(f"  {elapsed:7.1f}s {name}")
    print(
        f"test-shards: total {time.time() - started:.1f}s, "
        f"{len(binaries)} binaries, {len(failures)} failure(s)"
    )
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
