#!/usr/bin/env bash
# Run the whole validation suite and print one table.
#
#   scripts/validate/all.sh                 # everything
#   scripts/validate/all.sh posture tls     # named suites only
#   scripts/validate/all.sh cluster         # opt-in: needs Docker, takes several minutes
#   scripts/validate/all.sh provisioning-linux   # opt-in: a DEB install under systemd in Docker
#   OLD_DIR=… NEW_DIR=… scripts/validate/all.sh package-upgrade   # opt-in: over an earlier release
#
# Requires a built binary (cargo build --release, or set CAMEODB_BIN).

set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$SCRIPT_DIR/lib.sh"

ALL_SUITES=(deps unit posture auth provisioning tls remote-sources artifact)
# Run only when named: they need more than a binary.
OPT_IN_SUITES=(cluster provisioning-linux package-upgrade)
SUITES=("${@:-}")
[ -z "${SUITES[0]:-}" ] && SUITES=("${ALL_SUITES[@]}")

declare -a RESULTS
started="$(date '+%Y-%m-%d %H:%M:%S')"
overall=0

# Before anything runs, not per-suite: every suite would pass against a fault-injection build
# and the run would be recorded as a validation of the product. `deps` needs no binary, so a
# missing one is left to the suites that do need it to report.
if _bin="$(cameodb_bin)"; then
    refuse_fault_injection_binary "$_bin" || exit 2
fi

for suite in "${SUITES[@]}"; do
    script="$SCRIPT_DIR/$suite.sh"
    if [ ! -x "$script" ]; then
        printf 'Unknown suite: %s (available: %s; opt-in: %s)\n' \
            "$suite" "${ALL_SUITES[*]}" "${OPT_IN_SUITES[*]}" >&2
        exit 2
    fi
    printf '\n%s########## %s ##########%s\n' "$_c_bold" "$suite" "$_c_off"
    if "$script"; then
        RESULTS+=("PASS $suite")
    else
        RESULTS+=("FAIL $suite")
        overall=1
    fi
done

printf '\n%s================ SUMMARY ================%s\n' "$_c_bold" "$_c_off"
printf 'started: %s\nfinished: %s\nbinary: %s\n\n' \
    "$started" "$(date '+%Y-%m-%d %H:%M:%S')" "$(cameodb_bin || echo '(none)')"
for r in "${RESULTS[@]}"; do
    case "$r" in
        PASS*) printf '  %sPASS%s %s\n' "$_c_green" "$_c_off" "${r#PASS }" ;;
        FAIL*) printf '  %sFAIL%s %s\n' "$_c_red" "$_c_off" "${r#FAIL }" ;;
    esac
done

if [ "$overall" -ne 0 ]; then
    printf '\n%sValidation failed.%s Record the failures in RELEASE-CHECKLIST.md.\n' "$_c_red" "$_c_off"
else
    printf '\n%sValidation passed.%s Paste this summary into RELEASE-CHECKLIST.md for the release.\n' "$_c_green" "$_c_off"
fi
exit "$overall"
