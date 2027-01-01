# Development Environment

Getting a clean macOS or Linux machine ready to build, test and validate CameoDB.

> Looking for the cluster implementation plan that used to live here? Its two standing
> decisions became [ADR 004](ADR.md) and [ADR 005](ADR.md); the phase checklists are in
> [ROADMAP.md](../ROADMAP.md).

## What you need

| Tool | Why | Required? |
|---|---|---|
| **rustup** | The compiler is pinned in [`rust-toolchain.toml`](../rust-toolchain.toml) (currently 1.99.1); rustup selects it for every `cargo` run inside the repo. Install Rust through rustup, not Homebrew's `rust` formula, which ignores the pin | **Yes** |
| **A C toolchain** | Linking. Xcode Command Line Tools on macOS; `build-essential` or equivalent on Linux | **Yes** |
| `jq` | Every validation and testing script parses JSON with it | **Yes** |
| `curl` | Same. Preinstalled on macOS and most Linux | **Yes** |
| `cargo-audit`, `cargo-deny` | The supply-chain half of `scripts/validate/deps.sh`. **Without them that suite SKIPs both and still reports success** — the gate passes without ever having run | Strongly recommended |
| `openssl` | `scripts/validate/tls.sh` generates a throwaway certificate; the suite skips without it | For TLS validation |
| **Docker** | musl release builds (the container path, which a release requires), and the multi-node compose files | For releases and cluster work |
| `zig`, `cargo-zigbuild` | The no-Docker fallback for musl cross-compilation | Optional |
| `cargo-deb`, `cargo-generate-rpm` | DEB and RPM packages (`scripts/build/build-packages.sh`, `scripts/release/build.sh`) | For releases |
| `syft` | The release SBOM (`scripts/release/sbom.sh`) | For releases |
| **Corporate CA file** | Behind a TLS-inspecting proxy, every Docker build fetching crates or toolchains fails without it. See [Behind a TLS-inspecting proxy](#behind-a-tls-inspecting-proxy) | Behind such a proxy |
| **Python 3.9+** | The `provisioning` and `cluster` suites, one check of `auth`, and `examples/ingest_*.py` | For validation and the examples |

Nothing in the build needs OpenSSL as a *library*: TLS is rustls with the `ring` provider,
so there is nothing to vendor; `ring` compiles its assembly with the C compiler above.

## macOS, from a clean machine

Written against Apple Silicon; the commands are identical on Intel.

```bash
# 1. Compiler and linker
xcode-select --install                     # skip if `xcode-select -p` already prints a path

# 2. Homebrew, if you do not have it
/bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"

# 3. rustup from Homebrew. It is keg-only (it conflicts with the `rust` formula), so put it on
#    PATH yourself, with ~/.cargo/bin for what `cargo install` adds
brew install rustup
echo "export PATH=\"$(brew --prefix rustup)/bin:\$HOME/.cargo/bin:\$PATH\"" >> ~/.zshrc
exec zsh

# 4. The toolchain rust-toolchain.toml pins (run from the repo root)
rustup toolchain install "$(bash -c '. scripts/toolchain.sh && rust_version')" --profile default
rustup show active-toolchain               # 1.99.1-aarch64-apple-darwin (overridden by .../rust-toolchain.toml)
which cargo                                # $(brew --prefix rustup)/bin/cargo, e.g. /opt/homebrew/opt/rustup/bin/cargo

# 5. Everything else. Rust tools come from cargo, not Homebrew
brew install jq openssl
cargo install --locked cargo-audit cargo-deny    # a few minutes; they compile from source

# 6. Optional, for cross-compiling Linux binaries without Docker
brew install zig
cargo install --locked cargo-zigbuild
rustup target add aarch64-unknown-linux-musl x86_64-unknown-linux-musl

# 7. Docker Desktop, if you will build release artifacts or run a cluster
#    https://www.docker.com/products/docker-desktop/

# 8. Release tooling, only on the machine that cuts releases
brew install syft
cargo install --locked cargo-deb cargo-generate-rpm
```

Homebrew installs **rustup**, never the **`rust`** formula. That formula is whatever Rust
Homebrew last shipped (1.100.1 when this was written), and it ignores `rust-toolchain.toml`.
Every local build would then use a different compiler from the Docker builds and the release
binaries. Homebrew's rustup has self-update disabled: `brew upgrade rustup` updates rustup
itself, while the compiler version still comes from the pin. Outside a directory with a
`rust-toolchain.toml`, Homebrew's rustup treats `stable` as the default toolchain even when
none is set, and downloads it the first time any `cargo` or `rustc` command runs there.
`rustup set auto-install disable` stops that download, if you want only the pinned toolchain.

Everything Rust beyond rustup is installed through rustup or cargo: toolchains, targets and
cargo subcommands. A cargo tool then changes version only when you reinstall it, not on the
next `brew upgrade`. `--locked` builds each tool with the dependency versions its authors
released it with. To see what is installed, run `cargo install --list`; to update a tool, run
`cargo install --locked <tool>` again.

The toolchain is installed by its pinned version, read through the same helper the build
scripts use, so these steps never go stale when the pin moves. It runs under `bash -c` because
the helper finds the repo through `BASH_SOURCE`, which is empty when zsh sources it. After a pin
change, re-run that `rustup toolchain install` line. The Docker builds need nothing from you:
they take `RUST_VERSION` from the same file, and `scripts/validate/deps.sh` fails if the
Dockerfile defaults disagree with it.

Without Homebrew, the upstream installer works the same:
`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain none`,
then `source "$HOME/.cargo/env"` instead of the `PATH` line, and the steps from 4 on unchanged.

On the host, rustup and cargo trust the macOS keychain, so a TLS-inspecting proxy needs no
setup for steps 4–8. Only the Docker builds need the CA file.

Behind a TLS-inspecting proxy, do [the CA step](#behind-a-tls-inspecting-proxy) before any
Docker build.

Then check the machine before trusting it:

```bash
./scripts/setup/install-deps.sh
```

It verifies each prerequisite, reports what is missing with the command that installs it, and
runs `cargo check` on the workspace. Anything it calls *optional* is genuinely optional — you can develop,
test and run a node without Docker.

### Behind a TLS-inspecting proxy

A corporate proxy that re-signs HTTPS traffic is trusted by macOS, because IT installs its CA
in the System keychain, but not by a Docker build: the containers carry Debian's CA bundle,
and `cargo fetch` and `rustup target add` fail there with `invalid peer certificate:
UnknownIssuer`. The build accepts the proxy's CA as the `corporate-ca` build secret. That secret
is mounted into the build stage only and never reaches the runtime image.

Find the CA that signs proxied traffic. The last certificate in the chain is the root:

```bash
echo | openssl s_client -connect static.crates.io:443 -servername static.crates.io -showcerts 2>/dev/null \
  | grep -E '^ *[0-9]+ s:|i:'
#  0 s:/CN=static.crates.io
#    i:/CN=Example Corp Forward Trust CA      <- not a public CA: the traffic is intercepted
#  1 s:/CN=Example Corp Forward Trust CA
#    i:/CN=Example Corp Root CA
```

If the issuer is a public CA such as Let's Encrypt or DigiCert, nothing intercepts the traffic
and you can skip this section. Otherwise, export the root and any intermediates from the
System keychain. Use the keychain copies, not the ones the network presents.
`find-certificate -c` matches a substring, so check the result:

```bash
out=$(mktemp)
for cn in "Example Corp Root CA" "Example Corp Forward Trust CA"; do
  security find-certificate -a -c "$cn" -p /Library/Keychains/System.keychain >> "$out"
done
grep -c BEGIN "$out"                                    # one per CA you named
for h in static.crates.io index.crates.io github.com deb.debian.org registry-1.docker.io; do
  printf '%s: ' "$h"
  echo | openssl s_client -connect "$h:443" -servername "$h" -CAfile "$out" 2>/dev/null \
    | grep -m1 'Verify return code'                     # 0 (ok) for every host
done
sudo mkdir -p /usr/local/share/ca-certificates
sudo install -m 0644 "$out" /usr/local/share/ca-certificates/corporate-ca.crt
```

The file may hold several certificates; the Dockerfiles append all of it to the container's
bundle. Where it is read:

| Build | Reads the CA from |
|---|---|
| `scripts/build/docker-push.sh`, `build-musl.sh`, `build-packages.sh`, `scripts/validate/cluster.sh` | `CAMEODB_CA_CERT`, defaulting to `/usr/local/share/ca-certificates/corporate-ca.crt`. Skipped when the file is missing or empty |
| `docker compose build` (`docker/docker-compose*.yml`) | `CAMEODB_CA_CERT` **only**: the default is `/dev/null`, so the CA is not used unless you set the variable |

So that the compose builds also get the CA, add this to `~/.zshrc`:

```bash
export CAMEODB_CA_CERT=/usr/local/share/ca-certificates/corporate-ca.crt
```

`scripts/validate/*` ignores the other `CAMEODB_*` variables set in your shell, but keeps this one.
When the proxy's CA is renewed, export it to a **new file name** and point `CAMEODB_CA_CERT` there:
`build-musl.sh`, the cluster suite and the compose files pass the path as a build argument, so a new one
rebuilds the layer that installs the CA, and the old name would not. `docker-push.sh` and
`build-packages.sh` do not pass it: clear their cache with `docker buildx prune --builder cameo-builder`.

## Linux, from a clean machine

```bash
sudo apt-get update && sudo apt-get install -y build-essential pkg-config jq curl openssl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain none
source "$HOME/.cargo/env"
rustup toolchain install "$(bash -c '. scripts/toolchain.sh && rust_version')" --profile default
cargo install --locked cargo-audit cargo-deny
./scripts/setup/install-deps.sh
```

Substitute `dnf`/`yum`/`pacman` as appropriate; `install-deps.sh` recognises all four.

## Build, test, validate

```bash
cargo build --release            # target/release/cameodb, plus the bundled client
cargo test --workspace           # unit tests and the integration suites
./scripts/validate/all.sh        # the gate: deps, unit, posture, auth, provisioning, tls, remote-sources, artifact
```

`validate/all.sh` builds a release binary and drives a real node — expect a few minutes on a
first run. Read its summary rather than only its exit code: a suite that **SKIPs** is a check
that did not run, and the most common cause is a missing `cargo-audit` or `cargo-deny`.

Run a subset by name, or a suite on its own:

```bash
./scripts/validate/all.sh posture tls    # named suites only
./scripts/validate/auth.sh               # ~111 checks against a live node with real keys
CAMEODB_BIN=/path/to/cameodb ./scripts/validate/all.sh   # test a binary you did not just build
```

What each suite proves, and why none of them could be a unit test, is tabulated in
[scripts/validate/README.md](../scripts/validate/README.md).

## Running a node

```bash
cargo run --release --bin cameodb                      # ./cameodb.toml, or built-in defaults
cargo run --release --bin cameodb -- -c path/to.toml   # explicit config
./target/release/cameodb generate-config > cameodb.toml   # --profile internal|external
./target/release/cameodb check-config -c cameodb.toml  # posture report, no server started
```

Config resolution, highest precedence first: command-line options, `CAMEODB_*` environment
variables, the config file, then defaults. The file itself is found via `-c`, then
`CAMEODB_CONFIG`, then `./cameodb.toml`, `./cameodb.yaml`, `./cameodb.yml`,
`./config/cameodb.toml`, `./config/cameodb.yaml`, `/etc/cameodb/cameodb.toml`,
`/etc/cameodb/config.toml`.

Then, in another shell:

```bash
./scripts/ops/health-check.sh        # health and a search; writes one document to index `healthcheck`
./examples/data/sample-data.sh       # 100 sample documents
cargo run --release --bin cameodb -- client health
```

Full settings reference: [CONFIGURATION.md](CONFIGURATION.md). Endpoint reference:
[API_REFERENCE.md](API_REFERENCE.md).

### `cameodb` on your PATH

Homebrew's `bin` is already on your `PATH`: `/opt/homebrew/bin` on Apple Silicon,
`/usr/local/bin` on Intel. A link there makes the binary you build the `cameodb` that every
shell finds:

```bash
cargo build --release
ln -sf "$PWD/target/release/cameodb" "$(brew --prefix)/bin/cameodb"   # from the repo root
which cameodb && cameodb --version
```

The link follows the build. Every `cargo build --release` updates what it points to, so there is
nothing to reinstall. `cargo clean` leaves it pointing at nothing until the next build.
Homebrew does not manage the file, so `brew upgrade` and `brew cleanup` leave it alone.
`rm "$(brew --prefix)/bin/cameodb"` removes it. The Homebrew formula puts its own link at that same
path: to have a release installed and run as a service instead, remove yours first, then see
[DEPLOYMENT.md](DEPLOYMENT.md#-macos-homebrew).

## Where macOS differs from where it runs

Your development machine cannot exercise several things production depends on. Knowing which
saves a day of chasing a difference that is not a bug:

- **Core pinning is a no-op.** macOS exposes no thread-affinity API, so `core_affinity` fails
  silently and `/_admin/workers` reports every worker unpinned. Stage 1/2d/2e behaviour has
  to be validated on Linux — see the ROADMAP note recording exactly that.
- **jemalloc is not used.** It is gated to `target_env = "musl"` and Linux-gnu, and the
  `#[global_allocator]` is `#[cfg(target_os = "linux")]`. macOS builds use the system
  allocator, so `/_admin/memory` reports no jemalloc block and the `JEMALLOC_SYS_WITH_LG_PAGE`
  pin in `.cargo/config.toml` is inert here. (That matters on Apple Silicon, whose 16 KiB
  pages would otherwise collide with a jemalloc compiled for 4 KiB.)
- **Static musl binaries cannot be produced natively.** Use Docker or zigbuild; see below.
- **`scripts/validate/artifact.sh` SKIPs** without a Linux binary under `target/`, and needs
  `readelf` or Docker to inspect one.

## Cross-compiling Linux binaries

```bash
./scripts/build/build-musl.sh                  # release, this machine's architecture
./scripts/build/build-musl.sh release x86_64
./scripts/build/build-musl.sh release aarch64
./scripts/build/build-musl.sh release both
./scripts/validate/artifact.sh target/aarch64-unknown-linux-musl/release/cameodb
```

The script prefers a Linux container matching the target architecture, falling back to
`cargo-zigbuild` when Docker is unavailable or with `BUILD_WITH=zig`. **The two paths do not
produce the same artifact** — zig's linker does not advertise `-static-pie`, so the binary is
static but not position-independent. Prefer the container path for anything you ship.

On Apple Silicon, `aarch64` builds in a native container and `x86_64` builds under emulation,
which is markedly slower. Build the architecture you are testing and leave `both` for release
day. Full detail, including the `AR`/`RANLIB` trap when invoking `cargo zigbuild` by hand, is
in [BUILDING.md](BUILDING.md).

## Workspace layout

| Crate | Contents |
|---|---|
| `crates/server` | The `cameodb` binary: HTTP, MCP, orchestrator, auth, config. Binary-only, so its `tests/` drive the built binary as a subprocess. Its two web pages are in `studio/` and `console/`, with what they share in `ui/`: plain HTML, CSS and JavaScript compiled in with no build step of its own, so rebuild to see a change. Studio's can also be tried on a node that runs, with `cameodb studio pull`, `push` and `reset` |
| `crates/client` | The `CameoClient` SDK, and the `cameodb client` CLI |
| `crates/storage` | The redb + tantivy hybrid store |
| `crates/cluster` | Consistent-hash ring, identity, membership |
| `crates/mcp` | The MCP protocol layer. Deliberately holds no deployment policy — the server crate supplies authorization, rate limiting and audit through trait hooks |
| `crates/bench` | `cameodb-bench`, the load harness — closed-loop and open-loop. Not shipped |

## Common tasks

| Task | Command |
|---|---|
| Fast type-check | `cargo check --workspace` |
| Lint as the gate does | `cargo clippy --workspace --all-targets -- -D warnings` |
| Format | `cargo fmt --all` |
| One test by name | `cargo test -p server --bin cameodb <substring>` |
| Integration suite only | `cargo test -p server --test audit_trail` |
| Log level | `RUST_LOG=debug cargo run --bin cameodb` |
| Audit trail only | `RUST_LOG=warn,cameodb::audit=info` |
| Benchmark, closed loop | `cargo run --release -p bench -- --mode write --concurrency 64` |
| Benchmark, open loop | `cargo run --release -p bench -- --mode search --rate 5000` |
| Find the capacity knee | `cargo run --release -p bench -- --mode search --rate-steps 2000,4000,8000,16000` |
| What scripts exist | [scripts/README.md](../scripts/README.md) |

## Benchmarking

Two load models, and they answer different questions.

`--concurrency N` is **closed-loop**: N workers each hold one request open and issue the next
only when the last is answered. It measures service time at a fixed concurrency. The
performance figures in `ROADMAP.md` were taken this way unless they say open-loop, so runs are
comparable to those only at equal concurrency. A saturated node shows up as rising latency, never as a queue, because the
harness stops offering load exactly when the node stops keeping up.

`--rate N` is **open-loop**: requests are offered on a schedule that does not wait for answers,
so the queue is allowed to grow and that growth is the measurement. Use it for anything phrased
as an arrival rate — "can this node take 8,000 searches a second", overload and shedding
behaviour, or any change whose benefit depends on several requests being in flight at once.

Read the verdict line before the numbers. The harness spins to hit sub-millisecond arrival
times, so it reserves a core, and a run against a node on the same machine is a run where the
two compete — which the tool detects and says. A step that reports `INVALID as a statement about
the node` measured this harness, not CameoDB: lower the rate, or move the generator off-box.

Latency is reported twice in open-loop mode. `service` is sent-to-answered; `total` is
intended-send-to-answered and is the one an SLA is written against. Where they diverge, the gap
is queueing — including any the harness itself introduced, which is what `harness lag` isolates.

## Troubleshooting

**`feature edition2024 is required` / errors parsing `Cargo.toml`** — `cargo` is not
rustup's. Usually it is Homebrew's `rust` formula, or a system Rust earlier on `PATH`, and it
ignores `rust-toolchain.toml`. `which cargo` should print `$(brew --prefix rustup)/bin/cargo` with
Homebrew's rustup, or `~/.cargo/bin/cargo` with rustup's own installer. If it doesn't,
`brew uninstall rust` and check that this folder comes first on your `PATH`.

**`toolchain '1.x.y-…' is not installed`** — the pin moved since you last built. Run
`rustup toolchain install "$(bash -c '. scripts/toolchain.sh && rust_version')"`, then
`rustup toolchain uninstall` the old one if you like.

**`invalid peer certificate: UnknownIssuer` during a Docker build** — a TLS-inspecting proxy,
and the build has no CA for it. See [Behind a TLS-inspecting proxy](#behind-a-tls-inspecting-proxy).
With `docker compose build`, check `CAMEODB_CA_CERT` is set: compose has no default path.

**`linker 'cc' not found`** on macOS — Xcode Command Line Tools are missing.
`xcode-select --install`.

**`undefined symbol: mallocx` / `mallctl`** when cross-compiling — you invoked
`cargo zigbuild` directly without `AR="zig ar"` and `RANLIB="zig ranlib"`. Use
`build-musl.sh`, which sets both. The full explanation is in [BUILDING.md](BUILDING.md).

**`validate/all.sh` says all checks passed but reports SKIPs** — read the SKIP lines. The
usual pair is `cargo audit` and `cargo deny`, and until they are installed nothing has
checked your dependencies for advisories or licence violations.

**Tests fail on ports** — the integration suites bind ephemeral ports and start real nodes.
A previous run killed mid-test can leave a `cameodb` process holding a data directory:
`pkill -f 'target/debug/cameodb'`.

**Builds feel slow** — `.cargo/config.toml` sets `jobs = 8`. On a machine with more cores,
raise it or remove the line to use the default.
