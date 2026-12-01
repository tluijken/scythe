#!/usr/bin/env bash
# Measures whether projects play in real time on this machine (written for a Raspberry Pi 5 that
# runs scythe-server; works on any Linux). Per project:
#   offline   how many times faster than real time it renders (perf_probe, 512-frame blocks)
#   N fr      scythe-server playing it on the silent "Dummy" device at N frames per block: the
#             CPU figure of `--status` (render time over block time) as average and peak over
#             the run, and the blocks that took longer than their period (overruns)
#   p99       live_probe at the same block size, anticipative FX on: the 99th percentile block
#             render time as a share of the block period
# Nothing is heard and no audio device is opened. Effects that do not run (a NAM model or
# impulse response file that is not where the project says) are listed: copy those files to the
# same paths first, or the figures come out too low.
#
# Usage: measure.sh [options] project.RPP...
#   --bin DIR       scythe-server, perf_probe, live_probe and fx_status (default: beside this
#                   script, else the checkout's target/release)
#   --blocks LIST   block sizes to play at (default 128,64)
#   --start S       where playback starts, in seconds (default 30)
#   --seconds S     how long each real-time run is measured (default 20)
#   --offline S     seconds rendered offline (default 120)
#   --settle S      seconds to wait after the session opens before playing (default 5)
#   --work DIR      scratch folder (default ${TMPDIR:-/tmp}/scythe-measure)
#
# The projects are only read: each opens from a copy of its .RPP in the work folder, beside
# links to the rest of its folder (but its Backups), and Scythe's settings, caches and backups
# go to the work folder too. Logs per project and run stay there.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
bin="" blocks=128,64 start=30 seconds=20 offline=120 settle=5
work=${TMPDIR:-/tmp}/scythe-measure
projects=()
while [ $# -gt 0 ]; do
    case "$1" in
        --bin) bin=$2; shift 2 ;;
        --blocks) blocks=$2; shift 2 ;;
        --start) start=$2; shift 2 ;;
        --seconds) seconds=$2; shift 2 ;;
        --offline) offline=$2; shift 2 ;;
        --settle) settle=$2; shift 2 ;;
        --work) work=$2; shift 2 ;;
        -h | --help) sed -n '2,/^set -e/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
        -*) echo "unknown option $1" >&2; exit 2 ;;
        *) projects+=("$1"); shift ;;
    esac
