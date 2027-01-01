#!/usr/bin/env bash
# Stage 1 — build every artifact this machine can build, and stage it under dist/<version>/.
#
#   scripts/release/build.sh [--allow-unhardened] [--allow-unverified-windows]
#
# What gets built here:
#   mac/cameodb                     native host build (Apple Silicon)
#   mac/cameodb-<v>-arm64.tar.gz    the same binary with its config, for Homebrew
#   homebrew/cameodb.rb             the formula that installs that archive
#   linux/cameodb                   static musl, via scripts/build/build-musl.sh
#   linux/cameodb_<v>_<arch>.deb    packaged from the binary above — not rebuilt
#   linux/cameodb-<v>-1.<arch>.rpm  packaged from the binary above — not rebuilt
#
# Windows is not built here. Build it on the Windows machine and drop the .exe into
# dist/<version>/windows/ before running the sign stage; see scripts/release/README.md. The
# record that machine's scripts\build\windows-release.ps1 leaves in dist/<version>/windows-verify/
# is checked against the staged files: every stage passed, on a clean tree, at a commit that is
# this release's code, for the very cameodb.exe and .msi staged here.
#
# The DEB and RPM deliberately wrap the *same* binary that ships standalone, via
# `--no-build`. build-packages.sh rebuilds in Docker, which is the same `release` profile and
# the same target/<triple>/release/ directory, but a second compile: use it for a quick package
# for a server, not for a release, where the binary inside the packages must be the very one
# that ships standalone.

set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

ALLOW_UNHARDENED=0
ALLOW_UNVERIFIED_WINDOWS=0
while [ $# -gt 0 ]; do
    case "$1" in
        --allow-unhardened) ALLOW_UNHARDENED=1; shift ;;
        --allow-unverified-windows) ALLOW_UNVERIFIED_WINDOWS=1; shift ;;
        -h|--help) usage "${BASH_SOURCE[0]}" ;;
        *) reject_unknown_arg "$1" ;;
    esac
done

cd "$PROJECT_ROOT"

require_tool cargo
require_tool cargo-deb "cargo install cargo-deb"
require_tool cargo-generate-rpm "cargo install cargo-generate-rpm"

# Checked here rather than in the per-architecture loop below, which runs after the macOS build:
# a release build that cannot reach Docker should say so before spending minutes on a binary it
# is going to abandon.
if [ "$ALLOW_UNHARDENED" -eq 0 ]; then
    [ "${BUILD_WITH:-auto}" = "zig" ] && die "BUILD_WITH=zig cannot produce a static-pie binary; unset it to use the container path, or pass --allow-unhardened for a test run"
    docker info > /dev/null 2>&1 || die "Docker is not running — the container path is required for a release build (or pass --allow-unhardened)"
fi

section "release $VERSION"
info "staging into $DIST"

# A release must come out of a tree whose state is recorded. Anything else is unreproducible
# by the time someone asks which commit a published binary came from.
if [ -n "$(git status --porcelain)" ]; then
    warn "working tree is dirty — the commit recorded in MANIFEST.txt will not describe these artifacts exactly"
    git status --short | sed 's/^/       /'
fi
info "commit $(git rev-parse --short HEAD)"

mkdir -p "$DIST/mac" "$DIST/linux" "$DIST/windows"

# The commit and tree state these artifacts were built from, and when the build started, for
# MANIFEST.txt. Publish runs later, by which time the release record has usually been edited;
# asking git or the clock then would describe that tree and that moment, not this build.
{
    printf '%s%s\n' "$(git rev-parse HEAD)" \
        "$([ -n "$(git status --porcelain)" ] && printf ' (dirty at build time)')"
    date -u '+%Y-%m-%dT%H:%M:%SZ'
} > "$DIST/.build-commit"

# ---------------------------------------------------------------- macOS (host native)

section "macOS"
step "cargo build --release"
cargo build --release

MAC_BIN="target/release/cameodb"
[ -f "$MAC_BIN" ] || die "expected $MAC_BIN"

# arm64-only is a deliberate choice (see scripts/release/README.md), so assert it rather than
# publishing whatever the host happened to produce. A published Mach-O of the wrong
# architecture fails at exec time with "bad CPU type", which no checksum or signature catches.
mac_arch="$(lipo -archs "$MAC_BIN" 2>/dev/null || echo unknown)"
[ "$mac_arch" = "arm64" ] || die "mac binary is '$mac_arch', expected arm64 — downloads/mac/ is published as Apple Silicon only"
ok "arm64 Mach-O"
assert_pinned_compiler "$MAC_BIN" "the mac binary"

mac_reported="$("$MAC_BIN" --version | head -1)" || die "mac binary does not run"

