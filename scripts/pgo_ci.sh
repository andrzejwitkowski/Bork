#!/usr/bin/env bash
# Decides whether CI runs the PGO qualification job (tests/pgo_qualification.rs).
#
#   scripts/pgo_ci.sh BORK CHANGED_FILES       CHANGED_FILES: a file with the paths this change touches, one per line
#
# Writes qualify=true|false to $GITHUB_OUTPUT. It is false only if the profile is STALE and the change is not about PGO: then the job shows as skipped,
# with a warning, and not as passed. Any other state goes to the job, which fails if `pgo` is not really applied.
set -euo pipefail
bork=$1 changed=$2
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
printf 'fun main() {}\n' > "$work/main.bork"
message=$("$bork" build --layout=pgo -o "$work/main" "$work/main.bork" 2>&1)
echo "bork build --layout=pgo: ${message:-applied}"
# Everything between the command line and the linked program that `pgo` or `align,pgo` goes through, and the tests of it.
mechanism='^(build\.rs|build/.*|crates/bork_runtime/pgo/.*|tools/pgo_runtime\.sh|scripts/pgo_ci\.sh|src/main\.rs|src/codegen/(mod|link|llvm/mod)\.rs|src/codegen/layout/.*|tests/(layout|pgo_.*)\.rs|\.github/workflows/ci\.yml)$'
qualify=true
if [[ $message == *"pgo (profile STALE: "* ]] && ! grep -qE "$mechanism" "$changed"; then
    qualify=false
    text="The runtime changed since its PGO profile was made. pgo is off in this build and was NOT tested. Run tools/pgo_runtime.sh before PGO is qualified or used in a campaign."
    echo "::warning title=PGO NOT VALIDATED::$text"
    [[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || printf '## PGO NOT VALIDATED\n\n%s\n' "$text" >> "$GITHUB_STEP_SUMMARY"
fi
echo "qualify=$qualify" >> "$GITHUB_OUTPUT"
