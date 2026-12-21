#!/usr/bin/env bash
# Reproduce the audited behavior without opening a real vault or remote.
# The probes describe this revision, including its known limitations.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/sanxiu-readiness.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
cd "$root"
cp -R Cargo.toml Cargo.lock apps crates xtask vendor "$work/"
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
