#!/usr/bin/env bash
# Builds scythe-server and the probes measure.sh runs on the Raspberry Pi itself (or any Debian
# or Ubuntu machine), for when no cross-built package is at hand: installs the build packages
# with apt and Rust with rustup when they are missing, then builds in release and puts the
# programs with measure.sh in target/pi/scythe-pi-<arch>/. Run it from a checkout of Scythe.
# A first build on a Pi 5 takes a while (expect 15-30 minutes).
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../.."

need=()
for p in build-essential pkg-config libasound2-dev libjack-jackd2-dev curl; do
    dpkg -s "$p" > /dev/null 2>&1 || need+=("$p")
done
if [ ${#need[@]} -gt 0 ]; then
    sudo apt-get update
    sudo apt-get install -y "${need[@]}"
fi
if ! command -v cargo > /dev/null; then
    [ -x "$HOME/.cargo/bin/cargo" ] || curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    . "$HOME/.cargo/env"
fi

cargo build --release --locked -p scythe-server
cargo build --release --locked -p scythe-engine --example perf_probe --example live_probe --example fx_status

out=${CARGO_TARGET_DIR:-target}/release
stage=${CARGO_TARGET_DIR:-target}/pi/scythe-pi-$(uname -m)
rm -rf "$stage"
mkdir -p "$stage"
cp "$out/scythe-server" "$out/examples/perf_probe" "$out/examples/live_probe" "$out/examples/fx_status" \
    "$here/measure.sh" "$stage/"
echo "$stage"
