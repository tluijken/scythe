#!/usr/bin/env bash
# Builds scythe-server and the tools measure.sh runs (perf_probe, live_probe, fx_status) for a
# Raspberry Pi 5 (aarch64 Linux) on an x86_64 Linux machine with nix, and packs them with
# measure.sh into target/pi/scythe-pi-aarch64.tar.gz.
#
# The programs need glibc 2.36 or newer (Debian 12 bookworm, Raspberry Pi OS 12 and later): zig
# links them against that version (cargo-zigbuild), and ALSA and JACK come from Debian bookworm's
# arm64 packages, fetched into a sysroot and checked against the hashes in Debian's index. The
# Rust toolchain is rustup's stable with the aarch64 standard library, kept apart from
# ~/.rustup. Both stay under $XDG_CACHE_HOME/scythe-pi.
#
# Usage: scripts/pi/cross-build.sh [--smoke]
#   --smoke  then runs the programs under qemu-aarch64 against the bookworm sysroot:
#            --version, --list-devices, and a session on the silent clock asked for its --status
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../.."

if [ -z "${SCYTHE_PI_SHELL:-}" ]; then
    exec env SCYTHE_PI_SHELL=1 nix shell nixpkgs#rustup nixpkgs#zig nixpkgs#cargo-zigbuild nixpkgs#pkg-config \
        -c "$0" "$@"
fi

smoke=0
for a in "$@"; do
    case "$a" in
        --smoke) smoke=1 ;;
        *) echo "unknown argument $a" >&2; exit 2 ;;
    esac
done

target=aarch64-unknown-linux-gnu
glibc=2.36
cache=${XDG_CACHE_HOME:-$HOME/.cache}/scythe-pi
sysroot=$cache/sysroot-bookworm-arm64
mirror=https://deb.debian.org/debian
packages=(libc6 libgcc-s1 libasound2 libasound2-data libasound2-dev libjack-jackd2-0 libjack-jackd2-dev)
target_dir=${CARGO_TARGET_DIR:-target}

fetch_sysroot() {
    [ -f "$sysroot/.complete" ] && return 0
    local dl=$cache/debs
    rm -rf "$sysroot"
    mkdir -p "$dl" "$sysroot"
    curl -fsSL "$mirror/dists/bookworm/Release" -o "$dl/Release"
    curl -fsSL "$mirror/dists/bookworm/main/binary-arm64/Packages.xz" -o "$dl/Packages.xz"
    local sum
    sum=$(awk '/^SHA256:/ { s = 1; next } /^[^ ]/ { s = 0 } s && $3 == "main/binary-arm64/Packages.xz" { print $1 }' "$dl/Release")
    echo "$sum  $dl/Packages.xz" | sha256sum -c --quiet
    xz -dc "$dl/Packages.xz" > "$dl/Packages"
    local p file deb unpack
    for p in "${packages[@]}"; do
        read -r file sum < <(awk -v p="$p" '
            $1 == "Package:" { cur = $2; f = ""; s = "" }
            cur == p && $1 == "Filename:" { f = $2 }
            cur == p && $1 == "SHA256:" { s = $2 }
            /^$/ && cur == p && f != "" { print f, s; exit }' "$dl/Packages")
        deb=$dl/$(basename "$file")
        [ -f "$deb" ] || curl -fsSL "$mirror/$file" -o "$deb"
        echo "$sum  $deb" | sha256sum -c --quiet
        unpack=$(mktemp -d)
        (cd "$unpack" && ar x "$deb")
        tar -xf "$unpack"/data.tar.* -C "$sysroot"
        rm -rf "$unpack"
        echo "sysroot: $(basename "$deb")"
    done
    touch "$sysroot/.complete"
}

fetch_sysroot

export RUSTUP_HOME=$cache/rustup RUSTUP_TOOLCHAIN=stable
rustup toolchain list | grep -q '^stable' || rustup toolchain install stable --profile minimal
rustup target list --installed | grep -qx "$target" || rustup target add "$target"

tvar=${target//-/_}
export "PKG_CONFIG_ALLOW_CROSS_$tvar=1"
export "PKG_CONFIG_SYSROOT_DIR_$tvar=$sysroot"
export "PKG_CONFIG_LIBDIR_$tvar=$sysroot/usr/lib/aarch64-linux-gnu/pkgconfig:$sysroot/usr/share/pkgconfig"

cargo zigbuild --release --locked --target "$target.$glibc" -p scythe-server
cargo zigbuild --release --locked --target "$target.$glibc" -p scythe-engine --example perf_probe --example live_probe --example fx_status

out=$target_dir/$target/release
bins=("$out/scythe-server" "$out/examples/perf_probe" "$out/examples/live_probe" "$out/examples/fx_status")
for bin in "${bins[@]}"; do
    newest=$(readelf -V "$bin" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)
    if [ "$(printf '%s\n' "$newest" "GLIBC_$glibc" | sort -V | tail -1)" != "GLIBC_$glibc" ]; then
        echo "$bin needs $newest, newer than glibc $glibc" >&2
        exit 1
    fi
    echo "$(basename "$bin"): needs up to $newest; libraries: $(readelf -d "$bin" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' | tr '\n' ' ')"
done

stage=$target_dir/pi/scythe-pi-aarch64
rm -rf "$stage"
mkdir -p "$stage"
cp "${bins[@]}" "$here/measure.sh" "$stage/"
tar -C "$target_dir/pi" -czf "$target_dir/pi/scythe-pi-aarch64.tar.gz" scythe-pi-aarch64
echo "$target_dir/pi/scythe-pi-aarch64.tar.gz"

if [ "$smoke" = 1 ]; then
    export SCYTHE_SYSTEM_PLUGINS=0
    run() { qemu-aarch64 -L "$sysroot" "$@"; }
    run "$stage/scythe-server" --version
    run "$stage/scythe-server" --list-devices
    home=$(mktemp -d)
    trap 'kill "${pid:-}" 2>/dev/null || true; rm -rf "$home"' EXIT
    port=$((20000 + RANDOM % 20000))
    XDG_CONFIG_HOME=$home/config XDG_CACHE_HOME=$home/cache XDG_DATA_HOME=$home/data \
        qemu-aarch64 -L "$sysroot" "$stage/scythe-server" --null-audio --control "127.0.0.1:$port" &
    pid=$!
    for _ in $(seq 60); do
        sleep 1
        run "$stage/scythe-server" --status --control "127.0.0.1:$port" 2>/dev/null && break
    done
    kill "$pid"
    wait "$pid" || true
fi
