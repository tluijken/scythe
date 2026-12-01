#!/usr/bin/env bash
# Scythe against REAPER on this machine: devbox run -- scripts/bench-vs-reaper.sh [--runs N] [--only a,b]
#
# Renders the same projects offline with both, alternating, and reports per project the wall
# clock time, CPU time (user + system), peak memory and how many times faster than real time,
# then whether the two renders null. Projects: synthetic stress projects (N tracks of one
# generated source through REAPER's stock effects, which Scythe reimplements) and copies of the
# REAPER projects under $SCYTHE_BENCH_CORPUS (default ~/music), read only: each copy renders a
# fixed range to a 32-bit float WAV of the master, with its media copied beside it, so neither
# program writes near the originals. Copies with NAM render in Scythe only (REAPER has no NAM);
# `--strip` copies drop it so both can render them. `*_open` copies render 0.1 s, and `empty`
# one silent second: their times are start-up plus opening the project.
#
# REAPER runs headless with its own configuration in the work folder (`-cfgfile`), never the
# user's. Results: $work/results.tsv and the table printed at the end.
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/env.sh

runs=3 only=""
while [ $# -gt 0 ]; do
  case "$1" in
    --runs) runs="$2"; shift 2 ;;
    --only) only=",$2,"; shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done

corpus="${SCYTHE_BENCH_CORPUS:-$HOME/music}"
work="${SCYTHE_VS_DIR:-${TMPDIR:-/tmp}/scythe-vs-reaper}"
reaper="${REAPER:-$(command -v reaper)}"
gnutime="$(nix shell nixpkgs#time -c sh -c 'command -v time')"
mkdir -p "$work/reaper-cfg" "$work/xdg/config" "$work/xdg/data" "$work/xdg/cache"

cargo build --release -q -p scythe-app
cargo build --release -q -p scythe-engine --example vs_reaper --example wav_diff
vs=target/release/examples/vs_reaper

# name, seconds rendered, and whether REAPER renders it too.
projects=()
add() { projects+=("$1:$2:$3"); }
wanted() { [ -z "$only" ] || [[ $only == *",$1,"* ]]; }

n10="$corpus/the_heritance/Preproductie 2025/Nummer 10/Nummer 10.RPP"
n1="$corpus/the_heritance/Preproductie 2025/Nummer 1/Nummer 1.RPP"
n6="$corpus/the_heritance/Preproductie 2025/Nummer 6/Nummer 6.RPP"
templates="$n10:$n1"

synth() { # name tracks seconds chain
  local dir="$work/$1"
  wanted "$1" || return 0
  if [ ! -f "$dir/$1.RPP" ]; then
    mkdir -p "$dir/out"
    "$vs" synth "$dir" "$1" "$2" "$3" "$4" "$templates" "$dir/out/$1.wav"
  fi
  add "$1" "$3" yes
}

copy() { # name source seconds-from seconds-to reaper(yes/no) [--strip]
  local name=$1 src=$2 from=$3 to=$4 both=$5 strip=${6:-}
  wanted "$name" || return 0
  local dir="$work/$name"
  # Copies made before they mixed at the render's rate are made again.
  if ! grep -q 'RENDER_RESAMPLE 3 0 0' "$dir/$name.RPP" 2>/dev/null; then
    mkdir -p "$dir/out"
    [ -d "$(dirname "$src")/Media" ] && cp -r "$(dirname "$src")/Media" "$dir/"
    "$vs" prepare "$src" "$dir/$name.RPP" "$dir/out/$name.wav" --range "$from" "$to" $strip |
      while IFS=$'\t' read -r _ a b; do mkdir -p "$(dirname "$b")"; cp -n "$a" "$b"; done
  fi
  add "$name" "$(awk -v a="$from" -v b="$to" 'BEGIN { print b - a }')" "$both"
}

synth empty 1 1 none
synth audio_64 64 60 none
synth eqcomp_32 32 60 eq,comp
synth chain_16 16 60 eq,comp,gate,delay,limit
synth verb_8 8 60 verb
synth verblong_8 8 60 verblong
# One effect on 32 tracks against none: what each effect costs in each program.
for fx in none eq comp gate delay limit verb verblong; do
  synth "fx_${fx}_32" 32 30 "$fx"
done
copy drumtest "$corpus/drumtest.RPP" 0 60 yes
copy drumtest_open "$corpus/drumtest.RPP" 0 0.1 yes
copy oefensessie "$corpus/the_heritance/Preproductie 2025/oefensessie/oefensessie.RPP" 0 60 yes
# (Condolence/live_set: REAPER stops at a dialog when it renders that project headless.)
copy nummer10_nonam "$n10" 30 90 yes --strip
copy nummer10_nonam_open "$n10" 30 30.1 yes --strip
copy nummer6_nam "$n6" 30 90 no

