#!/usr/bin/env bash
# Outbound HTTPS validation for the bundled client.
#
# The client's TLS stack is rustls with the ring provider, verifying against the system
# trust store via rustls-platform-verifier — it replaced native-tls/vendored OpenSSL. The
# reason to keep checking this by hand is that trust-store behaviour differs per target:
# macOS uses the Keychain, Linux reads /etc/ssl/certs, and a musl container has neither
# unless ca-certificates is installed. Run this on every target you ship.
#
# Behind a TLS-inspecting proxy (corporate CA), the CA has to be in the OS trust store —
# the same requirement native-tls had. Override the URLs to point at an internal host if
# the defaults are unreachable from your network.

set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$SCRIPT_DIR/lib.sh"

BIN="$(require_bin)"
WORK="$(mktemp -d)"
trap 'discard_work "$WORK"' EXIT

# Public sources this project actually loads from; override for an offline network.
SOURCES=(
    "${REMOTE_SOURCE_1:-https://dl.cameodb.com/cameodb.spdx.json}"
    "${REMOTE_SOURCE_2:-https://raw.githubusercontent.com/rust-lang/rust/master/README.md}"
)

section "tools"
# The network check below uses curl, and the trust store this suite exists to test is the OS CA
# bundle. A builder image can lack both, and without curl the check read as "no network" and
# skipped every test while the run still passed. Inside a container, as root, install what is
# missing; anywhere else, never install packages — a missing curl fails the suite instead.
in_container() { [ -f /.dockerenv ] || [ -f /run/.containerenv ]; }
missing=()
command -v curl > /dev/null 2>&1 || missing+=(curl)
if [ "$(uname -s)" = "Linux" ] && [ ! -s /etc/ssl/certs/ca-certificates.crt ]; then
    missing+=(ca-certificates)
fi
if [ "${#missing[@]}" -gt 0 ] && in_container && [ "$(id -u)" = 0 ]; then
    printf '  installing %s in this container\n' "${missing[*]}"
    if command -v apt-get > /dev/null 2>&1; then
        apt-get update -qq > "$WORK/install.log" 2>&1 \
            && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
                "${missing[@]}" >> "$WORK/install.log" 2>&1
    elif command -v apk > /dev/null 2>&1; then
        apk add --no-cache "${missing[@]}" > "$WORK/install.log" 2>&1
    else
        echo "no apt-get or apk to install with" > "$WORK/install.log"
    fi
fi
if ! command -v curl > /dev/null 2>&1; then
    fail "curl is available" "curl is missing and could not be installed$(in_container && [ "$(id -u)" = 0 ] \
        && printf ' (%s)' "$(tail -1 "$WORK/install.log" 2>/dev/null)" \
        || printf ' — install curl (and ca-certificates on Linux), or run this as root inside the container')"
    summary
    exit $?
fi
pass "curl is available ($(command -v curl))"

section "outbound HTTPS from the bundled client"
if ! curl -s -m 10 -o /dev/null https://dl.cameodb.com 2>/dev/null; then
    skip "no outbound network; skipping remote source checks"
    summary
    exit $?
fi

for url in "${SOURCES[@]}"; do
    # `schema detect` performs a real fetch through the client's reqwest/rustls stack.
    if "$BIN" client schema detect "$url" > "$WORK/out.json" 2> "$WORK/err.txt"; then
        pass "fetched and parsed $url"
    elif grep -qiE 'certificate|tls|handshake|ssl' "$WORK/err.txt"; then
        # A TLS failure is the thing this script exists to catch; a parse failure is not.
        fail "TLS handshake to $url" "$(head -3 "$WORK/err.txt")"
    else
        pass "TLS handshake to $url succeeded (content not parseable as a schema, which is fine)"
    fi
done

section "certificate verification is really on"
# A host with a deliberately bad certificate must fail, and --insecure-source must be the
# only thing that changes that.
BADSSL="${BADSSL_URL:-https://self-signed.badssl.com/}"
# The error quotes the URL, and "badssl" would match "ssl": look for the TLS words only in the
# rest of it. A host that could not be reached says nothing about certificates either way.
tls_error() { awk -v u="$BADSSL" '{ while ((i = index($0, u)) > 0) $0 = substr($0, 1, i - 1) substr($0, i + length(u)); print }' "$1" \
    | grep -qiE 'certificate|tls|handshake|ssl'; }
unreachable() { grep -qiE 'tcp connect error|dns error|connection refused|timed out' "$1" && ! tls_error "$1"; }
if curl -s -m 10 -o /dev/null "$BADSSL" 2>/dev/null; then
    skip "$BADSSL verifies on this network (a TLS-inspecting proxy re-signs it); negative check not meaningful here"
elif "$BIN" client schema detect "$BADSSL" > /dev/null 2> "$WORK/bad.txt"; then
    fail "invalid certificate is rejected by default" "the fetch succeeded"
elif unreachable "$WORK/bad.txt"; then
    skip "$BADSSL could not be reached from here; the certificate checks did not run"
else
    pass "invalid certificate is rejected by default"
    if "$BIN" client schema detect "$BADSSL" --insecure-source > /dev/null 2> "$WORK/bad2.txt"; then
        pass "--insecure-source relaxes verification for sources"
    elif unreachable "$WORK/bad2.txt"; then
        skip "$BADSSL could not be reached for the --insecure-source check"
    elif ! tls_error "$WORK/bad2.txt"; then
        pass "--insecure-source relaxes verification for sources"
    else
        fail "--insecure-source relaxes verification for sources" "$(head -3 "$WORK/bad2.txt")"
    fi
fi

summary
