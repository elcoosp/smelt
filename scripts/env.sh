#!/bin/bash
# The gate environment: the bootstrapped pinned nightly on PATH, no
# incremental (the disk profile), the gate log dir conventions.
# Source me: . scripts/env.sh
export PATH="/home/z/my-project/.toolchains/nightly-2026-12-06/bin:$PATH"
# The bootstrapped prefix has no rustup shim, so the loader path must name
# the toolchain's own libdir: rustc's private libLLVM lives there.
export LD_LIBRARY_PATH="/home/z/my-project/.toolchains/nightly-2026-12-06/lib:${LD_LIBRARY_PATH:-}"
export CARGO_INCREMENTAL=0
unset RUSTC CARGO_HOME 2>/dev/null
cd /home/z/my-project/smelt
df -h / | tail -1
