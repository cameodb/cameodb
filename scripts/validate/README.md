# Validation suite

Verification for CameoDB. CI runs `deps` and `unit` on every push and pull request to
`develop` and `main`; the other suites run by hand, before a release or after a change to
configuration, TLS, limits, or dependencies.

```bash
cargo build --release          # or export CAMEODB_BIN=/path/to/cameodb
scripts/validate/all.sh        # everything
scripts/validate/all.sh posture tls
```

Each suite exits non-zero on failure and prints a `PASS`/`FAIL` line per check, so the
output of a run is the evidence. Paste the summary into `RELEASE-CHECKLIST.md`.

Before any suite runs, `all.sh` refuses a binary whose `--version` reports
`+fault-injection` — a build carrying the panic-test seams, including an unauthenticated
`/__fault/panic` route. Every suite here would pass against one and the run would be
recorded as a validation of the product. The panic smoke test builds into
`target/panic-smoke/` so it cannot land on `target/release/cameodb` by accident; this is
the check for when one arrives some other way.

| Suite | What it proves | Why it cannot be a unit test |
|-------|----------------|------------------------------|
| `deps` | fmt, clippy (`-D warnings`), `cargo audit`, `cargo deny`, advisory exceptions still in date | Needs the real dependency graph and the current advisory database |
| `unit` | `cargo test --workspace` | — |
| `posture` | Body limits, request timeout, concurrency shedding, health exemption, CORS headers, admin gating, preset rejections, `keygen` and the `[security]` section it prints | Only fails in a real HTTP stack: a limit that covers some handlers, a guard that starves liveness, a timeout never wired into the router |
| `auth` | Every route refuses an anonymous caller; each role reaches exactly its capabilities; index scopes hold, both when an index is named and when one is listed; MCP tools, the tool catalogue and sessions are held to the key that called them; keygen writes key and hash files at 0600 and refuses to overwrite either; health tells an anonymous caller less; an unauthenticated flood does not shed authenticated requests; no key reaches a log line; the bundled client authenticates from a flag, a file or the environment and refuses to carry a key over plaintext to another host | The route table is decided in unit tests. This proves the decision is *in the request path*, in the right place in the layer stack — a middleware that is correct but mounted in the wrong order passes every unit test there is |
| `provisioning` | Keys minted, listed and revoked through `/_keys` and the bundled client for users and agents with no tenant — the key alone on stdout, `--key-out` at 0600; a hand-written users file loaded and a file dropped into `keys.d` picked up without a reload; a company tenant beside individuals, one index shared; a partner provisioner held to its `allowed_tenants`; revocation at once; everything surviving a restart; no minted key in the log, the managed files or the config | The store, loader and gate are unit-tested against files and rings. This runs what a provisioning service does against a real node, through the files the node writes and reads back |
| `tls` | HTTPS actually serves; bad certificates fail before the banner; the TLS listener drains on shutdown | TLS shipped broken because nothing ever bound a socket — rustls panicked at first use |
| `remote-sources` | The client's outbound HTTPS works against real hosts and still verifies certificates | Trust stores differ per target: macOS Keychain, Linux `/etc/ssl/certs`, musl containers need `ca-certificates` |
| `provisioning-linux` (opt-in) | The same provisioning on a real DEB install under systemd, in a container for the Docker host's own architecture (arm64 on Apple Silicon): the folders the postinst creates and their owners; the `ProtectSystem` sandbox letting the node write `keys.d` and nothing else under `/etc`; the files the node writes are owner-only; a dropped file picked up by the inotify watcher; `systemctl restart` and `reload`; reinstalling over a node holding managed keys; no minted key in `/etc`, the logs or the journal; purge. Needs a `.deb` from `scripts/build/build-packages.sh` | The packaged unit, folder permissions and the sandbox exist only in an installed node |
| `package-upgrade` (opt-in) | This build's DEB and RPM installed over those of an earlier release, under systemd, named by `OLD_DIR` and `NEW_DIR`: over a running node with the shipped configuration, over one whose operator turned keys on, and over a stopped one with `check-config` and `migrate`, as DEPLOYMENT recommends. The service runs the new binary, is still enabled and gets the time it needs to stop; an edited configuration is as it was and the node still asks for keys; every document is there | The package managers decide what happens to an edited configuration, by a flag in the new package and only when the shipped file has changed between the two. Reinstalling one package, as `provisioning-linux` does, never gets there |
| `cluster` (opt-in) | Three nodes in Docker, or as many as `CLUSTER_SIZE` says: two of three, the third never started, hold each other's shards within seconds (OB26); with two configured nodes holding documents, a third started empty is refused and stops, and the two keep their ring, every document, and one version of each when rewritten (V1); started together they find each other and agree on one ring, and a node started before its seeds joins once they are up; a node whose peers all went away finds them again when they return at other addresses (AA15); new-index writes and index deletes on every node at once leave every node answering; new indexes minted on every node at once (by single and by bulk writes), one new index written through every node at the same moment, and bulk writes sent through every node at once, are neither refused nor stalled, and each contested index is minted by exactly one node; a schema with ghost fields declared through one node is held at one thumbprint by every node, and writes through each feed them; counted values, a grep, a sort on a json path and a term regex over documents written through every node are merged through every node; two nodes restarted together rejoin, converge and serve, and no committed document is lost; min and max over documents spread across the nodes are merged through every node; with one node frozen (`docker pause`) the others keep answering, and once it resumes the ring converges, every node serves and nothing is lost; node3's data directory started under another hostname comes back as node3 — its id, its documents, three nodes counted — and a member restarted afterwards finds it (V13); no panic. Prints `METRIC` lines — storm latency and timeouts, latency while a peer is frozen and whether health noticed, time to converge, peer-loss and connection counts — to compare across builds | Formation, gossip and the cross-node actor asks exist only between processes that reach each other over libp2p |
| `artifact` | A Linux release binary has no interpreter and no `NEEDED` entries, is hardened as intended, and starts | Every property here is silently droppable — rustc falls back from `-static-pie` to `-static` with a warning when the linker refuses it, and `cargo zigbuild` triggers exactly that. Passing the flag and having the property are different claims, and only the second one ships |

