#!/usr/bin/env bash
# From this repository, with Rust and the locked dependencies cached.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d /tmp/sanxiu-research.XXXXXXXX)
trap 'rm -rf -- "$work"' EXIT
git -C "$here/../../.." archive 9aabb481031a -- Cargo.toml Cargo.lock apps crates xtask vendor | tar -x -C "$work"
cd "$work"
export TMPDIR="$work" CARGO_TARGET_DIR="$work/target" XDG_CONFIG_HOME="$work/config"
examples=crates/writer-store/examples
suite=crates/writer-store/tests/sync_layers
mkdir -p "$examples" "$suite"
cp "$here"/sync*rs "$examples/"
cp -r apps/writer/src/{drive,vps.rs,sync/protocol.rs,sync/protocol} "$suite/"
cat "$here/extra_cases.rs" >> "$suite/protocol/tests.rs"
cat > "$suite/main.rs" <<'RS'
#![allow(dead_code)]
mod drive;
mod vps;
mod protocol;
fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}
RS
cargo test --offline --locked --release -p writer-store --test drive --test sync_layers
for probe in sync_asset_probe sync_merge_probe sync_split_probe sync_probe; do
    cargo run --offline --locked --release -p writer-store --example "$probe"
done
