#!/bin/bash
# The gate environment: the bootstrapped pinned nightly on PATH, no
# incremental (the disk profile), the gate log dir conventions.
# Source me: . scripts/env.sh
export PATH="/home/z/my-project/.toolchains/nightly-2026-12-06/bin:$PATH"
export CARGO_INCREMENTAL=0
unset RUSTC CARGO_HOME 2>/dev/null
cd /home/z/my-project/smelt
df -h / | tail -1
