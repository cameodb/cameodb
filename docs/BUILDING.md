# Cross-Compilation Build Guide

## Building static Linux binaries (musl)

Linux ships as a fully static musl binary: no interpreter, no `NEEDED` entries, no libc or
libgcc to match on the host. It runs on `gcr.io/distroless/static`, which contains nothing
but the binary.

```bash
./scripts/build/build-musl.sh                  # release, x86_64
./scripts/build/build-musl.sh release aarch64
./scripts/build/build-musl.sh release both
```

The script picks a build method, then checks the artifact it produced:

| Method | When | Result |
|---|---|---|
| **container** | Docker available (the default) | static-pie on x86_64, RELRO, BIND_NOW. Same toolchain the `Dockerfile` uses, so it matches the published image |
| **zigbuild** | no Docker, or `BUILD_WITH=zig` | fully static, but **not PIE on either architecture** |

Prefer the container path for anything you ship. Zig's linker does not advertise
`-static-pie`, and rustc responds by falling back to `-static` with only a warning — the
binary is still completely static, it just loads at a fixed address. Convenient for local
testing; not a release artifact.

Whichever path runs, verify rather than assume:

```bash
./scripts/validate/artifact.sh target/x86_64-unknown-linux-musl/release/cameodb
```

That check is the point of this section. Every property here is silently droppable — by the
linker, by a target default, by a `RUSTFLAGS` that overrides `.cargo/config.toml` — and
"we passed the flag" is a different claim from "the binary has the property".

### Page size on aarch64

`.cargo/config.toml` sets `JEMALLOC_SYS_WITH_LG_PAGE = "12"`, fixing jemalloc's page size at
4 KiB when it is compiled. jemalloc refuses to start when the runtime page size is *larger*
than the one it was built for, and while every x86_64 Linux uses 4 KiB pages, aarch64 kernels
also ship with 16 KiB and 64 KiB — RHEL and its derivatives use 64 KiB on aarch64. A binary
built with this value aborts at startup there, which is the opposite of what shipping static
is for.

Building with `LG_PAGE = "16"` would run everywhere at the cost of coarser allocation
granularity on 4 KiB hosts. The value has been left at 12 deliberately, because it is correct
for every platform currently targeted; change it before shipping aarch64 packages to distros
you do not control.

### PIE on aarch64 is not available

`x86_64-unknown-linux-musl` defaults to static-pie and gets full ASLR.
`aarch64-unknown-linux-musl` defaults to `-no-pie`, and that default is load-bearing: forcing
`-C link-arg=-static-pie` links successfully and then segfaults before `main`. Verified
2026-08-09 against a hello-world crate with no dependencies, so it is the toolchain rather
than anything CameoDB links.

aarch64 release binaries therefore load at a fixed address. `artifact.sh` reports this as a
SKIP rather than a failure; if it ever starts passing, the toolchain has been fixed and
`.cargo/config.toml` should add the flag back.

### How the container path works

Native `rustc` and `lld` inside a Linux image, with the cargo registry and a Docker volume
for the target directory mounted in, so nothing root-owned lands in the working tree. Only
the finished binary is copied back out.

### How the zigbuild path works

Zig's C compiler provides a complete libc implementation compatible with musl, avoiding the
glibc symbol issues of traditional cross-compilation, and it cross-compiles from macOS with
no Linux toolchain installed. TLS is rustls with the `ring` provider, so no C toolchain or
vendored OpenSSL is involved either way.

> **⚠️ If you run `cargo zigbuild` directly instead of the script**, you must export `AR="zig ar"` and `RANLIB="zig ranlib"` first. Any target using `target_env = "musl"` pulls in `tikv-jemallocator`/`tikv-jemalloc-sys`, which compile jemalloc's C sources via `configure`/`make`. That build step never sets `AR`/`RANLIB` itself, so without the exports it silently falls back to macOS's native `ar`/`ranlib`. Those tools don't understand the ELF `.o` files Zig's cross-compiler produces — `ranlib` prints `warning: archive member '...' not a mach-o file` and drops every unrecognized member while rebuilding the archive's symbol index, leaving a valid but **empty** `libjemalloc.a` (just a `__.SYMDEF` header, no object code). The failure only shows up later, at link time, as `undefined symbol: mallocx` / `rallocx` / `sdallocx` / `mallctl` — misleading because the actual defect is in an archiving step several layers upstream of the link error.
>
> ```bash
> export AR="zig ar"
> export RANLIB="zig ranlib"
> cargo zigbuild --release --target x86_64-unknown-linux-musl --no-default-features
> ```

### On `--no-default-features`

The build commands carry it as a guard rail: the one opt-in feature in the workspace,
`server`'s `fault-injection` (compile-time panic seams for the panic-isolation smoke test),
is not a default feature, so a release build never contains it — and this keeps a release
build from silently changing any *future* feature that does become a default. The flag
applies to workspace members rather than to their dependencies. Releases are also checked
after the fact: `scripts/validate/all.sh` refuses a binary whose `--version` reports
`+fault-injection`.

