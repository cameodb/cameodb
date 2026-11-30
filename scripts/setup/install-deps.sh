#!/bin/bash

# CameoDB development environment check.
#
# Verifies everything needed to build, test and validate CameoDB, installs what it can, and
# reports what it cannot. Required tools fail the run; optional ones are reported and the run
# continues — you can develop, test and run a node without Docker or a cross-compiler.
#
# `--no-build` skips the compile at the end, which is the slow part.

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=../toolchain.sh
source "$ROOT/scripts/toolchain.sh"

# Every rustup-managed command (rustup, rustc, cargo) runs from the repo root, where
# rust-toolchain.toml applies, with auto-install off. Elsewhere rustup falls back to its default
# toolchain — Homebrew's rustup treats that as `stable` even when none is set — and downloads it
# if it is missing, so a check run from another directory would install a toolchain nobody
# asked for.
in_repo() { (cd "$ROOT" && RUSTUP_AUTO_INSTALL=0 "$@"); }

FAILURES=0
WARNINGS=0

ok()    { echo "✅ $*"; }
warn()  { echo "⚠️  $*"; WARNINGS=$((WARNINGS + 1)); }
fail()  { echo "❌ $*"; FAILURES=$((FAILURES + 1)); }
note()  { echo "   $*"; }

SKIP_BUILD=0
[ "${1:-}" = "--no-build" ] && SKIP_BUILD=1

echo "🔧 Checking the CameoDB development environment..."
echo ""

case "$(uname -s)" in
    Darwin*)    OS_TYPE="macOS" ;;
    Linux*)     OS_TYPE="Linux" ;;
    *)          echo "❌ Unsupported OS. This script supports macOS and Linux only."; exit 1 ;;
esac
echo "📍 $OS_TYPE ($(uname -m))"
echo ""

# --- Compiler and linker ------------------------------------------------------------------
# Checked before Rust: without a linker, cargo fails at the last step of a long build with an
# error that names `cc` rather than the missing toolchain.
echo "🔨 Toolchain"
if [ "$OS_TYPE" = "macOS" ]; then
    if xcode-select -p > /dev/null 2>&1; then
        ok "Xcode Command Line Tools at $(xcode-select -p)"
    else
        fail "Xcode Command Line Tools are missing — nothing will link"
        note "Install with: xcode-select --install"
    fi
elif ! command -v cc > /dev/null 2>&1; then
    fail "no C compiler on PATH — nothing will link"
    note "Debian/Ubuntu: sudo apt-get install build-essential"
    note "Fedora/RHEL:   sudo dnf groupinstall 'Development Tools'"
else
    ok "$(cc --version 2>/dev/null | head -n1)"
fi

# --- Rust ---------------------------------------------------------------------------------
# The compiler is pinned in rust-toolchain.toml, and only rustup honours that file. A cargo
# that is not rustup's (Homebrew's `rust` formula, a distro package) builds with whatever
# version it is, so local builds silently drift from the Docker builds and release binaries.
PIN="$(rust_version)" || { fail "cannot read the pinned toolchain from rust-toolchain.toml"; PIN=""; }
if [ "$OS_TYPE" = "macOS" ]; then
    RUSTUP_HINT="brew install rustup, then put \$(brew --prefix rustup)/bin and ~/.cargo/bin on PATH (docs/DEVELOPMENT.md)"
else
    RUSTUP_HINT="curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain none"
fi

if ! command -v rustup > /dev/null 2>&1; then
    if command -v rustc > /dev/null 2>&1; then
        fail "$(command -v rustc) is not rustup's — it ignores the $PIN pin in rust-toolchain.toml"
        [ "$OS_TYPE" = "macOS" ] && note "If it is Homebrew's: brew uninstall rust"
    else
        fail "rustup is not installed"
    fi
    note "Install with: $RUSTUP_HINT"
elif [ -n "$PIN" ]; then
    ok "rustup $(in_repo rustup --version 2>/dev/null | head -n1 | cut -d' ' -f2)"
    if ! in_repo rustup toolchain list 2>/dev/null | grep -q "^$PIN-"; then
        fail "the pinned toolchain $PIN is not installed"
        note "Install with: rustup toolchain install $PIN --profile default"
    elif ! command -v rustc > /dev/null 2>&1 || ! command -v cargo > /dev/null 2>&1; then
        # Homebrew links `rustup` itself into its bin, but not the cargo/rustc proxies.
        fail "rustup is installed, but its cargo and rustc are not on PATH"
        [ "$OS_TYPE" = "macOS" ] \
            && note "Add to ~/.zshrc: export PATH=\"\$(brew --prefix rustup)/bin:\$HOME/.cargo/bin:\$PATH\"" \
            || note "Add to your shell profile: . \"\$HOME/.cargo/env\""
    else
        # A RUSTUP_TOOLCHAIN variable or `rustup override` naming an uninstalled toolchain is
        # still downloaded here: rustup ignores RUSTUP_AUTO_INSTALL for an explicit request.
        ACTIVE="$(in_repo rustc --version 2>/dev/null | cut -d' ' -f2)"
        if [ "$ACTIVE" = "$PIN" ]; then
            ok "Rust $ACTIVE (the pin in rust-toolchain.toml)"
        else
            fail "rustc in this repo is ${ACTIVE:-unknown}, not the pinned $PIN"
            note "Check: rustup show active-toolchain   (a RUSTUP_TOOLCHAIN variable or 'rustup override' beats the file)"
        fi
        CARGO_PATH="$(command -v cargo)"
        if [ "$(in_repo cargo --version 2>/dev/null | cut -d' ' -f2)" != "$ACTIVE" ]; then
            fail "$CARGO_PATH is not rustup's — another cargo comes earlier on PATH"
            [ "$OS_TYPE" = "macOS" ] && note "If it is Homebrew's: brew uninstall rust"
        else
            ok "cargo $ACTIVE ($CARGO_PATH)"
        fi
    fi