## Windows

The bash suites do not run on Windows. `windows.ps1` (PowerShell 5.1 or later) is the part that has to be
answered there, against `target\release\cameodb.exe`: a node starts and answers health on the
shipped config; one process per data directory — a second node, `compact` and `unlock` refused
while a node holds it, a Ctrl+C stop removing the owner record, a killed node's record taken over,
another host's record refused until `unlock`; optionally, with `-DockerImage`, the same directory against a Linux
container on Docker Desktop, both ways round (not part of a release check); and `remote-sources` against the Windows certificate
store. It is normally run by `scripts\build\windows-release.ps1`, which builds first.

```powershell
.\scripts\validate\windows.ps1
.\scripts\validate\windows.ps1 -Suite data-dir
```

The Rust integration tests of the data-directory lock check the clean-stop record on Unix only:
Windows has no SIGTERM to send a test's child, so that one is checked here with a console Ctrl+C.

## Cluster suite

Not in the default run: it builds a Docker image from the repo (or uses `CLUSTER_IMAGE`) and
takes about ten minutes. Run it after any change to the swarm, the coordinator, the
orchestrator's cross-node paths, or the kameo / libp2p versions, with two, three and four nodes:
two is the smallest cluster, where a lost peer is the only one, and four a common small one. Two
sizes can run beside each other, each with its own `CLUSTER_PORT_BASE`.

```bash
scripts/validate/all.sh cluster
CLUSTER_SIZE=2 scripts/validate/cluster.sh
CLUSTER_SIZE=4 scripts/validate/cluster.sh
CLUSTER_IMAGE=cameodb:pre scripts/validate/cluster.sh    # compare an older image
```