TLS is not a feature either. It is rustls with the `ring` provider, unconditionally, with
outbound HTTPS verified against the system trust store through `rustls-platform-verifier` —
there is no OpenSSL path to select and nothing to vendor.

## Building for native macOS/Linux (glibc)

For local development on macOS/Linux (system TLS):

```bash
cargo build --release
```

## Building for Windows

### Preparing Windows Machine for Development

#### 1. Install Rust via rustup

Download and run the official rustup installer:

```powershell
winget install Rustlang.Rustup
```

Or download `rustup-init.exe` directly from https://rustup.rs/. Install rustup, not a standalone
Rust (`Rustlang.Rust.MSVC`): `rust-toolchain.toml` pins the compiler, and only rustup reads it —
the first `cargo` in the repository installs the pinned version.

#### 2. Install Visual Studio Build Tools

Windows builds require the Microsoft Visual C++ Build Tools:

**Option A: Visual Studio Community (Recommended)**
1. Download Visual Studio Community from https://visualstudio.microsoft.com/
2. During installation, select "Desktop development with C++"
3. Ensure these components are included:
   - MSVC v143 - VS 2022 C++ x64/x86 build tools
   - Windows 11 SDK (or Windows 10 SDK)
   - C++ tools for CMake

**Option B: Visual Studio Build Tools (Standalone)**
1. Download Build Tools from https://visualstudio.microsoft.com/downloads/
2. Select "C++ build tools" workload
3. Include the same MSVC and SDK components as above

#### 3. Verify Installation

Open a new terminal (PowerShell or Command Prompt) and verify:

```powershell
# Check Rust installation
rustc --version
cargo --version

# Check MSVC toolchain
rustup toolchain list
```

You should see an MSVC toolchain, `…-x86_64-pc-windows-msvc`. Run from inside the repository,
`rustc --version` reports the version `rust-toolchain.toml` pins, installing it first if needed.

#### 4. Additional MSVC Components (if needed)

If you encounter build errors, you may need additional components:

```powershell
# Using Visual Studio Installer, add these components:
# - MSVC v143 - VS 2022 C++ x64/x86 build tools (Latest)
# - Windows 11 SDK (minimum required version)
# - C++ tools for CMake
# - ATL support (if building with certain C++ dependencies)
```

### Native Windows Build

Once the machine is prepared, build CameoDB:

```powershell
cargo build --release
```

The binary will be available at:
```
target\release\cameodb.exe
```

It needs nothing beyond Windows itself: `.cargo\config.toml` links the C runtime in
(`+crt-static`), so a fresh install without the Visual C++ Redistributable runs it. A build
machine always has the redistributable, so running the binary there proves nothing; check what it
imports instead, which the build stage of `windows-release.ps1` does:

```powershell
dumpbin /dependents target\release\cameodb.exe    # system DLLs only; no VCRUNTIME140.dll
```

### Building the Windows installer (MSI)

`scripts\build\build-msi.ps1` builds `cameodb-<version>-x64.msi` from
`crates\server\windows\cameodb.wxs` and stages it with the `.exe` for the release. A machine that
already builds `cameodb.exe` (above) needs three more things: the .NET SDK, which WiX is
installed with, WiX Toolset, and its Util extension.

**1. The .NET SDK, 8 or later.** The SDK, not the runtime: the runtime that comes with Windows
has no `dotnet` command.

```powershell
winget install Microsoft.DotNet.SDK.8
```

Without `winget`, take the x64 **SDK** installer from https://dotnet.microsoft.com/download.
Open a new PowerShell — the installer changes `PATH`, and a shell already open keeps the old
one — and check:

```powershell
dotnet --list-sdks        # 8.0.x or newer
```

**2. WiX Toolset**, v6 or later, as a .NET global tool. Without `--version` this installs the
newest, v7:

```powershell
dotnet tool install --global wix
```

Open a new PowerShell again, for `%USERPROFILE%\.dotnet\tools` to be on `PATH`, and check:

```powershell
wix --version
```

`dotnet tool update --global wix` moves an older install to the newest.

**3. The WiX Util extension**, at the same version as the toolset. `cameodb.wxs` sets the
service's restart-on-failure with its `util:ServiceConfig`: Windows Installer's own service
configuration cannot set a restart action (it fails the install with error 1939, access denied),
and the extension's custom action, embedded in the MSI, can. Installed once per user:

```powershell
wix --version                                          # e.g. 7.0.0+…
wix extension add -g WixToolset.Util.wixext/7.0.0      # the version wix printed, without +…
wix extension list -g                                  # lists WixToolset.Util.wixext
```

`build-msi.ps1` checks for it and names the command when it is missing.

