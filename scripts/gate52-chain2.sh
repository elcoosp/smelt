#!/bin/bash
# The gate chain v2: preflight-guarded (the ENOSPC discipline — every leg
# records its disk state; a leg that cannot start is recorded, never faked).
set -u
. /home/z/my-project/smelt/scripts/env.sh
LOG=/home/z/my-project/smelt/gate52-logs
cd /home/z/my-project/smelt
FREE() { df --output=avail -B1 / | tail -1; }

echo "=== chain v2 ===" >> $LOG/gate52-chain.log
echo "PREFLIGHT free=$(FREE)" >> $LOG/gate52-chain.log

echo "=== clippy leg ===" >> $LOG/gate52-chain.log
cargo clippy --workspace --all-targets --all-features -- -D warnings -W pedantic \
  > $LOG/gate52-clippy.log 2>&1
echo "CLIPPY_RC=$?" >> $LOG/gate52-chain.log
grep -c "^warning\|^error" $LOG/gate52-clippy.log >> $LOG/gate52-chain.log 2>/dev/null
df -h / | tail -1 >> $LOG/gate52-chain.log

echo "=== benches leg ===" >> $LOG/gate52-chain.log
cargo test --workspace --benches --all-features > $LOG/gate52-benches.log 2>&1
echo "BENCH_RC=$?" >> $LOG/gate52-chain.log
grep -c "test result: ok" $LOG/gate52-benches.log >> $LOG/gate52-chain.log 2>/dev/null
df -h / | tail -1 >> $LOG/gate52-chain.log

echo "=== cargo clean (phase split) ===" >> $LOG/gate52-chain.log
cargo clean >> /dev/null 2>&1
echo "PREFLIGHT free=$(FREE)" >> $LOG/gate52-chain.log

echo "=== bounds AFTER leg ===" >> $LOG/gate52-chain.log
cargo run -p xtask -- bounds --warm-edit --plugin --warm-corpus-dir /tmp/w52-corpus-probe \
  --corpus CORPUS-50 --workers 1 --perf gate52-logs > $LOG/gate52-bounds-after.log 2>&1
echo "BOUNDS_RC=$?" >> $LOG/gate52-chain.log
tail -3 $LOG/gate52-bounds-after.log >> $LOG/gate52-chain.log 2>/dev/null
df -h / | tail -1 >> $LOG/gate52-chain.log

echo "=== chain v2 done ===" >> $LOG/gate52-chain.log
tail -30 $LOG/gate52-chain.log
