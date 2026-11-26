#!/usr/bin/env bash
# Scythe's benchmark suite: devbox run -- scripts/bench.sh [--runs N] [--save FILE] [--baseline FILE]
#
# Builds the release benchmarks, runs them on the REAPER projects under $SCYTHE_BENCH_CORPUS
# (default ~/music) and prints every metric. The corpus is only read: the project that is
# rendered and opened ($SCYTHE_BENCH_PROJECT) is copied into a temporary directory with a link
# to its media, as is the MIDI-heavy one whose frames are timed ($SCYTHE_BENCH_MIDI_PROJECT),
# and the preferences, caches and renders go there too (the decoded-media cache is off, so
# loads decode). SCYTHE_BENCH_ONLY picks groups: device, project, engine, session, ui.
# --runs repeats the suite and keeps each metric's median. With --baseline the table compares
# against an earlier --save, and the score is the geometric mean of baseline/now over the
# metrics both have, each clamped to 0.1x-10x so a few tiny timings cannot dominate it, times
# 100: 100 is the baseline, 200 twice as fast on average.
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/env.sh

save="" baseline="" runs=1
while [ $# -gt 0 ]; do
  case "$1" in
    --runs) runs="$2"; shift 2 ;;
    --save) save="$2"; shift 2 ;;
    --baseline) baseline="$2"; shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done

corpus="${SCYTHE_BENCH_CORPUS:-$HOME/music}"
main="${SCYTHE_BENCH_PROJECT:-$corpus/the_heritance/Preproductie 2025/Nummer 6/Nummer 6.RPP}"
work="${SCYTHE_BENCH_DIR:-${TMPDIR:-/tmp}/scythe-bench}"
rm -rf "$work"
mkdir -p "$work/project" "$work/config" "$work/data" "$work/cache"
cp "$main" "$work/project/"
for dir in "$(dirname "$main")"/*/; do
  name=$(basename "$dir")
  [ "$name" = Backups ] || ln -s "$dir" "$work/project/$name"
done
project="$work/project/$(basename "$main")"
midi_main="${SCYTHE_BENCH_MIDI_PROJECT:-$corpus/drumtest.RPP}"
mkdir -p "$work/midi"
cp "$midi_main" "$work/midi/"
midi_project="$work/midi/$(basename "$midi_main")"
mapfile -d '' projects < <(find "$corpus" -name '*.RPP' -print0 | sort -z)

export XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" XDG_CACHE_HOME="$work/cache"
export SCYTHE_MEDIA_CACHE=0 SCYTHE_SYSTEM_PLUGINS=0

cargo build --release -q -p scythe-session --example bench
cargo test --release -q -p scythe-app --no-run 2>/dev/null
results="$work/results.txt"
only=",${SCYTHE_BENCH_ONLY:-device,project,engine,session,ui},"
for run in $(seq "$runs"); do
  out="$work/run$run.txt"
  : > "$out"
  if [ "$only" != ",ui," ]; then
    target/release/examples/bench "$work/out" "$project" "${projects[@]}" | tee -a "$out"
  fi
  if [[ $only == *,ui,* ]]; then
    SCYTHE_BENCH_PROJECT="$project" SCYTHE_BENCH_MIDI_PROJECT="$midi_project" cargo test --release -q -p scythe-app ui_frame_bench -- --ignored --nocapture \
      | grep '^METRIC' | tee -a "$out"
  fi
done
# Each metric's median over the runs, in the order the first run printed them.
grep -h '^METRIC' "$work"/run*.txt | sort -k2,2 -k3,3g | awk '
  { v[$2, ++c[$2]] = $3; u[$2] = $4 }
  END { for (m in c) print "METRIC", m, v[m, int((c[m] + 1) / 2)], u[m] }' > "$work/median.txt"
awk 'NR == FNR { line[$2] = $0; next } $1 == "METRIC" && ($2 in line) { print line[$2] }' \
  "$work/median.txt" "$work/run1.txt" > "$results"

[ -n "$save" ] && cp "$results" "$save"
echo
if [ -n "$baseline" ]; then
  awk '
    FNR == NR && $1 == "METRIC" { base[$2] = $3; next }
    $1 == "METRIC" { now[$2] = $3; unit[$2] = $4; order[++n] = $2 }
    END {
      printf "%-38s %14s %14s %9s\n", "metric", "baseline", "now", "speedup"
      for (i = 1; i <= n; i++) {
        m = order[i]
        if (!(m in base) || base[m] <= 0 || now[m] <= 0) { printf "%-38s %14s %11.3f %-2s %9s\n", m, "-", now[m], unit[m], "-"; continue }
        s = base[m] / now[m]; c = s > 10 ? 10 : s < 0.1 ? 0.1 : s; logs += log(c); k++
        printf "%-38s %11.3f %-2s %11.3f %-2s %8.2fx\n", m, base[m], unit[m], now[m], unit[m], s
      }
      if (k) printf "\nScythe benchmark score: %.1f (baseline = 100; geometric mean of %d speedups, each clamped to 0.1x-10x)\n", 100 * exp(logs / k), k
    }' "$baseline" "$results"
else
  echo "Scythe benchmark score: 100 (no --baseline given; this run is the baseline)"
fi
