#!/bin/bash
# The W52 gate chain: the corpus acceptance test, the full workspace suite,
# the benches leg, clippy, fmt, and the bounds AFTER row — sequential, with
# cargo clean between heavy legs (the W47 phase-split discipline) and df at
# every boundary. Results land in gate52-logs/.
set -u
. /home/z/my-project/smelt/scripts/env.sh
LOG=/home/z/my-project/smelt/gate52-logs
cd /home/z/my-project/smelt

echo "=== corpus acceptance test ===" | tee $LOG/gate52-chain.log
cargo test -p smelt-driver --test m9_corpus_covered_artifact --all-features \
  > $LOG/gate52-corpus-artifact.log 2>&1
echo "CORPUS_TEST_RC=$?" >> $LOG/gate52-chain.log
grep "W52 corpus" $LOG/gate52-corpus-artifact.log >> $LOG/gate52-chain.log 2>/dev/null
grep "test result" $LOG/gate52-corpus-artifact.log >> $LOG/gate52-chain.log 2>/dev/null

df -h / | tail -1 >> $LOG/gate52-chain.log
echo "=== cargo clean (phase split) ===" >> $LOG/gate52-chain.log
cargo clean >> $LOG/gate52-chain.log 2>&1
df -h / | tail -1 >> $LOG/gate52-chain.log

echo "=== workspace suite ===" >> $LOG/gate52-chain.log
cargo test --workspace --all-features --no-fail-fast \
  > $LOG/gate52-suite-workspace.log 2>&1
echo "WORKSPACE_RC=$?" >> $LOG/gate52-chain.log
grep -c "test result: ok" $LOG/gate52-suite-workspace.log >> $LOG/gate52-chain.log 2>/dev/null
grep "test result: FAILED" $LOG/gate52-suite-workspace.log >> $LOG/gate52-chain.log 2>/dev/null | head -5
df -h / | tail -1 >> $LOG/gate52-chain.log

echo "=== benches leg ===" >> $LOG/gate52-chain.log
cargo test --workspace --benches --all-features > $LOG/gate52-benches.log 2>&1
echo "BENCH_RC=$?" >> $LOG/gate52-chain.log
grep -c "test result: ok" $LOG/gate52-benches.log >> $LOG/gate52-chain.log 2>/dev/null
df -h / | tail -1 >> $LOG/gate52-chain.log

echo "=== clippy ===" >> $LOG/gate52-chain.log
cargo clippy --workspace --all-targets --all-features -- -D warnings -W pedantic \
  > $LOG/gate52-clippy.log 2>&1
echo "CLIPPY_RC=$?" >> $LOG/gate52-chain.log
grep -c "^warning" $LOG/gate52-clippy.log >> $LOG/gate52-chain.log 2>/dev/null

echo "=== fmt check ===" >> $LOG/gate52-chain.log
cargo fmt --all --check > $LOG/gate52-fmt.log 2>&1
echo "FMT_RC=$?" >> $LOG/gate52-chain.log

echo "=== bounds AFTER row (plugin warm-edit, CORPUS-50) ===" >> $LOG/gate52-chain.log
cargo run -p xtask -- bounds --warm-edit --plugin --warm-corpus-dir /tmp/w52-corpus-probe \
  --corpus CORPUS-50 --workers 1 --perf gate52-logs > $LOG/gate52-bounds-after.log 2>&1
echo "BOUNDS_RC=$?" >> $LOG/gate52-chain.log
tail -2 $LOG/gate52-bounds-after.log >> $LOG/gate52-chain.log 2>/dev/null

echo "=== chain done ===" >> $LOG/gate52-chain.log
cat $LOG/gate52-chain.log