done
if [ ${#projects[@]} = 0 ]; then
    echo "usage: $0 [options] project.RPP... (--help for more)" >&2
    exit 2
fi
if [ -z "$bin" ]; then
    if [ -x "$here/scythe-server" ]; then bin=$here; else bin=$here/../../target/release; fi
fi
for tool in "$bin/scythe-server" "$bin/perf_probe" "$bin/live_probe" "$bin/fx_status"; do
    [ -x "$tool" ] || [ -x "$bin/examples/$(basename "$tool")" ] || { echo "missing $tool" >&2; exit 1; }
done
tool() { if [ -x "$bin/$1" ]; then echo "$bin/$1"; else echo "$bin/examples/$1"; fi; }
command -v curl > /dev/null || { echo "measure.sh needs curl" >&2; exit 1; }

mkdir -p "$work"
work=$(cd "$work" && pwd)
export XDG_CONFIG_HOME=$work/xdg/config XDG_CACHE_HOME=$work/xdg/cache XDG_DATA_HOME=$work/xdg/data
export SCYTHE_SYSTEM_PLUGINS=0
mkdir -p "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_DATA_HOME"

model=$(tr -d '\0' 2>/dev/null < /proc/device-tree/model || grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //')
governor=$(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo "?")
{
    echo "machine: ${model:-$(uname -m)}, $(nproc) cores, governor $governor, $(awk '/MemTotal/ { printf "%.1f GB", $2 / 1048576 }' /proc/meminfo)"
    echo "kernel: $(uname -r), rtprio limit $(ulimit -r), memlock $(ulimit -l)"
    echo "load before: $(cut -d' ' -f1-3 /proc/loadavg)"
} | tee "$work/machine.txt"

# Copies the .RPP into the work folder beside links to everything else in its folder.
stage() { # source.RPP -> prints the copy's path
    local src=$1 dir name dst entry
    dir=$(cd "$(dirname "$src")" && pwd)
    name=$(basename "$src")
    dst=$work/projects/$(basename "$dir")-${name%.*}
    rm -rf "$dst"
    mkdir -p "$dst"
    for entry in "$dir"/* "$dir"/.[!.]*; do
        [ -e "$entry" ] || continue
        case "$(basename "$entry")" in
            Backups | *.RPP | *.rpp | *.rpp-bak | *.RPP-bak | *.rpp-undo) continue ;;
        esac
        ln -s "$entry" "$dst/"
    done
    cp "$src" "$dst/$name"
    echo "$dst/$name"
}

json_num() { grep -o "\"$1\":[0-9.]*" | head -1 | cut -d: -f2; }

# Plays the project in scythe-server on the Dummy device; prints "cpu_avg cpu_peak overruns xruns media_underruns scheduling".
play() { # project rate block log
    local rpp=$1 rate=$2 block=$3 log=$4 port token pid health i
    port=$((20000 + RANDOM % 20000))
    token=measure-$RANDOM$RANDOM
    "$(tool scythe-server)" "$rpp" --audio-host Dummy --sample-rate "$rate" --buffer-size "$block" --no-input \
        --control "127.0.0.1:$port" --token "$token" > "$log" 2>&1 &
    pid=$!
    api() { curl -fsS -m 5 -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
        -d "$1" "http://127.0.0.1:$port/api/command"; }
    for i in $(seq 600); do
        curl -fsS -m 2 "http://127.0.0.1:$port/api/health" > /dev/null 2>&1 && break
        kill -0 "$pid" 2>/dev/null || { echo "- - - - - failed"; return; }
        sleep 0.5
    done
    sleep "$settle"
    api "{\"cmd\":\"transport.seek\",\"position\":$start}" > /dev/null
    api '{"cmd":"transport.play"}' > /dev/null
    sleep 3
    health=$(api '{"cmd":"transport.health"}')
    local o0 x0 u0
    o0=$(json_num overloads <<< "$health")
    x0=$(json_num xruns <<< "$health")
    u0=$(json_num media_underruns <<< "$health")
    local sum=0 n=0 peak=0 cpu p
    local end=$(( $(date +%s) + ${seconds%.*} ))
    while [ "$(date +%s)" -lt "$end" ]; do
        health=$(api '{"cmd":"transport.health"}')
        cpu=$(json_num cpu <<< "$health")
        p=$(json_num cpu_peak <<< "$health")
        sum=$(awk -v a="$sum" -v b="$cpu" 'BEGIN { print a + b }')
        n=$((n + 1))
        peak=$(awk -v a="$peak" -v b="$p" -v c="$cpu" 'BEGIN { m = a; if (b > m) m = b; if (c > m) m = c; print m }')
        sleep 0.5
    done
    local sched
    sched=$(grep -o '"policy":"[A-Z_]*","priority":[0-9]*' <<< "$health" | sed 's/"policy":"\([A-Z_]*\)","priority":\([0-9]*\)/\1:\2/')
    api '{"cmd":"transport.stop"}' > /dev/null || true
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    awk -v s="$sum" -v n="$n" -v p="$peak" -v o0="$o0" -v o="$(json_num overloads <<< "$health")" \
        -v x0="$x0" -v x="$(json_num xruns <<< "$health")" -v u0="$u0" -v u="$(json_num media_underruns <<< "$health")" \
        -v sched="${sched:-?}" 'BEGIN { printf "%.1f %.1f %d %d %d %s\n", n ? s / n : 0, p, o - o0, x - x0, u - u0, sched }'
}

results=$work/results.tsv
: > "$results"
IFS=, read -r -a sizes <<< "$blocks"
for src in "${projects[@]}"; do
    [ -f "$src" ] || { echo "no such project: $src" >&2; continue; }
    rpp=$(stage "$src")
    dir=$(dirname "$rpp")
    name=$(basename "$dir")
    rate=$(awk '$1 == "SAMPLERATE" { print $2; exit }' "$rpp")
    [ -n "$rate" ] && [ "$rate" != 0 ] || rate=48000
    echo
    echo "== $name ($rate Hz)"

    "$(tool fx_status)" "$rpp" > "$dir/fx_status.log" 2>&1 || true
    missing=$(grep -c 'Unavailable' "$dir/fx_status.log" || true)
    grep 'Unavailable' "$dir/fx_status.log" | sed "s|^$rpp: |  not running: |" || true

    "$(tool perf_probe)" "$rpp" --rate "$rate" --block 512 --start "$start" --seconds "$offline" > "$dir/offline.log" 2>&1 || true
    factor=$(grep -o 'realtime factor [0-9.]*' "$dir/offline.log" | awk '{ print $3 }')
    echo "offline: ${factor:-failed}x real time ($dir/offline.log)"

    row="$name\t$rate\t${factor:--}\t$missing"
    for block in "${sizes[@]}"; do
        read -r avg peak over xr under sched <<< "$(play "$rpp" "$rate" "$block" "$dir/server-$block.log")"
        "$(tool live_probe)" "$rpp" --rate "$rate" --blocks "$block" --start "$start" --seconds 10 > "$dir/live-$block.log" 2>&1 || true
        p99=$(awk -v b="$block" '$1 == b && $2 == "on" { printf "%.0f", $4 / $6 * 100 }' "$dir/live-$block.log")
        echo "$block frames: cpu ${avg}% avg, ${peak}% peak, $over overruns, $xr xruns, $under media underruns, $sched; live_probe p99 ${p99:-?}%"
        row="$row\t$avg\t$peak\t$over\t${p99:--}\t$sched"
    done
    printf "%b\n" "$row" >> "$results"
done

echo
echo "load after: $(cut -d' ' -f1-3 /proc/loadavg)" | tee -a "$work/machine.txt"
echo
header=$(printf "%-28s %6s %8s %5s" project rate offline "off")
for block in "${sizes[@]}"; do header+=$(printf " | %-27s" "$block frames"); done
echo "$header"
sub=$(printf "%-28s %6s %8s %5s" "" "" "x RT" "")
for _ in "${sizes[@]}"; do sub+=$(printf " | %-27s" "cpu avg/peak  over   p99"); done
echo "$sub"
while IFS=$'\t' read -r -a f; do
    line=$(printf "%-28s %6s %8s %5s" "${f[0]:0:28}" "${f[1]}" "${f[2]}x" "${f[3]}")
    for ((i = 4; i + 4 < ${#f[@]} + 1; i += 5)); do
        line+=$(printf " | %5s/%-5s %6s %6s%%" "${f[i]}" "${f[i+1]}" "${f[i+2]}" "${f[i+3]}")
    done
    echo "$line"
done < "$results"
cat << 'EOF'

offline: times faster than real time the whole project renders in 512-frame blocks: below 1 it
  cannot play at all, near 1 anticipative FX has little room to render ahead.
off: effect slots that do not run (listed above per project), so the figures leave them out.
cpu avg/peak: scythe-server's CPU figure (render time over block time) while playing, in %;
  above about 70 % the block size is too small for the project. over: blocks that took longer
  than their period (each one is an audible dropout on a real device). p99: live_probe's 99th
  percentile block render time over the block period, anticipative FX on.
EOF