# `cargo build --release` above rebuilds without the feature, so this should be unreachable —
# it is here for the edit that changes how this binary gets built. `--version` appends
# `+fault-injection` to a build carrying the panic-test seams, which include an unauthenticated
# /__fault/panic route: not something to sign, and not something to publish.
case "$mac_reported" in
    *+fault-injection*)
        die "$MAC_BIN reports '$mac_reported' — a fault-injection build is not publishable.
     Rebuild with \`cargo build --release\` (the panic smoke test stages its own binary
     under target/panic-smoke/ and should never have written this one)" ;;
esac
ok "runs: $mac_reported"

cp "$MAC_BIN" "$DIST/mac/cameodb"
scripts/build/build-mac-package.sh --release

# ---------------------------------------------------------------- Linux (static musl)

for arch in $LINUX_ARCHS; do
    triple="$(triple_for "$arch")"
    bin_name="$(linux_bin_name "$arch")"

    section "Linux $arch"

    # build-musl.sh runs scripts/validate/artifact.sh at the end and exits non-zero on a
    # failed hardening check. The zigbuild path always fails the PIE check — zig's linker
    # refuses -static-pie and rustc silently downgrades to -static — so a release build has
    # to go through Docker. --allow-unhardened is for rehearsing the pipeline, not shipping.
    if [ "$ALLOW_UNHARDENED" -eq 1 ]; then
        warn "hardening failures tolerated (--allow-unhardened) — do not publish this build"
        # Leave a marker in the staging tree. Otherwise the later stages cannot tell a
        # rehearsal build from a real one: a non-PIE binary signs and hashes exactly as
        # cleanly as a hardened one, and the difference is invisible in the published tree.
        printf 'Staged with --allow-unhardened on %s.\nAt least one scripts/validate/artifact.sh check failed. Not publishable.\n' \
            "$(date -u '+%Y-%m-%dT%H:%M:%SZ')" > "$DIST/.unhardened"
        step "scripts/build/build-musl.sh release $arch"
        scripts/build/build-musl.sh release "$arch" || warn "artifact validation reported failures"
    else
        # BUILD_WITH and Docker were checked before the macOS build.
        step "scripts/build/build-musl.sh release $arch"
        scripts/build/build-musl.sh release "$arch"
    fi

    linux_bin="target/$triple/release/cameodb"
    [ -f "$linux_bin" ] || die "expected $linux_bin"
    # Also checked by artifact.sh inside build-musl.sh, but --allow-unhardened tolerates its
    # failures, and a rehearsal built by the wrong compiler rehearses nothing.
    assert_pinned_compiler "$linux_bin" "the $arch Linux binary"
    cp "$linux_bin" "$DIST/linux/$bin_name"
    ok "$bin_name  $(du -h "$linux_bin" | cut -f1)"

    # ---- packages, from that exact binary

    deb_name="cameodb_${VERSION}_$(deb_arch_for "$arch").deb"
    rpm_name="cameodb-${VERSION}-1.$(rpm_arch_for "$arch").rpm"

    # --no-strip because macOS strip cannot process a Linux ELF; the release profile already
    # sets strip = true, so the binary arrives stripped and cargo-deb's warning is cosmetic.
    step "cargo deb → $deb_name"
    cargo deb --no-build --no-strip -p server \
        --target "$triple" --profile release \
        --output "$DIST/linux/$deb_name" > /dev/null
    ok "$deb_name  $(du -h "$DIST/linux/$deb_name" | cut -f1)"

    # --auto-req disabled: the binary is fully static, so there are no shared-library
    # requirements to discover, and letting rpm guess adds dependencies that do not exist.
    step "cargo generate-rpm → $rpm_name"
    cargo generate-rpm -p crates/server \
        --target "$triple" --profile release --auto-req disabled \
        -o "$DIST/linux/$rpm_name" > /dev/null
    ok "$rpm_name  $(du -h "$DIST/linux/$rpm_name" | cut -f1)"
done

# ---------------------------------------------------------------- Windows (elsewhere)

section "Windows"
WIN_EXE="$DIST/windows/cameodb.exe"
if [ -f "$WIN_EXE" ]; then
    # Checking only for existence would let a truncated scp, a stray shortcut, or an .exe from
    # the wrong target reach the sign stage — and a signature over a broken file verifies
    # perfectly, so nothing downstream would catch it. This host cannot execute a PE binary, so
    # inspect the header instead.
    win_desc="$(file -b "$WIN_EXE")"
    case "$win_desc" in
        *"PE32+"*"x86-64"*) ok "PE32+ x86-64 executable  $(du -h "$WIN_EXE" | cut -f1)" ;;
        *"PE32"*)           die "windows/cameodb.exe is 32-bit ($win_desc) — expected an x86_64 build" ;;
        *)                  die "windows/cameodb.exe is not a Windows executable: $win_desc" ;;
    esac
    # The one binary built on another machine, by whatever that machine's rustup resolved —
    # rust-toolchain.toml pins it there too, and this is where a stale toolchain would show.
    assert_pinned_compiler "$WIN_EXE" "windows/cameodb.exe"

    # Shipping a stale .exe is the mistake a two-machine release invites, and nothing on this
    # host can catch it: the binary cannot be executed here, and the version is not recoverable
    # from the file — `CARGO_PKG_VERSION` does not survive as a greppable ASCII string in any of
    # our binaries, Windows or otherwise. So the check has to happen where the binary runs.
    # Optional sidecar, produced on the Windows machine:
    #     cameodb.exe --version > cameodb.exe.version
    if [ -f "$WIN_EXE.version" ]; then
        # Strip NULs and CR, not just CR: PowerShell 5.1 — the default on most Windows installs —
        # writes `>` redirections as UTF-16LE with a BOM, so every character arrives followed by a
        # NUL and a plain match for the version would reject a perfectly good binary. PowerShell 7
        # defaults to UTF-8. Tolerating both beats depending on which one is installed.
        # LC_ALL=C so tr works on bytes: in a UTF-8 locale it rejects UTF-16 input outright with
        # "Illegal byte sequence" rather than stripping the NULs.
        win_reported="$(LC_ALL=C tr -d '\r\000\357\273\277\377\376' < "$WIN_EXE.version" | head -1)"
        case "$win_reported" in
            # Ordered before the version match, which this would otherwise satisfy: a
            # fault-injection build reports `cameodb <version> +fault-injection`, so it carries
            # the right version and would have been accepted, signed and published. This is the
            # only artifact arriving pre-built from another machine, and therefore the only one
            # a stray `cargo test` on that machine could have left in target\release\ — the mac
            # and linux binaries are built by this script with the feature off.
            *+fault-injection*)
                die "windows/cameodb.exe reports '$win_reported' — a fault-injection build is
     not publishable: it carries panic seams a shipped binary does not, including an
     unauthenticated /__fault/panic route. Rebuild it on the Windows machine with
     \`cargo build --release\` and copy it over again, sidecar included" ;;
            *"$VERSION"*) ok "reports '$win_reported' (recorded on the Windows machine)" ;;
            *)            die "windows/cameodb.exe reports '$win_reported', but this release is $VERSION" ;;
        esac
    else
        warn "version of windows/cameodb.exe is unverified — nothing on macOS can determine it"
        info "to check it, run this on the Windows machine and copy the file over:"
        info "  cameodb.exe --version > cameodb.exe.version"
    fi

    # The installer, from scripts/build/build-msi.ps1. Optional, but when present it has to be
    # this release's, and it has to carry the very cameodb.exe published beside it: the MSI is
    # built on the Windows machine from whatever binary was there, and nothing else here can
    # look inside it. Its sidecar records what went in.
    WIN_MSI="$DIST/windows/cameodb-$VERSION-x64.msi"
    for msi in "$DIST"/windows/*.msi; do
        [ -f "$msi" ] || continue
        [ "$msi" = "$WIN_MSI" ] || die "windows/$(basename "$msi") is not this release's installer, cameodb-$VERSION-x64.msi"
    done
    if [ -f "$WIN_MSI" ]; then
        case "$(file -b "$WIN_MSI")" in
            *"MSI Installer"*) ok "$(basename "$WIN_MSI")  $(du -h "$WIN_MSI" | cut -f1)" ;;
            *)                 die "windows/$(basename "$WIN_MSI") is not a Windows Installer package: $(file -b "$WIN_MSI")" ;;
        esac
        [ -f "$WIN_MSI.version" ] || die "no $(basename "$WIN_MSI").version beside the installer: build it with
     scripts/build/build-msi.ps1, which records what it packaged, and copy the sidecar too"
        msi_record="$(LC_ALL=C tr -d '\r\000\357\273\277\377\376' < "$WIN_MSI.version")"
        msi_version="$(printf '%s\n' "$msi_record" | sed -n 1p)"
        msi_exe_hash="$(printf '%s\n' "$msi_record" | sed -n 's/^cameodb\.exe sha256 //p')"
        [ "$msi_version" = "cameodb $VERSION" ] \
            || die "$(basename "$WIN_MSI") records '$msi_version', but this release is $VERSION"
        exe_hash="$(shasum -a 256 "$WIN_EXE" | cut -d' ' -f1)"
        [ "$msi_exe_hash" = "$exe_hash" ] \
            || die "$(basename "$WIN_MSI") packages a cameodb.exe with SHA-256 ${msi_exe_hash:-(none recorded)},
     not the windows/cameodb.exe staged beside it ($exe_hash). Copy both from the same
     build-msi.ps1 run"
        ok "packages the staged cameodb.exe"
    else
        warn "no windows/cameodb-$VERSION-x64.msi: Windows ships as the bare .exe only"
        info "build it on the Windows machine with scripts/build/build-msi.ps1"
    fi
    # What the Windows machine says it did, from scripts\build\windows-release.ps1. Everything
    # below ties that record to the files staged here: the hashes say it is about these very
    # artifacts, the commit says which code they were built from.
    WIN_RECORD="$DIST/windows-verify/verify.json"
    if [ -f "$WIN_RECORD" ]; then
        rec() { jq -r "$1" < <(LC_ALL=C tr -d '\357\273\277' < "$WIN_RECORD"); }
        [ "$(rec .version)" = "$VERSION" ] \
            || die "windows-verify/verify.json is for '$(rec .version)', but this release is $VERSION"
        [ "$(rec .dirty)" = "false" ] \
            || die "windows-verify/verify.json says the Windows tree had uncommitted changes; build the release commit from a clean checkout and run windows-release.ps1 again"
        for stage in preflight build validate msi; do
            [ "$(rec ".stages.$stage")" = "PASS" ] \
                || die "windows-verify/verify.json: stage '$stage' is '$(rec ".stages.$stage")', not PASS; fix it and run windows-release.ps1 again"
        done
        [ "$(rec .stages.test)" = "PASS" ] \
            || warn "windows-verify/verify.json: the test stage is '$(rec .stages.test)' — cargo test --workspace was not run to a pass on Windows"
        [ "$(rec .exe_sha256)" = "$(shasum -a 256 "$WIN_EXE" | cut -d' ' -f1)" ] \
            || die "windows-verify/verify.json was made for a different cameodb.exe than the one staged here; copy windows/ and windows-verify/ from the same run"
        if [ -f "$WIN_MSI" ]; then
            [ "$(rec .msi_sha256)" = "$(shasum -a 256 "$WIN_MSI" | cut -d' ' -f1)" ] \
                || die "windows-verify/verify.json was made for a different installer than the one staged here; copy windows/ and windows-verify/ from the same run"
        else
            die "windows-verify/verify.json records an installer, but no cameodb-$VERSION-x64.msi is staged"
        fi
        win_commit="$(rec .commit)"
        git cat-file -e "$win_commit^{commit}" 2>/dev/null \
            || die "windows-verify/verify.json names commit $win_commit, which this repository does not have; fetch it"
        if [ "$win_commit" = "$(git rev-parse HEAD)" ]; then
            ok "Windows verified at this commit, on $(rec .host), $(rec .finished_utc)"
        else
            # A later commit that only touches docs or the release record does not change what
            # was built; one that touches the code, the lockfile or the toolchain does.
            changed="$(git diff --name-only "$win_commit" HEAD -- crates Cargo.toml Cargo.lock rust-toolchain.toml)"
            [ -z "$changed" ] \
                || die "Windows was built at ${win_commit:0:12}, and the code has changed since:
$(printf '%s\n' "$changed" | sed 's/^/       /')
     Build and verify it again on the Windows machine"
            ok "Windows verified at ${win_commit:0:12} on $(rec .host); $(git rev-list --count "$win_commit"..HEAD) later commit(s), none touching code"
        fi
    elif [ "$ALLOW_UNVERIFIED_WINDOWS" -eq 1 ]; then
        warn "no windows-verify/verify.json: the Windows build is unverified (--allow-unverified-windows)"
    else
        die "no dist/$VERSION/windows-verify/verify.json: nothing says the Windows build was tested.
     Run scripts\\build\\windows-release.ps1 on the Windows machine and copy dist\\$VERSION\\ over,
     or pass --allow-unverified-windows for a bare .exe you vouch for yourself"
    fi
    info "will be signed and hashed with the rest"
else
    warn "no dist/$VERSION/windows/cameodb.exe"
    info "build it on the Windows machine, then copy it to exactly that path:"
    info "  cargo build --release                      # on Windows → target\\release\\cameodb.exe"
    info "  scp …:target/release/cameodb.exe $DIST/windows/cameodb.exe"
    info "then re-run this stage to validate it, or go straight to --stage sign"
fi

section "staged"
staged_artifacts | while read -r f; do info "$(rel_to_dist "$f")"; done
