#!/usr/bin/env bash
# Workspace test suite.
#
# Split out from the rest so `all.sh` can report it as its own line, and so a slow
# integration run can be skipped deliberately rather than by editing a command.

set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$SCRIPT_DIR/lib.sh"

ROOT="$(repo_root)"
cd "$ROOT" || exit 2

section "cargo test --workspace"
# Removed on a pass. On a failure it is kept and named, so the panic message, the node's own
# stderr and every test that ran beside the failure can be read after the run.
tmpdir="${TMPDIR:-/tmp}"
log="$(mktemp "${tmpdir%/}/cameodb-unit.XXXXXX")"
keep_log=0
trap '[ "$keep_log" = 1 ] || rm -f "$log"' EXIT

if cargo test --workspace "$@" > "$log" 2>&1; then
    totals="$(grep -c '^test result: ok' "$log")"
    cases="$(grep -oE '^test result: ok\. [0-9]+' "$log" | awk '{s+=$4} END {print s+0}')"
    pass "$cases test(s) across $totals target(s)"
else
    keep_log=1
    fail "cargo test --workspace" "$(grep -E '^(test result: FAILED|---- |error)' "$log" | head -20)
       full log: $log"
fi

summary
