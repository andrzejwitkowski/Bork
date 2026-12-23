#!/usr/bin/env bash
# Makes the profile of the runtime for `bork build --layout=pgo` (#517): instruments the runtime, trains it, merges the counts, writes the manifest,
# and checks that rustc takes the result without a warning. Rebuild `bork` afterwards; build.rs then compiles the archive.
#
#   tools/pgo_runtime.sh [BORK] [OUT_DIR]       (default: target/release/bork, crates/bork_runtime/pgo)
#
# LLVM_PROFDATA: an llvm-profdata of the same LLVM major version as that of rustc. Default: the one of `rustup component add llvm-tools`.
# Training again gives other counts (the hash maps of the runtime are seeded at random), so also another archive. The same profile gives the same archive.
set -euo pipefail
export LC_ALL=C
SCRIPT_VERSION=2
root=$(cd "$(dirname "$0")/.." && pwd)
# Paths of the caller are relative to where the caller is, the defaults to the repository.
bork=$(realpath -m "${1:-$root/target/release/bork}")
out=$(realpath -m "${2:-$root/crates/bork_runtime/pgo}")
cd "$root"
start=$SECONDS
constant() { sed -n "s/^pub const $1: &str = \"\(.*\)\";\$/\1/p" build/profile.rs; } # the same arguments as build.rs
args=$(constant RUSTC_ARGS)
flags=$(constant PGO_FLAGS)
[[ -x "$bork" && -n "$args" && -n "$flags" ]] || { echo "need the compiler ($bork), and RUSTC_ARGS and PGO_FLAGS in build/profile.rs" >&2; exit 2; }

version=$(rustc -vV)
field() { sed -n "s/^$1: //p" <<< "$version"; }
llvm=$(field 'LLVM version')
libdir=$(rustc --print target-libdir)
profdata=${LLVM_PROFDATA:-$libdir/../bin/llvm-profdata}
[[ -x "$profdata" ]] || { echo "no llvm-profdata at $profdata: rustup component add llvm-tools, or set LLVM_PROFDATA" >&2; exit 2; }
tool=$("$profdata" --version | sed -n 's/.*LLVM version \([^ ]*\).*/\1/p')
[[ "${tool%%.*}" == "${llvm%%.*}" ]] || { echo "llvm-profdata is of LLVM $tool, rustc of LLVM $llvm: the formats differ" >&2; exit 2; }
profiler=$(ls "$libdir"/libprofiler_builtins-*.rlib)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/gen" "$work/bin" "$work/raw" "$work/use"
runtime() { # output, arguments: as build.rs, with the given optimisation arguments
    local output=$1; shift
    # shellcheck disable=SC2086
    rustc $args "$@" -o "$output" crates/bork_runtime/src/lib.rs
}
# shellcheck disable=SC2086
runtime "$work/gen/libbork_runtime.a" $flags -C profile-generate="$work/raw"

# A static library does not carry the profiler runtime, so the link of the training programs adds it.
clang=$(command -v clang)
printf '#!/bin/sh\nexec "%s" "$@" -Wl,-u,__llvm_profile_runtime "%s"\n' "$clang" "$profiler" > "$work/bin/clang"
chmod +x "$work/bin/clang"

# Programs that do not take part in the evaluation. adaptive_mixed_*: `tracing` is quadratic in N.
training="adaptive_cycles:REP=5 adaptive_mixed_1:N=3000 adaptive_mixed_50:N=3000 adaptive_mixed_100:N=3000 weak_observation_heavy:REP=200000 many_small_cycles:"
policies="off rc rc-hybrid tracing"
for entry in $training; do
    name=${entry%%:*} scale=${entry#*:}
    case $scale in
        REP=*) edit="s/@REP@/${scale#REP=}/g" ;;
        N=*) edit="s/val n = 100000/val n = ${scale#N=}/" ;;
        *) edit="" ;;
    esac
    sed "$edit" "tools/bench_adaptive/$name.bork.in" > "$work/$name.bork"
    if [[ $scale == N=* ]]; then grep -q "val n = ${scale#N=}$" "$work/$name.bork"; fi
    PATH="$work/bin:$PATH" BORK_RUNTIME_LIB="$work/gen/libbork_runtime.a" "$bork" build --layout=none -o "$work/$name" "$work/$name.bork"
    for policy in $policies; do
        LLVM_PROFILE_FILE="$work/raw/$name-$policy.profraw" BORK_ADAPTIVE_GC=$policy "$work/$name" > /dev/null
        [[ -s "$work/raw/$name-$policy.profraw" ]] || { echo "$name under $policy wrote no profile" >&2; exit 1; }
    done
