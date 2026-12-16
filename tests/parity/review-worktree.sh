#!/usr/bin/env bash
# Run the frozen external probes on a snapshot of the current source (including
# untracked modules). Keep the original probes and the working tree untouched.
set -euo pipefail
repo=$(git -C "$(dirname -- "$0")" rev-parse --show-toplevel)
base="$repo/docs/review-r3"
if [[ ! -f "$base/run.sh" || ! -d "$base/probes" ]]; then
    echo 'Local R3 probe bundle missing. Run cargo run --locked -p xtask -- replay for the repository tests.' >&2
    exit 2
fi
helper=$(mktemp -d)
trap 'rm -rf -- "$helper"' EXIT
# Only replace the location of the external probes and source acquisition.
# The old runner otherwise archives HEAD, which omits ongoing changes.
export REVIEW_PROBE_HOME="$base"
sed -e 's|^base=.*|base="$REVIEW_PROBE_HOME"|' \
    -e 's|^git -C "$repo" archive "$revision" |tar -C "$repo" -cf - Cargo.toml Cargo.lock apps crates tests xtask |' \
    -e 's|^echo "Review |echo "Review worktree based on |' \
    "$base/run.sh" > "$helper/run.sh"
grep -q '^tar -C "$repo" -cf - Cargo.toml Cargo.lock' "$helper/run.sh"
bash "$helper/run.sh" HEAD
