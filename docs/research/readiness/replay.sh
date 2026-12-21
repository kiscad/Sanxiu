#!/usr/bin/env bash
# Reproduce the audited behavior without opening a real vault or remote.
# The probes describe this revision, including its known limitations.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/sanxiu-readiness.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
cd "$root"
# These assertions intentionally describe the old bugs. Never run them
# against a checkout with fixes or mixed source files from a dirty tree.
baseline=6c63e0fdb73ffb35e2061dc886f753106f5f2da7
if ! git cat-file -e "$baseline^{commit}" 2>/dev/null; then
    echo "Baseline $baseline is absent. Run in a repository with that history." >&2
    exit 1
fi
git archive "$baseline" Cargo.toml Cargo.lock apps crates xtask vendor docs/research | tar xf - -C "$work"
here="$work/docs/research/readiness"
cd "$work"
export TMPDIR="$work" XDG_CONFIG_HOME="$work/config" WRITER_DATA_DIR="$work/isolated"
suite=crates/writer-store/tests/readiness
examples=crates/writer-store/examples
mkdir -p "$suite/sync" "$examples"
cp -R apps/writer/src/{drive,vps.rs} "$suite/"
cp -R apps/writer/src/sync/{protocol,protocol.rs} "$suite/sync/"
cat "$here/cases.rs" >> "$suite/sync/protocol/tests.rs"
cat > "$suite/main.rs" <<'RS'
#![allow(dead_code, unused_imports)]
mod drive;
mod vps;
mod sync { mod protocol; }
fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}
RS
cp "$here/../probes/"{sync_probe,product_repository}.rs "$here/receiving_cost.rs" "$examples/"
cargo test --release --locked -p writer-store --test readiness probe_ -- --nocapture --test-threads=1
cargo run --release --locked -p writer-store --example product_repository
cargo run --release --locked -p writer-store --example receiving_cost
