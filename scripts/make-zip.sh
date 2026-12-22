#!/bin/bash
# Build the delivery zip: the FULL tree — `git ls-files` plus the explicit
# untracked enumeration (ship.toml, .github/pr-body.md, the gate logs, the
# scripts, the W50 final-state doc) — never `--others --exclude-standard`
# (the task's own rule: explicit enumeration, every untracked artifact
# named). Excludes ONLY .git/, target/, corpora scratch, and caches.
set -euo pipefail
NAME="${1:?usage: make-zip.sh <name>.zip}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

LIST="$(mktemp)"
git ls-files > "$LIST"
# The explicit untracked enumeration: the delivery's own artifacts.
# W53's lesson (this session's anchor miss): every new test file is named
# here EXPLICITLY — the W53 session's zip dropped
# crates/smelt-codegen/tests/m9_w53_panic_edge_fidelity.rs because only
# the gate-log directory enumeration matched, and the dropped file cost
# the next session its acceptance suite.
for f in ship.toml .github/pr-body.md W50-FINAL-STATE.md crates/smelt-driver/tests/m9_corpus_covered_artifact.rs \
    crates/smelt-driver/tests/m9_w55_covered_warm_load.rs \
    crates/smelt-codegen/tests/m9_w53_panic_edge_fidelity.rs \
    crates/smelt-codegen/tests/m9_w55_chained_checked_add.rs \
    crates/smelt-codegen/tests/m9_w54_bitwise_trio.rs \
    crates/smelt-codegen/tests/m9_w56_shift_edge.rs \
    crates/smelt-cas/tests/m9_w56_shift_encodings.rs \
    crates/smelt-codegen/tests/m9_w57_div_rem_edge.rs \
    crates/smelt-cas/tests/m9_w57_div_encodings.rs \
    crates/smelt/tests/m9_w53_test_path_panic.rs \
    crates/smelt-cas/src/session_clock.rs \
    vendor/cc_vendor/cc/src/target/apple.rs \
    vendor/cc_vendor/cc/src/target/generated.rs \
    vendor/cc_vendor/cc/src/target/llvm.rs \
    vendor/cc_vendor/cc/src/target/parser.rs \
    crates/smelt-driver/src/pool.rs \
    crates/smelt-driver/src/build_script.rs \
    crates/smelt-driver/tests/m9_relative_root_spawn.rs \
    crates/smelt-driver/tests/m9_warm_load_reduction.rs \
    crates/smelt-driver/tests/m9_warm_load_diagnosis.rs \
    crates/smelt-driver/examples/warm_load_reduction_demo.rs \
    crates/smelt/tests/m9_checkout_macro_deps.rs \
    crates/smelt-driver/benches/checkout_macro_deps.rs \
    crates/smelt-driver/examples/checkout_macro_deps_demo.rs \
    crates/smelt/tests/m9_macro_closure_dedup.rs \
    crates/smelt/tests/m9_macro_multiversion_closure.rs \
    crates/smelt-driver/benches/macro_closure_dedup.rs \
    crates/smelt-driver/benches/macro_multiversion_closure.rs \
    crates/smelt-driver/examples/macro_closure_dedup_demo.rs \
    crates/smelt-driver/examples/macro_multiversion_closure_demo.rs; do
    [ -f "$f" ] && echo "$f" >> "$LIST"
done
# The gate evidence logs + the scripts (untracked by design, delivered in
# the zip beside the perf/ artifacts — the gate0/48/49/50 convention).
for d in gate0-logs gate48-logs gate49-logs gate50-logs gate51-logs gate52-logs gate53-logs gate55-logs gate-m12-logs gate300-logs scripts; do
    if [ -d "$d" ]; then
        find "$d" -type f | sort >> "$LIST"
    fi
done
sort -u "$LIST" -o "$LIST"

# The proof set: the spine files ride; no .git/ or target/ escape.
grep -qx "Cargo.toml" "$LIST" || { echo "zip: Cargo.toml missing" >&2; exit 1; }
grep -qx "Cargo.lock" "$LIST" || { echo "zip: Cargo.lock missing" >&2; exit 1; }
grep -qx ".gitignore" "$LIST" || { echo "zip: .gitignore missing" >&2; exit 1; }
grep -qx ".github/workflows/ci.yml" "$LIST" || { echo "zip: ci.yml missing" >&2; exit 1; }
if grep -qE "(^|/)\.git/" "$LIST"; then echo "zip: .git escape" >&2; exit 1; fi
if grep -E "(^|/)target/" "$LIST" | grep -vq "^vendor/"; then echo "zip: target escape" >&2; exit 1; fi

rm -f "$NAME"
COUNT=0
while IFS= read -r f; do
    if [ -f "$f" ]; then
        install -D "$f" "$ROOT/.zipstage/$f"
        COUNT=$((COUNT + 1))
    fi
done < "$LIST"
(cd "$ROOT/.zipstage" && zip -q -r "$NAME" .)
mv "$ROOT/.zipstage/$NAME" "$ROOT/$NAME"
rm -rf "$ROOT/.zipstage"
echo "zip: $NAME ($COUNT paths)"
unzip -l "$NAME" | tail -1
rm -f "$LIST"