export XDG_CONFIG_HOME="$work/xdg/config" XDG_DATA_HOME="$work/xdg/data" XDG_CACHE_HOME="$work/xdg/cache"
export SCYTHE_SYSTEM_PLUGINS=0 SCYTHE_MEDIA_CACHE=0

results="$work/results.tsv"
: > "$results"
measure() { # engine name
  local engine=$1 name=$2 dir="$work/$2" t="$work/$2/$1.time"
  rm -f "$dir/out/$name.wav"
  local started
  started=$(date +%s%N)
  if [ "$engine" = reaper ]; then
    timeout 600 "$gnutime" -v -o "$t" env -u LD_LIBRARY_PATH "$reaper" -cfgfile "$work/reaper-cfg/reaper.ini" -nosplash \
      -renderproject "$dir/$name.RPP" > "$dir/$engine.log" 2>&1 || true
  else
    timeout 600 "$gnutime" -v -o "$t" target/release/scythe-app --render-project "$dir/$name.RPP" > "$dir/$engine.log" 2>&1 || true
  fi
  local wall=$(( $(date +%s%N) - started ))
  [ -f "$dir/out/$name.wav" ] && mv "$dir/out/$name.wav" "$dir/out/$name.$engine.wav"
  awk -v e="$engine" -v p="$name" -v w="$wall" -F': ' '
    /User time/ { u = $2 } /System time/ { s = $2 } /Maximum resident/ { m = $2 }
    END { printf "%s\t%s\t%.4f\t%.3f\t%d\n", e, p, w / 1e9, u + s, m }' "$t" >> "$results"
}

echo "load before: $(cut -d' ' -f1-3 /proc/loadavg)"
for run in $(seq "$runs"); do
  for entry in "${projects[@]}"; do
    IFS=: read -r name seconds both <<< "$entry"
    if [ "$both" = yes ]; then
      # Alternating which goes first, so neither always meets a warm cache.
      if [ $((run % 2)) = 1 ]; then measure reaper "$name"; measure scythe "$name"; else measure scythe "$name"; measure reaper "$name"; fi
    else
      measure scythe "$name"
    fi
  done
done
echo "load after: $(cut -d' ' -f1-3 /proc/loadavg)"

echo
printf "%-20s %7s | %-24s | %-24s | %7s | %9s %9s | %s\n" project seconds "Scythe wall s (min-max)" "REAPER wall s (min-max)" "ratio" "CPU S/R" "RSS MB S/R" "null"
for entry in "${projects[@]}"; do
  IFS=: read -r name seconds both <<< "$entry"
  stats() { # engine column: "median min max"
    awk -F'\t' -v e="$1" -v p="$name" -v c="$2" '$1 == e && $2 == p { print $c }' "$results" | sort -g |
      awk '{ v[NR] = $1 } END { if (NR) printf "%s %s %s", v[int((NR + 1) / 2)], v[1], v[NR]; else printf "- - -" }'
  }
  read -r sw smin smax <<< "$(stats scythe 3)"
  read -r rw rmin rmax <<< "$(stats reaper 3)"
  read -r sc _ _ <<< "$(stats scythe 4)"
  read -r rc _ _ <<< "$(stats reaper 4)"
  read -r sm _ _ <<< "$(stats scythe 5)"
  read -r rm _ _ <<< "$(stats reaper 5)"
  null="-"
  out="$work/$name/out/$name"
  if [ -f "$out.scythe.wav" ] && [ -f "$out.reaper.wav" ]; then
    null=$(target/release/examples/wav_diff "$out.reaper.wav" "$out.scythe.wav" 2>/dev/null | head -1 | sed 's/^aligned: //')
  fi
  awk -v n="$name" -v s="$seconds" -v sw="$sw" -v smin="$smin" -v smax="$smax" -v rw="$rw" -v rmin="$rmin" -v rmax="$rmax" \
    -v sc="$sc" -v rc="$rc" -v sm="$sm" -v rm="$rm" -v null="$null" 'BEGIN {
      ratio = (rw != "-" && sw > 0) ? sprintf("%.2fx", rw / sw) : "-"
      rws = (rw != "-") ? sprintf("%.3f (%.3f-%.3f)", rw, rmin, rmax) : "-"
      rcpu = (rc != "-") ? sprintf("%.2f", rc) : "-"
      rmem = (rm != "-") ? sprintf("%d", rm / 1024) : "-"
      printf "%-20s %7s | %-24s | %-24s | %7s | %4.2f/%-4s %4d/%-4s | %s\n", n, s, sprintf("%.3f (%.3f-%.3f)", sw, smin, smax), rws, ratio, sc, rcpu, sm / 1024, rmem, null
    }'
done
echo
echo "ratio: REAPER's wall time over Scythe's (above 1: Scythe is faster). Times are whole runs:"
echo "start-up, opening the project and rendering; 'empty' is start-up alone."