`PASS`/`FAIL` lines are properties that must hold. `METRIC` lines are measurements with no
verdict; paste them next to the build they came from, because the cluster work is judged by
how they move.

## Per-target runs

`remote-sources` is the one suite whose result does not transfer between platforms. Run it
on each target you ship — including inside the musl container — because the trust store,
not the TLS code, is what varies:

```bash
docker run --rm -v "$PWD:/src" -w /src <builder-image> \
    env CAMEODB_BIN=/src/target/x86_64-unknown-linux-musl/release/cameodb \
    scripts/validate/remote-sources.sh
```

The builder image has no `curl`: run as root inside a container (the default above), the suite
installs `curl` and `ca-certificates` with `apt-get` or `apk` when they are missing. It never
installs on a host, and when `curl` is still missing it fails rather than skipping, since without
it the network check cannot tell "no network" from "no tool".

Behind a TLS-inspecting proxy the corporate CA must be in the OS trust store. That was
also true of the previous native-tls stack; nothing about the requirement changed when the
client moved to rustls.

## Environment

Other `CAMEODB_*` variables in your shell are dropped when a suite starts, and named on stderr.

| Variable | Effect |
|----------|--------|
| `CAMEODB_CA_CERT` | CA certificate the cluster suite gives the image build (kept) |
| `CAMEODB_BIN` | Binary under test (default: `target/release/cameodb`, then `target/debug/cameodb`) |
| `POSTURE_PORT` / `TLS_PORT` / `AUTH_PORT` / `PROVISIONING_PORT` / `AUTH_SOURCE_PORT` | Ports for the probe servers (default 19490 / 19491 / 19492 / 19493 / 19494) |
| `CLUSTER_IMAGE` | Image for the cluster suite (default: build `cameodb:validate` from the repo) |
| `CLUSTER_SIZE` | Nodes in the cluster, 2 to 9 (default 3). The last one is the node that is refused, frozen and moved |
| `CLUSTER_PORT_BASE` | First of the HTTP ports the cluster publishes on 127.0.0.1, one per node (default 19481) |
| `CLUSTER_STORM_SECS`, `CLUSTER_STORM_WRITERS`, `CLUSTER_STORM_DELETERS` | Storm length and load per node (default 60 s, 2, 1) |
| `CLUSTER_FORM_ROUNDS`, `CLUSTER_FORM_SECS` | Fresh-start formation rounds, and how long each may take to converge (default 3, 60) |
| `CLUSTER_FORM_FREEZE_AT` | When the last node is paused while the cluster forms, in seconds after the start; one round for each (default `0.12 0.15 0.18`) |
| `CLUSTER_PEER_DOWN_SECS` | How long the nodes may take to hold each other's shards with the last one down (default 8, under the 10 s pull there was until 0.3.10) |
| `CLUSTER_IDLE_SECS`, `CLUSTER_RESTART_ROUNDS`, `CLUSTER_FREEZE_SECS` | Idle wait before the second probe, restart rounds, how long the last node stays frozen (default 60, 3, 60) |
| `CLUSTER_CROSS_SECS`, `CLUSTER_CROSS_WRITERS` | Length of each cross-node load and writers per node (default 20 s, 2) |
| `CLUSTER_SAMEMINT_ROUNDS` | Indexes written through every node at the same moment, one per round (default 20) |
| `CLUSTER_NODE_ENV` | Extra `KEY=VALUE` settings for every node, space-separated — e.g. `CAMEODB_CLUSTER_PING_INTERVAL_SECS=5` to compare settings without a rebuild |
| `CLUSTER_KEEP` | Keep the scratch directory — compose file, data, node logs — even on a clean run |
| `REMOTE_SOURCE_1`, `REMOTE_SOURCE_2` | Override the fetched URLs for an offline network |
| `BADSSL_URL` | Host used for the certificate-rejection check |