fi
echo ""

# --- Required command-line tools ----------------------------------------------------------
echo "🧰 Required tools"
MISSING_TOOLS=()
for tool in curl jq; do
    if command -v "$tool" > /dev/null 2>&1; then
        ok "$tool"
    else
        MISSING_TOOLS+=("$tool")
    fi
done

if [ ${#MISSING_TOOLS[@]} -gt 0 ]; then
    echo "📦 Installing: ${MISSING_TOOLS[*]}"
    case $OS_TYPE in
        "macOS")
            if ! command -v brew > /dev/null 2>&1; then
                fail "Homebrew is required to install ${MISSING_TOOLS[*]}"
                note '/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"'
            else
                for tool in "${MISSING_TOOLS[@]}"; do
                    brew install "$tool" && ok "$tool installed" || fail "could not install $tool"
                done
            fi
            ;;
        "Linux")
            if command -v apt-get > /dev/null 2>&1; then
                sudo apt-get update && sudo apt-get install -y "${MISSING_TOOLS[@]}"
            elif command -v dnf > /dev/null 2>&1; then
                sudo dnf install -y "${MISSING_TOOLS[@]}"
            elif command -v yum > /dev/null 2>&1; then
                sudo yum install -y "${MISSING_TOOLS[@]}"
            elif command -v pacman > /dev/null 2>&1; then
                sudo pacman -S --noconfirm "${MISSING_TOOLS[@]}"
            else
                fail "no supported package manager; install manually: ${MISSING_TOOLS[*]}"
            fi
            ;;
    esac
fi
echo ""

# --- Validation gate prerequisites --------------------------------------------------------
# These are the reason this section exists. `validate/deps.sh` SKIPs both when they are
# absent and still reports success, so a machine without them passes a gate that never ran
# the supply-chain half.
echo "🛡️  Validation gate"
for tool in cargo-audit cargo-deny; do
    subcommand=${tool#cargo-}
    if in_repo cargo "$subcommand" --version > /dev/null 2>&1; then
        ok "$tool"
    else
        warn "$tool is missing — scripts/validate/deps.sh will SKIP it and still pass"
        note "Install with: cargo install --locked $tool"
    fi
done

if command -v openssl > /dev/null 2>&1; then
    ok "openssl ($(openssl version 2>/dev/null | cut -d' ' -f1-2))"
else
    warn "openssl is missing — scripts/validate/tls.sh cannot generate a test certificate"
fi
echo ""

# --- Optional: cross-compilation and containers --------------------------------------------
echo "🐳 Optional"
if command -v docker > /dev/null 2>&1; then
    ok "$(docker --version | head -n1)"
    docker info > /dev/null 2>&1 || warn "the docker daemon is not running"
else
    warn "Docker is not installed — needed only for musl release builds and the compose cluster"
    note "Native development, tests and validation do not require it"
fi

for tool in zig cargo-zigbuild; do
    if command -v "$tool" > /dev/null 2>&1; then
        ok "$tool"
    else
        warn "$tool is missing — the no-Docker musl cross-compilation path is unavailable"
        [ "$tool" = "zig" ] && note "Install with: brew install zig" \
                            || note "Install with: cargo install --locked cargo-zigbuild"
    fi
done

# Only the machine that cuts releases needs these: DEB/RPM packages and the SBOM.
for tool in cargo-deb cargo-generate-rpm syft; do
    if command -v "$tool" > /dev/null 2>&1; then
        ok "$tool"
    else
        warn "$tool is missing — needed only for release builds"
        [ "$tool" = "syft" ] && note "Install with: brew install syft" \
                             || note "Install with: cargo install --locked $tool"
    fi
done

if command -v python3 > /dev/null 2>&1; then
    if python3 -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 9) else 1)'; then
        ok "$(python3 --version)"
    else
        warn "$(python3 --version) is older than 3.9 — the examples/ ingest scripts need 3.9+"
    fi
else
    warn "python3 is missing — needed only for the examples/ ingest scripts"
fi
echo ""

# --- Build --------------------------------------------------------------------------------
if [ "$SKIP_BUILD" -eq 0 ] && [ "$FAILURES" -eq 0 ]; then
    echo "🏗️  Building (cargo check --workspace)..."
    if in_repo cargo check --workspace > /dev/null 2>&1; then
        ok "the workspace compiles"
    else
        fail "the workspace does not compile — run 'cargo check --workspace' for details"
    fi
    echo ""
elif [ "$FAILURES" -ne 0 ]; then
    echo "⏭️  Skipping the build: fix the failures above first."
    echo ""
fi

[ -d "$ROOT/data" ] || { mkdir -p "$ROOT/data" && ok "created $ROOT/data"; }

# --- Summary ------------------------------------------------------------------------------
echo "----------------------------------------"
if [ "$FAILURES" -ne 0 ]; then
    echo "❌ $FAILURES required item(s) missing, $WARNINGS optional."
    echo "   CameoDB will not build until the failures above are resolved."
    exit 1
fi

if [ "$WARNINGS" -ne 0 ]; then
    echo "✅ Ready to build and test — with $WARNINGS optional item(s) missing (listed above)."
else
    echo "🎉 Everything is present."
fi

cat <<'EOF'

Next steps:
  1. Build:    cargo build --release
  2. Test:     cargo test --workspace
  3. Validate: ./scripts/validate/all.sh
  4. Run:      cargo run --release --bin cameodb
  5. Try it:   ./scripts/testing/test-api.sh

Setup guide: docs/DEVELOPMENT.md
EOF
