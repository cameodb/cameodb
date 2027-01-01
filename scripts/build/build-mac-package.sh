#!/usr/bin/env bash
# Package the macOS binary for Homebrew: the archive the formula downloads, and the formula.
#
#   scripts/build/build-mac-package.sh                 # from target/release/cameodb, to install here
#   scripts/build/build-mac-package.sh --release       # from and into dist/<version>/, as build.sh does
#
# Writes, under target/homebrew/ or, with --release, dist/<version>/:
#   mac/cameodb-<version>-arm64.tar.gz    the program, its config, the licences
#   homebrew/cameodb.rb                   the formula, naming that archive and its SHA-256
#
# Without --release the formula points at the archive on this disk, so it installs before anything
# is published:
#
#   brew tap-new --no-git cameodb/local
#   cp target/homebrew/homebrew/cameodb.rb "$(brew --repository cameodb/local)/Formula/"
#   brew install cameodb/local/cameodb && brew services start cameodb
#
# It packages the binary that is there and does not build one: `cargo build --release` first.

set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/../release/lib.sh"

RELEASE=0
while [ $# -gt 0 ]; do
    case "$1" in
        --release) RELEASE=1; shift ;;
        -h|--help) usage "${BASH_SOURCE[0]}" ;;
        *) die "unknown argument '$1' (see --help)" ;;
    esac
done

[ "$(uname -s)" = "Darwin" ] || die "this runs the binary it packages, so it needs a Mac"

NAME="$(mac_archive_name)"
if [ "$RELEASE" -eq 1 ]; then
    OUT="$DIST" BINARY="$DIST/mac/cameodb" URL="$DOWNLOAD_URL/mac/$NAME"
else
    OUT="$PROJECT_ROOT/target/homebrew" BINARY="$PROJECT_ROOT/target/release/cameodb"
    URL="file://$OUT/mac/$NAME"
fi
SOURCE="$PROJECT_ROOT/crates/server/macos"

[ -f "$BINARY" ] || die "no $BINARY — build it first: cargo build --release"
[ "$(lipo -archs "$BINARY")" = "arm64" ] || die "$BINARY is not an arm64 binary"
# The whole line: a fault-injection build adds to it.
reported="$("$BINARY" --version)"
[ "$reported" = "cameodb $VERSION" ] || die "$BINARY reports '$reported', expected 'cameodb $VERSION'"
"$BINARY" check-config -c "$SOURCE/cameodb.toml" > /dev/null 2>&1 \
    || die "the config does not pass: $BINARY check-config -c $SOURCE/cameodb.toml"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
# One folder at the top, which Homebrew steps into.
ROOT="$WORK/cameodb-$VERSION"
mkdir -p "$ROOT/licenses" "$OUT/mac" "$OUT/homebrew"
install -m 755 "$BINARY" "$ROOT/cameodb"
install -m 644 "$SOURCE/cameodb.toml" "$ROOT/cameodb.toml"
install -m 644 "$PROJECT_ROOT/LICENSE" "$PROJECT_ROOT"/licenses/* "$ROOT/licenses/"

# The same input gives the same archive: the commit's time on every file, and no owner, extended
# attribute or ._ file of this machine's.
find "$WORK" -exec touch -h -t "$(TZ=UTC git -C "$PROJECT_ROOT" log -1 --format=%cd --date=format-local:%Y%m%d%H%M.%S)" {} +
ARCHIVE="$OUT/mac/$NAME"
tar -czf "$ARCHIVE" --no-xattrs --no-mac-metadata --options 'gzip:!timestamp' \
    --uid 0 --gid 0 --uname root --gname wheel -C "$WORK" "cameodb-$VERSION"
ok "${ARCHIVE#"$PROJECT_ROOT"/} ($(du -h "$ARCHIVE" | cut -f1 | tr -d ' '))"

# What arrives is what was put in, its signature with it: macOS kills an arm64 program without one.
mkdir "$WORK/check"
tar -xzf "$ARCHIVE" -C "$WORK/check"
cmp -s "$WORK/check/cameodb-$VERSION/cameodb" "$BINARY" || die "the archive does not hold $BINARY"
codesign --verify "$WORK/check/cameodb-$VERSION/cameodb" || die "the packaged binary's signature does not verify"

# The template's own header comment is about the template.
FORMULA="$OUT/homebrew/cameodb.rb"
{
    printf '# Written by scripts/build/build-mac-package.sh in cameodb/cameodb, which has the template.\n'
    sed -e '/^class /,$!d' \
        -e "s|@URL@|$URL|" \
        -e "s|@VERSION@|$VERSION|" \
        -e "s|@SHA256@|$(shasum -a 256 "$ARCHIVE" | cut -d' ' -f1)|" \
        "$SOURCE/cameodb.rb"
} > "$FORMULA"
! grep -q '@[A-Z0-9]*@' "$FORMULA" || die "$FORMULA has a placeholder left"
ok "${FORMULA#"$PROJECT_ROOT"/}"