done

# Every run gets the same total of counts, so that a long one does not dominate: whole weights, at most 100.
mkdir "$work/new"
python3 - "$profdata" "$work/raw" "$work/new/runtime.profdata" << 'PY'
import pathlib, re, subprocess, sys
tool, raw, out = sys.argv[1:]
total = {}
for file in sorted(pathlib.Path(raw).glob('*.profraw')):
    text = subprocess.run([tool, 'show', '--all-functions', '--counts', file], check=True, capture_output=True, text=True).stdout
    total[file] = sum(int(n) for part in re.findall(r'(?:Function count: |Block counts: \[)([\d, ]*)', text) for n in part.replace(',', ' ').split())
assert all(total.values()), 'a run without counts'
top = max(total.values())
weights = {file: max(1, min(100, round(top / count))) for file, count in total.items()}
subprocess.run([tool, 'merge', '-o', out, *(f'--weighted-input={weight},{file}' for file, weight in weights.items())], check=True)
text = subprocess.run([tool, 'show', '--all-functions', '--counts', out], check=True, capture_output=True, text=True).stdout
counts = [[int(n) for n in c.split(',')] for c in re.findall(r'Block counts: \[([\d, ]+)\]', text)]
assert counts, 'no functions in the profile'
print(f'{len(weights)} runs; {len(counts)} functions in the profile, {sum(not any(c) for c in counts)} of them never ran in training')
PY

inputs=$(python3 - "$work/inputs.d" "$args" << 'PY'
import hashlib, subprocess, sys
root = 'crates/bork_runtime/src/lib.rs'  # the same rule as inputs_hash in build.rs
subprocess.run(['rustc', *sys.argv[2].split(), f'--emit=dep-info={sys.argv[1]}', root], check=True)
files = sorted(line[:-1] for line in open(sys.argv[1]).read().splitlines() if line.endswith(':'))
digest = hashlib.sha3_256()
for file in files:
    digest.update(f'{file}\n'.encode() + open(file, 'rb').read())
print(digest.hexdigest())
PY
)
dirty=$(git status --porcelain -- crates/bork_runtime/src tools/bench_adaptive | head -1)
cat > "$work/new/manifest.txt" << MANIFEST
# Written by tools/pgo_runtime.sh. build.rs uses the profile only if format, profile, rustc, llvm, target, flags and inputs are those of the build.
format = 2
profile_sha3_256 = $(python3 -c 'import hashlib,sys; print(hashlib.sha3_256(open(sys.argv[1],"rb").read()).hexdigest())' "$work/new/runtime.profdata")
inputs_sha3_256 = $inputs
rustc = $(paste -sd';' <<< "$version" | sed 's/;/; /g')
llvm = $llvm
target = $(field host)
flags = $args $flags
# From here on for the reader only. CPU, features and LTO are those that rustc uses when \`flags\` does not name them.
target_cpu = $(rustc --print cfg | sed -n 's/^target_arch="\(.*\)"/\1/p') (default)
target_features = $(rustc --print cfg | sed -n 's/^target_feature="\(.*\)"/\1/p' | paste -sd,)
lto = none
source_commit = $(git rev-parse HEAD)${dirty:+ with changes}
script_version = $SCRIPT_VERSION
llvm_profdata = $tool
bork_sha256 = $(sha256sum < "$bork" | cut -d' ' -f1)
training = $training
policies = $policies
weighting = equal total of counts per run, whole weights up to 100
MANIFEST

# shellcheck disable=SC2086
runtime "$work/use/libbork_runtime.a" $flags -C profile-use="$work/new/runtime.profdata" 2> "$work/use/log" || { cat "$work/use/log" >&2; exit 1; }
[[ ! -s "$work/use/log" ]] || { echo "rustc has complaints about the profile:" >&2; cat "$work/use/log" >&2; exit 1; }

# Nothing in OUT_DIR has changed up to here, so a failed run leaves the old profile as it was. Each file is replaced in one step; if only the first
# one is, its hash does not match the manifest and build.rs refuses the pair.
mkdir -p "$out"
trap 'rm -rf "$work" "$out"/.new.*' EXIT
for file in runtime.profdata manifest.txt; do cp "$work/new/$file" "$out/.new.$file"; done
for file in runtime.profdata manifest.txt; do mv "$out/.new.$file" "$out/$file"; done
echo "$out: profile $(stat -c %s "$out/runtime.profdata") bytes, archive $(stat -c %s "$work/use/libbork_runtime.a") bytes, $((SECONDS - start)) s. Now rebuild bork."
