#!/usr/bin/env bash
# Stage 2 — generate the SPDX and CycloneDX SBOMs that ship with the release.
#
#   scripts/release/sbom.sh
#
# Writes dist/<version>/cameodb.spdx.json and cameodb.cyclonedx.json.
#
# Scope is the workspace's Cargo.lock and nothing else. That is a narrower scan than
# `syft dir:.`, on purpose — the previously published SBOM was a full directory scan, which
# produced a 30MB document whose SPDX `name` was the literal string
# "/Users/gc/code/cameodb", whose 882 "packages" included ten copies of actions/setup-node
# and actions/checkout picked up from workflow files under the tree, and which listed 147k
# individual files. None of that describes the shipped binary. A consumer scanning it for
# CVEs would be matching against the maintainer's laptop.
#
# Two flags do the narrowing, and they are not interchangeable:
#   --override-default-catalogers rust-cargo-lock-cataloger   name a cataloger (--select-catalogers
#                                                             only accepts tags, not names)
#   --select-catalogers -file                                 drop the file cataloger, which syft
#                                                             re-adds by default and which is the
#                                                             entire 30MB
#
# `--exclude './tools/**'` keeps the lock files of the offline dev tools out. `tools/hr-lexicon/
# fstbuild` has its own Cargo.lock, which the cargo cataloger finds under the tree: five packages
# (the tool itself, tantivy-fst, byteorder, regex-syntax, utf8-ranges) that no shipped binary
# contains, and a second file entry that tripped the per-file warning below.
#
# --source-name/--source-version replace the scan path in the document header, so no local
# filesystem layout reaches a published file.

set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

case "${1:-}" in
    "")        ;;
    -h|--help) usage "${BASH_SOURCE[0]}" ;;
    *)         reject_unknown_arg "$1" ;;
esac

cd "$PROJECT_ROOT"

require_tool syft "brew install syft"
require_tool jq

mkdir -p "$DIST"

SPDX="$DIST/cameodb.spdx.json"
CDX="$DIST/cameodb.cyclonedx.json"

section "SBOM $VERSION"
info "syft $(syft version 2>/dev/null | grep -i '^Version:' | awk '{print $2}')"

syft_scan() {
    syft dir:"$PROJECT_ROOT" \
        --override-default-catalogers rust-cargo-lock-cataloger \
        --select-catalogers -file \
        --exclude './tools/**' \
        --source-name cameodb \
        --source-version "$VERSION" \
        -o "$1=$2" 2> >(grep -v 'no file catalogers selected' >&2 || true)
}

step "SPDX"
syft_scan spdx-json "$SPDX"
step "CycloneDX"
syft_scan cyclonedx-json "$CDX"

# A crate taken from a git repository rather than crates.io (kameo, until it releases libp2p 0.57)
# is named by the scan as the crates.io release of the same version — a different crate. Name
# the commit instead: a vcs_url qualifier on its purl in both documents, and the commit as its
# SPDX download location. `git+URL?rev=X#SHA` in Cargo.lock becomes `git+URL@SHA`.
git_crates="$(awk '/^name = /{n=$3} /^version = /{v=$3} /^source = "git\+/{s=$3; gsub(/"/,"",n); gsub(/"/,"",v); gsub(/"/,"",s); print n, v, s}' Cargo.lock)"
if [ -n "$git_crates" ]; then
    step "git-sourced crates named by commit"
    while read -r name version source; do
        url="${source%%\?*}"; url="${url%%#*}"; sha="${source##*#}"
        vcs="$url@$sha"
        # The purl qualifier is percent-encoded: `+` as %2B and `@` as %40.
        qualifier="vcs_url=$(printf '%s' "$vcs" | sed 's/+/%2B/g; s/@/%40/g')"
        old="pkg:cargo/$name@$version"
        new="$old?$qualifier"
        jq --arg n "$name" --arg v "$version" --arg old "$old" --arg new "$new" --arg loc "$vcs" '
            .packages |= map(if .name == $n and .versionInfo == $v then
                .downloadLocation = $loc
                | .externalRefs |= map(if .referenceLocator == $old then .referenceLocator = $new else . end)
            else . end)' "$SPDX" > "$SPDX.tmp" && mv "$SPDX.tmp" "$SPDX"
        jq --arg n "$name" --arg v "$version" --arg old "$old" --arg new "$new" '
            .components |= map(if .name == $n and .version == $v and .purl == $old then
                .purl = $new | ."bom-ref" |= (if . == $old then $new else . end)
            else . end)' "$CDX" > "$CDX.tmp" && mv "$CDX.tmp" "$CDX"
        [ "$(jq --arg n "$name" --arg loc "$vcs" '[.packages[] | select(.name == $n and .downloadLocation == $loc)] | length' "$SPDX")" -ge 1 ] \
            || die "SPDX does not name $name by its commit $sha"
        [ "$(jq --arg new "$new" '[.components[] | select(.purl == $new)] | length' "$CDX")" -ge 1 ] \
            || die "CycloneDX does not name $name by its commit $sha"
        ok "$name $version from $vcs"
    done <<< "$git_crates"
fi

# The scan is cheap to get wrong and expensive to notice: a cataloger name change or a stray
# default would silently reintroduce the directory scan. So assert the properties that made
# the old document wrong, rather than trusting the flags held.
spdx_pkgs="$(jq '.packages | length' "$SPDX")"
cdx_comps="$(jq '.components | length' "$CDX")"
lock_deps="$(grep -c '^name = ' Cargo.lock)"

[ "$spdx_pkgs" -ge $((lock_deps / 2)) ] \
    || die "SPDX lists $spdx_pkgs packages against $lock_deps in Cargo.lock — the cataloger selection is wrong"
ok "SPDX $spdx_pkgs packages, CycloneDX $cdx_comps components (Cargo.lock: $lock_deps)"

[ "$(jq -r '.name' "$SPDX")" = "cameodb" ] \
    || die "SPDX name is '$(jq -r '.name' "$SPDX")', expected 'cameodb' — a scan path leaked into the document"
ok "no scan path in the document header"

for f in "$SPDX" "$CDX"; do
    if grep -q "$HOME" "$f"; then
        die "$(basename "$f") contains an absolute path under $HOME"
    fi
    ok "$(basename "$f")  $(du -h "$f" | cut -f1)  no local paths"
done

[ "$(jq '(.files // []) | length' "$SPDX")" -le 1 ] \
    || warn "SPDX carries per-file entries — the file cataloger came back, expect a large document"