> **Note: accept the WiX EULA once.** WiX 7 refuses to build until its EULA is accepted, and
> `build-msi.ps1` fails at `wix build` with an error saying so. Accept it once per user on the
> machine, then run the script again:
>
> ```powershell
> wix eula accept wix7
> ```
>
> The EULA is WiX's Open Source Maintenance Fee: an organisation that earns revenue with WiX is
> expected to pay its maintainers a fee. Read it before accepting on your organisation's behalf.

**4. Run the pass** from the repository root, at the release commit. `windows-release.ps1` is the
whole Windows side of a release in one command — preflight, build, `cargo test --workspace`, the
Windows validation suite, then the MSI:

```powershell
.\scripts\build\windows-release.ps1
.\scripts\build\windows-release.ps1 -SkipTests                              # without cargo test
.\scripts\build\windows-release.ps1 -Stage build,validate                 # some stages only
```

The preflight checks each tool this section installs, and that the tree is clean at a known
commit, before anything is built. Everything printed is also kept in
`dist\<version>\windows-verify\verify-<commit>.log`, which is the evidence for the release record,
and the stage summary at the end is what goes into `RELEASE-CHECKLIST.md`. The validation stage is
`scripts\validate\windows.ps1`, which also runs alone against any `cameodb.exe`: a node starting, one
process per data directory ([OB30](ROADMAP-ARCHIVE.md#ob30--two-processes-can-open-one-data-directory))
between native processes, and `remote-sources` against the Windows certificate store. Nothing
here needs Docker or WSL2; `-DockerImage` adds optional Linux-container checks and is not part of
a release.

To build and package only, run the script it calls:

```powershell
.\scripts\build\build-msi.ps1 -Build
```

**Execution policy.** The script is not Authenticode-signed, and Windows' default policy for
PowerShell scripts may refuse it: *running scripts is disabled on this system*, or *is not
digitally signed*. Allow it for the current shell only, which changes nothing once the window
is closed:

```powershell
Set-ExecutionPolicy -Scope Process -ExecutionPolicy Bypass
.\scripts\build\windows-release.ps1
```

or in one line, `powershell -ExecutionPolicy Bypass -File .\scripts\build\windows-release.ps1`.
A checkout copied from another machine, rather than cloned, may also carry the downloaded-file
mark; `Get-ChildItem -Recurse .\scripts -Filter *.ps1 | Unblock-File` removes it.

It builds `target\release\cameodb.exe`, checks it reports this release's version, and writes to
`dist\<version>\windows\`:

| File | |
|---|---|
| `cameodb.exe` | the program, as the release publishes it |
| `cameodb.exe.version` | what it reports, checked by `scripts/release/build.sh` |
| `cameodb-<version>-x64.msi` | the installer |
| `cameodb-<version>-x64.msi.version` | the version and the SHA-256 of the `cameodb.exe` inside it |

Copy `dist\<version>\` (`windows\` and, from `windows-release.ps1`, `windows-verify\`) to
`dist/<version>/` on the release machine. `build.sh` refuses a Windows build whose
`windows-verify/verify.json` does not match the staged files, and an MSI
whose recorded version is not the release's, or whose packaged `cameodb.exe` is not the one
staged beside it, so the two have to come from the same run.

**Signing.** With a code-signing certificate in the certificate store, or on its hardware token:

```powershell
.\scripts\build\build-msi.ps1 -Build -CertificateThumbprint <SHA-1 thumbprint>
```

It signs `cameodb.exe` before packaging it, so the program inside the installer is signed too —
policies such as App Control check the program each time the service starts, not only the
installer — then signs the `.msi`. Both signatures are SHA-256 and timestamped, so they stay
valid after the certificate expires. It needs the Windows SDK's `signtool.exe`. The certificate
has to come from an authority Windows trusts — a CA in Microsoft's root program, or Azure Trusted
Signing — for Windows to name the publisher. Without one the installer works, and Windows shows
the publisher as *Unknown*; see [DEPLOYMENT.md](DEPLOYMENT.md#-windows-the-msi-installer).

**Checking an installed build** on a test machine, from an elevated PowerShell:

```powershell
msiexec /i dist\<version>\windows\cameodb-<version>-x64.msi /qn /l*v install.log
Get-Service CameoDB                                  # Running
sc.exe showsid CameoDB                               # S-1-5-80-3196691271-1903880709-56935160-284765964-990515363
cameodb client health                                # from a new shell: PATH
Get-ChildItem C:\ProgramData\CameoDB\logs
(Get-Acl C:\ProgramData\CameoDB\keys).Access         # the service SID: ReadAndExecute only
Stop-Service CameoDB; Start-Service CameoDB          # graceful stop, then a start
msiexec /x dist\<version>\windows\cameodb-<version>-x64.msi /qn
Test-Path C:\ProgramData\CameoDB\cameodb.toml        # True: config and data stay
```

The SID is the one `cameodb.wxs` grants the data and log folders to. Windows derives it from the
service name, so it changes only if the service is renamed — and then the installer's
permissions have to follow.

#### Troubleshooting Common Windows Build Issues

**Linker.exe not found error:**

If you get an error like:
```
error: linker `link.exe` not found
```

**Solutions:**

1. **Restart PowerShell/Command Prompt** after Visual Studio installation
2. **Use Developer Command Prompt**: Open "Developer Command Prompt for VS 2022" from Start Menu
3. **Verify MSVC toolchain is active**:
   ```powershell
   rustup toolchain list
   rustup default stable-x86_64-pc-windows-msvc
   ```
4. **Reinstall Visual Studio Build Tools** with these specific components:
   - MSVC v143 - VS 2022 C++ x64/x86 build tools
   - Windows 11 SDK (minimum version 10.0.22000.0)
   - C++ tools for CMake

**"Could not find MSVC" error:**

1. Run from Developer Command Prompt for VS 2022
2. Or manually set up the environment:
   ```powershell
   # Find VS installation path
   "C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat"
   ```

**"cl.exe not found" error:**

This indicates the C++ compiler isn't in PATH. Use Developer Command Prompt or ensure Visual Studio Build Tools are properly installed.

**Interactive shell (REPL) cursor spacing issues:**

If you experience text appearing far to the right and then jumping to the correct position in the interactive client shell on Windows PowerShell:

1. **Cause**: Windows PowerShell has issues with ANSI escape codes in colored prompts, causing cursor positioning problems
2. **Solution**: The code automatically detects Windows and uses:
   - Plain text prompts (no colors) on Windows to avoid ANSI escape code issues
   - Simplified Rustyline configuration for better Windows compatibility
3. **Result**: Windows users get a clean `cameodb@localhost ▶ ` prompt without cursor positioning issues
4. **Alternative terminals**: For colored prompts, consider using:
   - Windows Terminal (recommended for best experience)
   - Git Bash
   - WSL2 terminal
5. **PowerShell-specific**: If you want colored prompts in PowerShell, try:
   ```powershell
   # Use Windows Terminal or update PowerShell to latest version
   winget install Microsoft.WindowsTerminal
   ```

### Cross-compilation to Windows from macOS/Linux

#### Using cargo-xwin (Recommended)

Install cargo-xwin for cross-compilation:

```bash
cargo install cargo-xwin
```

Build for Windows x64:

```bash
cargo xwin build --release --target x86_64-pc-windows-msvc
```

Build for Windows ARM64:

```bash
cargo xwin build --release --target aarch64-pc-windows-msvc
```

**Benefits:**
- ✅ Complete Windows toolchain via XWin
- ✅ Handles MSVC toolchain automatically
- ✅ Works on macOS and Linux hosts
- ✅ Produces native Windows executables

#### Using traditional cross-compilation

Install the Windows target:

```bash
rustup target add x86_64-pc-windows-msvc
```

Build for Windows:

```bash
cargo build --release --target x86_64-pc-windows-msvc
```

**Note:** Traditional cross-compilation requires MSVC toolchain components to be available on your system.

### TLS Configuration for Windows

- TLS is rustls with the `ring` provider on every platform; there are no TLS feature flags to choose
- Outbound HTTPS verifies against the Windows certificate store via `rustls-platform-verifier`
- No C toolchain is involved, so a Windows cross-build needs nothing extra for TLS

### Windows-specific Considerations

- **Console Window**: Use `windows-subsystem = "windows"` in Cargo.toml for GUI applications
- **Path Separators**: Rust handles path separators automatically
- **Permissions**: Windows uses ACLs instead of Unix permissions
- **Services**: For Windows service deployment, consider additional service-specific configuration
- **Signal Handling**: The application uses cross-platform signal handling:
  - Ctrl+C (SIGINT) works on all platforms
  - SIGTERM (systemctl stop) is only available on Unix systems
  - On Windows, only Ctrl+C shutdown is supported
- **Network Bindings**: Windows may require administrator privileges for ports below 1024

## Docker builds

### Corporate CA certificates

Behind a TLS-intercepting proxy, the build needs your CA or `cargo fetch` fails on every
crates.io request. It is passed as a BuildKit secret named **`corporate-ca`** — the id the
Dockerfile mounts, and a mismatched name fails silently, reporting "No corporate CA
certificate provided" and producing an image that cannot reach the proxy.

```bash
export CAMEODB_CA_CERT=/usr/local/share/ca-certificates/corporate-ca.crt
```

`scripts/build/docker-push.sh` reads the same variable, defaulting to
`/usr/local/share/ca-certificates/corporate-ca.crt`.

The examples below use that variable. Without a corporate CA, use `/dev/null` — the build
skips an empty file rather than special-casing it:

```bash
export CAMEODB_CA_CERT=/dev/null
```

The secret is mounted into the build stage only and never reaches the runtime image. Compose
does this for you: `docker compose build` reads `CAMEODB_CA_CERT` and defaults it to
`/dev/null`.

### Native (glibc) image (Apple Silicon host)

Uses host glibc toolchain; no Zig/OpenSSL vendoring needed:

```bash
docker build \
  --build-arg TARGET_ABI=gnu \
  --build-arg USE_ZIG=false \
  -t cameodb:latest \
  --secret id=corporate-ca,src=$CAMEODB_CA_CERT \
  .
```

### Musl (static) image with Zig

Builds a static musl binary using Zig’s C toolchain; TLS is rustls, so nothing is vendored:

```bash
docker build \
  --build-arg TARGET_ABI=musl \
  --build-arg USE_ZIG=true \
  -t cameodb:latest \
  --secret id=corporate-ca,src=$CAMEODB_CA_CERT \
  .
```

**When to choose which:**
- Use **native/glibc** for typical container runtimes where glibc is available.
- Use **musl** when you need a fully static binary or strict MUSL environments.

### Local development build

For local development on macOS/Linux:

```bash
cargo build --release
```

## TLS Configuration

There is nothing to configure and no backend to select — see [On `--no-default-features`](#on---no-default-features).

- TLS is rustls with the `ring` provider; outbound HTTPS verifies against the system trust store (Keychain on macOS, `/etc/ssl/certs` on Linux)
- Static and musl builds need `ca-certificates` present in the image; verify with `scripts/validate/remote-sources.sh`

## Docker Build

### Multi-Architecture Non-Root Docker Images

The Dockerfile builds secure, non-root Docker images for both `amd64` and `arm64` platforms using distroless base images.

#### Key Features:
- **✅ Non-root execution**: Runs as `nonroot:nonroot` (UID/GID 65532)
- **✅ Multi-architecture**: Supports `linux/amd64` and `linux/arm64`
- **✅ Static musl builds**: Fully static binaries for portability
- **✅ Distroless runtime**: Minimal attack surface, no shell
- **✅ Pure-Rust TLS**: rustls with the `ring` provider; no OpenSSL to vendor or link

#### Build Configuration:

```dockerfile
# Default to musl for static linking
ARG TARGET_ABI=musl
ARG USE_ZIG=false

# Use distroless nonroot base images
FROM gcr.io/distroless/static:nonroot AS runtime-musl
FROM gcr.io/distroless/cc-debian12:nonroot AS runtime-gnu

# Explicit non-root user
USER nonroot:nonroot

# Copy with proper ownership
COPY --from=builder --chown=nonroot:nonroot /src/cameodb /usr/local/bin/cameodb
```

#### Build Commands:

**Multi-arch build (recommended):**
```bash
docker buildx build \
  --builder cameo-builder \
  --platform linux/amd64,linux/arm64 \
  --build-arg TARGET_ABI=musl \
  -t goranc/cameodb:latest \
  --secret id=corporate-ca,src=$CAMEODB_CA_CERT \
  --push \
  .
```

**Single architecture build:**
```bash
docker build \
  --build-arg TARGET_ABI=musl \
  -t goranc/cameodb:latest \
  --secret id=corporate-ca,src=$CAMEODB_CA_CERT \
  .
```

#### Build Options:

| TARGET_ABI | USE_ZIG | Result |
|------------|---------|--------|
| `musl` | `false` (default) | Static musl with musl-gcc |
| `musl` | `true` | Static musl with Zig toolchain |
| `gnu` | `false` | Dynamic glibc build |

#### Why This Configuration:

- **Non-root by default**: All images run as non-root user for security
- **Distroless base**: Minimal runtime, no package manager or shell
- **Static linking**: No runtime dependencies, works across Linux distributions
- **Multi-arch**: Single image supports both Intel and ARM platforms
- **Pure-Rust TLS**: rustls with the `ring` provider; no external TLS library dependencies

#### Verification:

```bash
# Verify non-root execution
docker run --rm --entrypoint id goranc/cameodb:latest
# Expected: uid=65532(nonroot) gid=65532(nonroot)

# Test binary functionality
docker run --rm goranc/cameodb:latest --version

# Test specific architectures
docker run --rm --platform linux/amd64 goranc/cameodb:latest --version
docker run --rm --platform linux/arm64 goranc/cameodb:latest --version
```

#### Recent Fixes (Non-Root Issue Resolution):

**Problem**: Previously, `amd64` images were running as root while `arm64` correctly ran as non-root.

**Root Causes Fixed**:
1. **Ring crate Zig dependency**: Environment variables for Zig were being set unconditionally, forcing `ring` crate to use non-existent `zig` compiler
2. **Missing USER instruction**: When using variable `FROM runtime-${TARGET_ABI}`, the USER from base distroless images wasn't being inherited
3. **Cross-compilation linker**: `arm64` musl builds needed proper `musl-gcc` configuration

**Solutions Applied**:
```dockerfile
# 1. Conditional Zig environment variables (only when USE_ZIG=true)
if [ "${USE_ZIG}" = "true" ] && [ "${TARGETARCH}" = "amd64" ]; then
    export CC_x86_64_unknown_linux_musl="zig cc -target x86_64-linux-musl"
    export AR_x86_64_unknown_linux_musl="zig ar"
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="zig"
fi

# 2. Explicit USER instruction for non-root execution
USER nonroot:nonroot

# 3. Proper musl-gcc configuration for arm64
[target.aarch64-unknown-linux-musl]
linker = "musl-gcc"
rustflags = [
    "-C", "target-feature=+crt-static",
    "-C", "relocation-model=pie",
    "-C", "relro-level=full", 
    "-C", "link-arg=-pie",
    "-C", "link-arg=-static",
    "-C", "link-arg=-Wl,-z,now",
    "-C", "link-arg=-Wl,-z,relro",
    "-C", "link-arg=-fstack-protector-strong",
    "-C", "link-arg=-D_FORTIFY_SOURCE=2"
]
```

**Result**: Both architectures now consistently run as non-root user with secure, static binaries.

## Troubleshooting

### Certificate validation errors

Certificate validation errors usually mean the issuing CA is missing from the OS trust store — install it there (this is also what a TLS-inspecting corporate proxy requires). `--insecure-source` bypasses verification for a remote data source and should stay a development-only measure.

### Undefined symbol errors: `mallocx`, `rallocx`, `sdallocx`, `mallctl`

If linking fails with errors like:
```
ld.lld: error: undefined symbol: mallocx
ld.lld: error: undefined symbol: mallctl
```

You ran `cargo zigbuild` directly without exporting `AR`/`RANLIB` first (see the warning in [Building static Linux binaries (musl)](#building-static-linux-binaries-musl) above). Either use `./scripts/build/build-musl.sh`, or export `AR="zig ar"` and `RANLIB="zig ranlib"` before your `cargo zigbuild` invocation. As a quick diagnostic, check whether `libjemalloc.a` in the build output is suspiciously small (a healthy archive is several MB; an empty one built with the wrong `ranlib` is under 100 bytes):
```bash
find target -name "libjemalloc.a" -exec ls -la {} \;
```

## 📦 RPM Package Building

> **For an actual release, use [scripts/release/](../scripts/release/README.md) instead of the
> commands below.** It derives the version from the manifests, wraps the same binary it
> publishes standalone, and signs and checksums the result. The commands here are the
> underlying mechanics, useful for building a one-off package or debugging the pipeline.

CameoDB supports building RPM packages for x86_64 Linux distributions using cargo-zigbuild for cross-compilation.

Every command below uses `$VERSION`. Derive it from the manifests rather than typing it — a
literal version in a build command is how `cameodb_0.2.3_amd64.deb` came to be built from a
0.3.0 tree, containing a binary that answers `0.3.0` to `--version`:

```bash
VERSION=$(grep -m1 '^version = ' crates/server/Cargo.toml | sed 's/^version = "//; s/"$//')
```

### Prerequisites

Install the required cargo extensions for cross-compilation and RPM generation:
```bash
# Install cargo-zigbuild for cross-compilation
cargo install cargo-zigbuild

# Install cargo-generate-rpm for RPM package generation
cargo install cargo-generate-rpm
```

### Build RPM Package

**Option 1: Native x86_64 Linux Build (Recommended for hardened executables)**
```bash
# Build hardened executable with security mitigations (flags in .cargo/config.toml)
cargo build --release --target x86_64-unknown-linux-musl

# OR override with explicit RUSTFLAGS:
RUSTFLAGS="-C relocation-model=pie -C relro-level=full -C link-arg=-Wl,-z,now -C link-arg=-fstack-protector -C link-arg=-D_FORTIFY_SOURCE=2" \
cargo build --release --target x86_64-unknown-linux-musl

# Generate RPM package (run from project root directory)
cargo generate-rpm -p crates/server --target x86_64-unknown-linux-musl --auto-req disabled \
  -o target/x86_64-unknown-linux-musl/release/cameodb-${VERSION}-1.x86_64.rpm \
  --set-metadata 'package.name="cameodb"'
```

**Option 2: Cross-compilation with cargo-zigbuild (supports hardening)**

`cargo generate-rpm` needs its own `--target` invocation, so this option can't go through `./scripts/build/build-musl.sh` directly — `AR`/`RANLIB` must be exported manually (see the warning in [Building static Linux binaries (musl)](#building-static-linux-binaries-musl)):
```bash
export AR="zig ar"
export RANLIB="zig ranlib"

# Build hardened binary for Linux x86_64 musl target (flags in .cargo/config.toml)
cargo zigbuild --release --target x86_64-unknown-linux-musl --no-default-features

# OR override with explicit RUSTFLAGS:
RUSTFLAGS="-C target-feature=+crt-static -C relocation-model=pie -C relro-level=full -C link-arg=-pie -C link-arg=-static -C link-arg=-Wl,-z,now -C link-arg=-Wl,-z,relro -C link-arg=-fstack-protector-strong -C link-arg=-D_FORTIFY_SOURCE=2" \
cargo zigbuild --release --target x86_64-unknown-linux-musl --no-default-features

# Generate RPM package with standard naming (run from project root directory)
cargo generate-rpm -p crates/server --target x86_64-unknown-linux-musl --auto-req disabled \
  -o target/x86_64-unknown-linux-musl/release/cameodb-${VERSION}-1.x86_64.rpm \
  --set-metadata 'package.name="cameodb"'

# The RPM package will be available at:
# target/x86_64-unknown-linux-musl/release/cameodb-${VERSION}-1.x86_64.rpm
```

**Option 3: DEB Package Generation (Ubuntu/Debian)**
```bash
# Install cargo-deb
cargo install cargo-deb

# Build hardened binary using Docker (native musl toolchain)
# This avoids Zig cross-compilation issues with C dependencies
# IMPORTANT: Use --platform linux/amd64 to get x86_64 container (not ARM64)
# Use pre-built builder image (dependencies pre-installed)
# Build the builder image once:
docker buildx build --platform linux/amd64 \
  --builder cameo-builder \
  --load \
  -t cameo-builder -f docker/Dockerfile.builder .

# Then use it for fast builds:
docker run --rm --platform linux/amd64 \
  -v "$PWD":/workspace -w /workspace \
  -v $CAMEODB_CA_CERT:/usr/local/share/ca-certificates/corporate-ca.crt:ro \
  -e CC_x86_64_unknown_linux_musl=musl-gcc \
  -e AR_x86_64_unknown_linux_musl=ar \
  -e RANLIB_x86_64_unknown_linux_musl=ranlib \
  cameo-builder bash -c "
    cat /usr/local/share/ca-certificates/corporate-ca.crt >> /etc/ssl/certs/ca-certificates.crt && \
    export SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt && \
    cargo build --release --target x86_64-unknown-linux-musl --no-default-features
    "

# Generate DEB package (run on host after Docker build)
# Use --no-build to package the existing binary without rebuilding
# Use --no-strip on macOS (macOS strip/objcopy don't support Linux binaries)
# Note: Binary is automatically stripped by Cargo's [profile.release] strip = true
# The debug symbols warning from cargo-deb is cosmetic and can be ignored.
cargo deb --no-build --no-strip --target x86_64-unknown-linux-musl -p server

# With custom output path (follows DEB naming standards)
cargo deb --no-build --no-strip --target x86_64-unknown-linux-musl -p server \
  --output target/x86_64-unknown-linux-musl/release/cameodb_${VERSION}_amd64.deb

# The DEB package will be available at:
# target/x86_64-unknown-linux-musl/debian/cameodb_${VERSION}_amd64.deb
# OR with custom output: target/x86_64-unknown-linux-musl/release/cameodb_${VERSION}_amd64.deb
```

**Option 4: Automated Build Script** — packages only; see `scripts/release/` for a release
```bash
# Use the optimized build script with persistent caching
# This script handles both RPM and DEB package generation in one run
./scripts/build/build-packages.sh
```

The `build-packages.sh` script provides:
- **Persistent Docker volumes** for cargo registry and target cache (dramatic speed improvements on subsequent builds)
- **Corporate CA certificate handling** for network trust
- **Automatic binary stripping** via Cargo profile optimization
- **Both RPM and DEB package generation** in a single run
- **Colored output and progress indicators**

**Prerequisites for build-packages.sh:**
```bash
# Ensure Docker buildx builder is running
docker buildx ls
```

### Signing Release Artifacts

> For a release, `scripts/release/release.sh --stage sign` does all of this: one `.bundle` per
> artifact, each verified with `cosign verify-blob` before the release proceeds. The commands
> below are the per-artifact mechanics.

One `.bundle` file per artifact, shipped alongside the binary together with `cosign.pub` so
downstream users can verify. The key is read from `COSIGN_KEY`, default `~/.cosign/cosign.key`.

```bash
cosign sign-blob --yes \
  --key ~/.cosign/cosign.key \
  --bundle target/release/cameodb.bundle \
  target/release/cameodb

cosign sign-blob --yes \
  --key ~/.cosign/cosign.key \
  --bundle target/x86_64-unknown-linux-musl/release/cameodb.bundle \
  target/x86_64-unknown-linux-musl/release/cameodb

cosign sign-blob --yes \
  --key ~/.cosign/cosign.key \
  --bundle target/x86_64-unknown-linux-musl/release/cameodb-${VERSION}-1.x86_64.rpm.bundle \
  target/x86_64-unknown-linux-musl/release/cameodb-${VERSION}-1.x86_64.rpm

cosign sign-blob --yes \
  --key ~/.cosign/cosign.key \
  --bundle target/x86_64-unknown-linux-musl/release/cameodb_${VERSION}_amd64.deb.bundle \
  target/x86_64-unknown-linux-musl/release/cameodb_${VERSION}_amd64.deb
```

**Verification example:**

```bash
cosign verify-blob \
  --key cosign.pub \
  --bundle cameodb.bundle \
  cameodb
```

If you need legacy `.sig`/`.cert` files instead, add `--legacy-signatures` (or set `COSIGN_EXPERIMENTAL=0`) and keep the previous `--output-signature` / `--output-certificate` flags.

**Note**: Two approaches for hardening flags:
1. **Pre-configured**: Hardening flags are set in `.cargo/config.toml` and applied automatically
2. **Explicit override**: Use `RUSTFLAGS="..."` to override or customize flags as shown above

Hardening flags explained:
- `-C target-feature=+crt-static` enables static C runtime linking
- `-C relocation-model=pie` enables Position Independent Executable for ASLR support
- `-C relro-level=full` enables Full RELRO (Relocation Read-Only) 
- `-C link-arg=-pie` + `-C link-arg=-static` creates static PIE executable (separated flags)
- `-C link-arg=-Wl,-z,now` enables immediate symbol binding
- `-C link-arg=-Wl,-z,relro` enables RELRO protection
- `-C link-arg=-fstack-protector-strong` enables strong stack protection against buffer overflows
- `-C link-arg=-D_FORTIFY_SOURCE=2` enables fortified memory functions for additional safety
- `opt-level = 3` (release profile) required for fortified functions to work properly
- Both cargo build and cargo-zigbuild support these rustc-native flags

**Windows Hardening** (when building for Windows targets):
- `/SDL` enables Security Development Lifecycle checks (equivalent to VS /SDL)
- `/DYNAMICBASE` enables ASLR (Address Space Layout Randomization)
- `/HIGHENTROPYVA` enables 64-bit ASLR with high entropy
- `/NXCOMPAT` enables DEP (Data Execution Prevention)
- `/GUARD:CF` enables Control Flow Guard

**Verification**: 
- For dynamic binaries (gnu): `file` shows "pie executable"
- For static binaries (musl): `file` shows "executable" but hardening is still applied
- Use `greadelf -d` or check binary headers to verify PIE and RELRO on static binaries
- Fortified functions replace unsafe C library calls with checked versions

### RPM Package Contents

- **Binary**: `/usr/local/bin/cameodb` (statically linked, no external dependencies)
- **Config**: `/etc/cameodb/cameodb.toml`
- **Service**: `/usr/lib/systemd/system/cameodb.service`
- **User/Group**: `cameodb` (created automatically during install)
- **Data Directory**: `/var/lib/cameodb` (created with proper permissions)
- **Key digests**: `/etc/cameodb/keys` (`root:cameodb`, `0750`; for `key_hash_file`)
- **Log directory**: `/var/log/cameodb` (`cameodb:cameodb`, `0750`; for `[logging]` and the audit file)

### DEB Package Contents

- **Binary**: `/usr/local/bin/cameodb` (statically linked, no external dependencies)
- **Config**: `/etc/cameodb/cameodb.toml` (marked as config file, preserved on upgrades)
- **Service**: `/lib/systemd/system/cameodb.service`
- **User/Group**: `cameodb` (created automatically during install)
- **Data Directory**: `/var/lib/cameodb` (created with proper permissions)
- **Key digests**: `/etc/cameodb/keys` (`root:cameodb`, `0750`; for `key_hash_file`)
- **Log directory**: `/var/log/cameodb` (`cameodb:cameodb`, `0750`; for `[logging]` and the audit file)

### Installation on Target System

**For RPM-based systems (RHEL, CentOS, Fedora):**
```bash
# Verify RPM package before installation
rpm -qpi cameodb-${VERSION}-1.x86_64.rpm

# Check package contents
rpm -qpl cameodb-${VERSION}-1.x86_64.rpm

# Install the RPM package
sudo rpm -i cameodb-${VERSION}-1.x86_64.rpm

# Start and enable the service
sudo systemctl daemon-reload
sudo systemctl enable cameodb
sudo systemctl start cameodb
```

**For DEB-based systems (Ubuntu, Debian):**
```bash
# Verify DEB package before installation
dpkg -I cameodb_${VERSION}_amd64.deb

# Check package contents
dpkg -c cameodb_${VERSION}_amd64.deb

# Install the DEB package
sudo dpkg -i cameodb_${VERSION}_amd64.deb

# Start and enable the service
sudo systemctl daemon-reload
sudo systemctl enable cameodb
sudo systemctl start cameodb
```
# Check status
sudo systemctl status cameodb

---

