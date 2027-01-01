# Release checklist

CI runs `deps.sh` and `cargo test --workspace` on every push and pull request to `develop`
and `main`, and on `main` also the tests on macOS and the Windows build. The other suites,
the cluster, the upgrade and the benchmarks run by hand, and this file is the record of them — copy the
template to the bottom of this document, fill it in per release, and commit it. An empty
box is a question that has not been answered, not a formality.

## Procedure

1. **Set the version.** Every crate under `crates/` carries its own `version`, and the
   internal path dependencies pin it too. `bump.sh` changes both in each manifest, refreshes
   the workspace members in `Cargo.lock`, and updates the two docs that name the version
   (`docs/ARCHITECTURE.md`, and the MSI file name in `docs/DEPLOYMENT.md`); it refuses a
   version that is not newer and checks that all six manifests agree afterwards.
   ```bash
   scripts/release/bump.sh 0.3.8
   ```
   Confirm with `cargo run --bin cameodb -- --version`, which reads `CARGO_PKG_VERSION` and is
   the only place the number is observable at runtime. It also appends `+fault-injection` on a
   build carrying the panic-test seams, which is not something to ship — see step 4.
2. **Move `[Unreleased]` to the new version in `CHANGELOG.md`**, dated, with a fresh empty
   `[Unreleased]` above it.
3. **Build and describe every target you intend to ship.**
   ```bash
   scripts/release/release.sh --stage build,sbom
   ```
   Stages artifacts under `dist/<version>/` and reads the version from the manifests, so the
   filenames cannot disagree with what the binary reports. Docker must be running: the
   zigbuild path cannot produce a static-pie binary and `build.sh` refuses to use it for a
   release. See [scripts/release/README.md](scripts/release/README.md).
4. **Run the validation suite** on the host build.
   ```bash
   scripts/validate/all.sh
   ```
   It reads `target/release/cameodb` and does not rebuild it, so what gets validated is whatever
   was last built there — which is why the order of steps 3 and 4 matters. It now refuses a
   binary reporting `+fault-injection` before any suite runs, rather than validating one and
   recording the pass; if that fires, `cargo build --release` and run it again.
5. **Run `remote-sources` on every other target.** It is the only suite whose result does
   not transfer between platforms — the trust store differs (macOS Keychain, Linux
   `/etc/ssl/certs`, musl containers need `ca-certificates`). See
   [scripts/validate/README.md](scripts/validate/README.md).

   Then install the staged packages over the last release's, which is what users do:
   ```bash
   OLD_DIR=dist/0.3.11/linux NEW_DIR=dist/0.4.0/linux scripts/validate/all.sh package-upgrade
   ```
6. **Review the advisory exceptions.** `deps.sh` fails once a `review-by` date in
   `deny.toml` has passed. Renewing one means checking for an upstream fix first, not
   moving the date.
7. **Confirm the posture of the configs you ship or document.** `build-mac-package.sh` checks the
   Homebrew one, `crates/server/macos/cameodb.toml`. Two more matter: the example
   in the repo root, and `crates/server/cameodb.toml`, which is what both the DEB and the RPM
   install to `/etc/cameodb/cameodb.toml`.
   ```bash
   cameodb check-config -c cameodb.example.toml --allow-unauthenticated
   cameodb check-config -c crates/server/cameodb.toml --allow-unauthenticated
   ```
   Both ship `profile = "internal"` on `0.0.0.0` with `[security] enabled = false`, which the
   check fails without that flag — correctly, since such a node is open to anyone who can reach
   the port. The flag records that the shipped default is deliberate; drop it and read the
   failure if you are considering changing that default. Everything else it reports still has to
   be reviewed.
8. **Build and verify Windows on the Windows machine** and copy the result into the staging
   tree, which is where the sign stage will look for it. One command covers the Windows half of
   steps 3–5 and this one: preflight, build, `cargo test --workspace`, `scripts\validate\windows.ps1`
   (smoke, one process per data directory, `remote-sources`) and the MSI. Paste its stage summary
   into the release record; the log is `dist\<version>\windows-verify\verify-<commit>.log`, beside
   `verify.json`, which `release.sh --stage build` checks against the staged files.
   ```powershell
   .\scripts\build\windows-release.ps1
   ```
   Turn off sleep first (`powercfg /change standby-timeout-ac 0`): the run takes half an hour or more,
   and a machine that sleeps in it fails the tests that wait for a node. `-DockerImage` is optional
   and not part of a release: it adds Linux-container checks on a Windows folder, which are not needed
   to ship. The result goes here:
   ```
   dist/<version>/windows/cameodb.exe
   ```
   Copy the version sidecar with it — `cameodb.exe --version > cameodb.exe.version` — and re-run
   `--stage build` to have it checked. Nothing on macOS can otherwise tell which build that .exe
   is, and it is the one artifact this pipeline does not produce itself: a stale exe, or one left
   by a `cargo test` in `target\release\` on that machine, is caught only here. Without the
   sidecar the build stage says so and carries on.
9. **Sign, checksum and publish.** Signing verifies each signature against the published
   public key as it goes; publishing is a dry run until `--commit`.
   ```bash
   scripts/release/release.sh --stage sign
   scripts/release/publish.sh              # review the add/replace report
   scripts/release/publish.sh --commit
   ```
10. **Commit the web project, then the Homebrew tap.** `publish.sh` only copies files; the
    `cameodb-web` and `homebrew-tap` checkouts are left dirty for review. Push the tap once
    `dl.cameodb.com` serves the new archive, then check it: `brew update && brew upgrade cameodb`.
11. **Record the outcome below**, including anything skipped and why.
12. **Test this release's compatibility, and record the result.** Generate a shard with the
    release build itself, from a worktree at the release commit, using the generator in
    `crates/storage/tests/fixtures/compat/v0.3.9/generate.rs` (adjusted to that commit's
    `StorageConfig`), and open it with `compat_fixture_test`, as the procedure in that
    directory's README describes. The shard is evidence for this run only: an index structure is
    not committed, so discard it afterwards. Note in the release record below what was tested and
    the result, and say that the shard is not in the repository.

## Known gaps carried into every release

These are accepted, not fixed. They belong in release notes as much as here.

- **Authentication is off by default.** A node with `[security] enabled = false` serves every
  HTTP and MCP endpoint to whoever can reach the port, `/_admin/*` included. That is a
  supported configuration for `local` and a warning for `internal`; `external` refuses to
  start without keys. Enabling it is one `cameodb keygen` and one stanza.
- **An OAuth refresh token stays usable after use.** Nothing is stored, so a refresh is not
  rotated or revoked on its own: a leaked one works until `approval_max_age_secs` (90 days by
  default) from the user's approval, or until the key behind it is revoked. The token is
  `read`-only and `/mcp`-only.
- **A key change through `/_keys` or `/_tenants` reaches only the node that took it.** On a
  cluster, mint and revoke on each node, or use key files distributed to every node (R3 is not
  built). Keys in the config itself are still read at startup and on reload
  (`POST /_admin/keys/reload`, SIGHUP, or a changed included file). There is no lockout or
  throttle on failed authentication (against a 256-bit key it buys nothing and is itself a DoS
  lever — refusals are counted and logged instead).
- **Delete by query has no version check.** It deletes what matched at each shard's last
  commit: a document written since is not deleted, and one updated since is deleted by its id
  even if it no longer matches.
- **A cluster keeps one copy of each document, and cannot grow once it holds an index.** Each
  shard lives on one node, so a node lost with its disks takes its shards' documents with it;
  back up each node's data directories. A node the cluster has never known is refused while an
  index exists (documents do not move between nodes yet), and a node that is gone for good stays
  on every ring and in health: a cluster grows, or replaces a node's disks, only before its first
  index. A node whose disks move to another machine rejoins as itself.
- **Cluster peers are trusted by the PSK, not by API keys.** `allowed_indexes` is enforced at
  the HTTP/MCP ingress, where identity exists; it is not a defense against a compromised
  cluster member.
- **Cluster PSK has no rotation path.** Changing it requires stopping every node.
- **The audit trail is off by default, and is not tamper-evident.** With
  `[security.audit] enabled = false` a node keeps no record of who read what. Turned on, it
  is a file the node writes — nothing signs or chains the records, so ship it off the node if
  it needs to survive the node.
- **Two advisories are ignored** (`deny.toml`), review-by 2027-03-31: `paste`
  (RUSTSEC-2024-0436, a finished proc-macro, through libp2p's interface watcher) and `chrono`
  (RUSTSEC-2026-0543, unmaintained with no vulnerability reported, replaced in 0.4.x by
  ROADMAP CH13).
- **kameo comes from its repository, not crates.io**, pinned to commit `1b6bffb`: its libp2p 0.57
  move is not released. A build fetches it from GitHub, and `deny.toml` allows that one git
  source. Back to crates.io when kameo releases it.

---

## Template

```
## vX.Y.Z — YYYY-MM-DD

Commit: <sha>
Built targets: <list>

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           |  |  |  |  |
| unit           |  |  |  |  |
| posture        |  |  |  |  |
| auth           |  |  |  |  |
| tls            |  |  |  |  |
| remote-sources |  |  |  |  |
| artifact       |  |  |  |  |

Advisory exceptions reviewed: <ids and their review-by dates>
Skipped checks and why:
Known gaps acknowledged: yes / no
Signed off by:
```

---

## History

<!-- Newest first. Append a filled-in template per release. -->

## v0.4.0 — 2026-12-29

Prepared on 2026-12-28, Windows on 2026-12-29. The code checked is `77df240`, on Windows `0ad8731`. The
commits between them change the package suite (`a3e2ab0`), tests (`b070ce6`, `4228e65`, `2d582d2`,
`0ad8731`), documents and, for Windows alone, how it is built: the main thread's stack is 8 MiB, and
the page files compiled in keep their line ends (`4228e65`). Scope and state: ROADMAP, "Left before
0.4.0".

- `scripts/validate/deps.sh`: PASS, 9/9 (fmt, clippy, audit, deny). Two advisory exceptions, both
  review-by 2027-03-31: RUSTSEC-2024-0436 and RUSTSEC-2026-0543. rustc 1.99.1 in the tree and both
  Dockerfiles.
- Host suites (macOS) on a release build: unit PASS (`cargo test --workspace`), posture 47, auth 118,
  provisioning 162, tls 9, remote-sources 5, none failed or skipped. To run again at the release build.
- `artifact` on both musl builds: x86_64 9/9; aarch64 8, one skipped (not position independent).
- `provisioning-linux`: 40/40 with an arm64 DEB of this code.
- `package-upgrade`, 0.3.11 to packages of this code numbered 0.4.0 in a scratch copy, x86_64: DEB
  57/57, RPM 57/57, the 150 s stop timeout among the checks. To run again on the staged packages.
- `scripts/validate/cluster.sh` on an image built from this code: two nodes 81, two skipped (they need
  three nodes); three nodes 89; four nodes 89; none failed.
- Data of the 0.3.11 image opened by this code: after a stop, after a kill under load (83,740
  acknowledged documents, none lost), and by a cluster upgraded one node at a time.
- Benchmark against the 0.3.11 image: CHANGELOG, "Performance".
- `check-config --allow-unauthenticated`: OK on the root example (four warnings),
  `crates/server/cameodb.toml`, `crates/server/windows/cameodb.toml` and `docker/cameodb-docker.toml`
  (three each, accepted for `internal`).
- CI on cameodb/cameodb: green at `e371060`. It failed once in the cycle, at `398649a`, on a test that
  read a counter too early; fixed in `b070ce6`.
- Windows dry runs, still numbered 0.3.11, on HPENVY, native, with `windows-release.ps1`, 2026-12-29:
  - `0ad8731`, the last: preflight, build, validate (39/39) and msi PASS; `cargo test --workspace` 1,945
    passed, two failed, one ignored (a measurement). The two are nodes of the `studio` suite that did
    not answer within 30 s because the notebook went to sleep; that suite run again: 5/5, five times.
  - `4228e65`: all five stages PASS, 1,938 passed. `2d582d2` then made nine more tests run on Windows,
    six of them of a crash (`quick_repair`, the durability barrier, the replay); all nine pass.
  - Found on the way: the page files compiled in had Windows line ends, so Studio's fingerprint was not
    that of a node built elsewhere (`4228e65`). And in the tests or the debug build alone: the client's
    commands overflowed the 1 MiB main stack, tests copied a redb file that was open, one read a script
    with Windows line ends (`4228e65`), and one did not take the steps a node takes while a refused dial
    is slow (`0ad8731`).
  - To run again at 0.4.0, all five stages in one run: the exe and MSI of these carry 0.3.11 and are not
    to be staged.

On the staged files, built from the release commit `50fc663`, 2026-12-29:

- `deps`: 9/9; both advisory exceptions stand, review-by 2027-03-31. `cargo test --workspace`: 1,956 passed.
- Host suites on `mac/cameodb`: posture 47, auth 118, provisioning 162, tls 9, remote-sources 5, none
  failed or skipped. `remote-sources` with `linux/cameodb` in a Debian container: 5/5.
- `artifact` on the x86_64 musl build: 9/9. The aarch64 file in `target/` was still 0.3.11 and is not
  part of this release.
- `package-upgrade`, 0.3.11 to the staged DEB and RPM: 114/114, 57 each.
- `provisioning-linux` with the staged x86_64 DEB: 40/40, from a copy of the script that names its
  image by `PLATFORM`; the script itself names it by the Docker host, and so cannot run another
  platform's package.
- `check-config --allow-unauthenticated`: OK on the four configs, warnings as above.
- Compatibility tested, shard not in the repo: a shard written by the storage crate at `50fc663`, left
  as a killed process leaves it, was opened by `compat_fixture_test`: all four tests pass, the three
  there are and one for this shard.
- CI: green at the second attempt. The first failed on
  `a_first_boot_budgets_every_shard_as_one_of_all`: the test starts a node again in the same process,
  and a warm-up thread of the stopped one could still hold a shard's file. A thread held back 20 ms
  fails it every time. A restarted service is a new process and is not affected. To be fixed in the
  test after the release; it can fail a Windows run the same way.

Windows, `windows-release.ps1` on HPENVY at `50fc663`, clean tree, one run, 2026-12-29: preflight, build,
test, validate and msi PASS. `cargo test --workspace` 1,947 passed, none failed, one ignored (a
measurement); validate 39/39. The files copied to the Mac pass the checks of the build stage: the hashes of
`verify.json` are those of the exe and the MSI, the MSI records that exe, rustc 1.99.1, `cameodb 0.4.0`.

Signed and published 2026-12-29 (every artifact has a `.bundle`): both SBOMs, the three Linux files, the
Mac binary, and the Windows exe and MSI. All eight, downloaded from dl.cameodb.com, are byte for byte
those of `dist/0.4.0/`; `SHA256SUMS`, each `.sha256` and each signature verify against the published
`cosign.pub`. The 0.3.11 packages are gone from the site, which names 0.4.0 on every page and says in its
FAQ that 0.3 cannot read upgraded data.

- Tag `v0.4.0` on `50fc663`; `main` moved to `86e2b57`, two commits of this record later.
- Docker: `cameodb/cameodb` and `goranc/cameodb`, `0.4.0` and `latest`, the same images; amd64 and arm64
  start and report 0.4.0.
- CI on `main` at `86e2b57`: green. The Windows workflow passed there and at `092c204`, the restart
  test's fix: all five stages, validate 39 of 39. CI at `092c204` is green on `develop`; on `main` its
  macOS job got no runner from GitHub and has to be run again.
- No release post yet: the site's newest is that of 0.3.11.

## v0.3.11 — 2026-11-30

Prepared on 2026-11-30 at `826af0c`. Scope and state: ROADMAP, "The 0.3.11 scope" — every item
done. Done so far, on the host (macOS) tree:

- `scripts/validate/deps.sh`: PASS, 28/28 (fmt, clippy, audit, deny) at `826af0c`, with 21
  advisory exceptions. rustc 1.99.1 in the tree and both Dockerfiles.
- **libp2p 0.56 → 0.57**, with kameo from its repository at `1b6bffb`: 18 exceptions retired, 3
  left (RUSTSEC-2026-0620, RUSTSEC-2024-0436, RUSTSEC-2026-0543), `cargo deny` and `cargo audit`
  clean. Checked on that tree: `cargo test --workspace` 1,592 passed; `cluster.sh` 57/57 on an image
  built from it; a mixed cluster of libp2p 0.56 and 0.57 nodes, two of one and one of the other,
  both ways round, 24/24 (convergence, documents and metrics across nodes, 85k–97k requests in
  20 s, none failed); `cluster.sh` on the 0.56 and 0.57 images back to back, nothing else running,
  57/57 each with the same throughput within noise (single writes 2,964 and 3,043/s, searches
  3,300 and 3,341/s); the SBOM naming kameo by its commit.
- `check-config --allow-unauthenticated`: OK on the root example, `crates/server/cameodb.toml` and
  `crates/server/windows/cameodb.toml`, four accepted `internal` warnings each, at a release build
  of `ed343fd` (code unchanged since).
- `scripts/validate/cluster.sh`: 57/57 on an image built fresh at 13:09, from the code at
  `826af0c`, with the nodes running under no Linux capabilities (`24fcd6b`); the cross-node
  merges of `metrics.values`, grep, the json-path sort and term regex among them.
- Docker Compose: both shipped files brought up with no capabilities in any container; a write and
  a search through the unprivileged load balancer on the cluster file, and through the
  single-node file.
- `scripts/validate/all.sh` host suites, earlier the same day before `ed343fd`: unit, posture, auth,
  provisioning, tls, remote-sources and artifact PASS. To run again at the release build.
- Live on the dev node: a term regex with `\w` over 497k code rows 1 ms (855 ms before
  `ed343fd`), with the same hits; `metrics.values`, its refusals, grep, term regex, leading
  wildcards, json-path queries and sort, `cameodb://syntax`, `queries` and `chars` checked earlier
  the same day.
- Dependencies: `url` 2.5.9 (RUSTSEC-2026-0592).

Built 2026-11-30 at `cb25deb`: the bump to 0.3.11 and the changelog's date are `ad60ce3`, and
`cb25deb` is the release-script change below. The Windows build was made and verified on the
Windows machine with `windows-release.ps1`; `build.sh` checked its `verify.json` against the staged
`.exe` and `.msi`.

Signed and published 2026-11-30 (every artifact has a `.bundle`): both SBOMs, the three Linux
files, the Mac binary, and the Windows exe and MSI, all in `public/downloads/` of cameodb-web, which
were compared with `dist/0.3.11/` byte for byte, `SHA256SUMS` verified. The `windows-verify`
record is no longer signed, hashed or listed in `MANIFEST.txt` (`cb25deb`; 0.3.10 had listed it
though it is not published), and is not on the site.

**Windows files rebuilt and republished 2026-12-03 — the first Windows release with the C runtime
linked in.** The 0.3.11 `cameodb.exe` (`f5cb0465…`) imported `VCRUNTIME140.dll` and exited with
`0xC0000135` on a new laptop without the Visual C++ Redistributable; every earlier Windows build
did the same. Rebuilt from `6d923a2` (`main`, the 0.3.11 code) with one line added to
`.cargo/config.toml`, `"-C", "target-feature=+crt-static",` in `[target.'cfg(windows)']`, the
only change that reaches the binary; the build-stage import check and the validate fix for an
unreachable bad-certificate host were applied to the scripts as well. Built and verified by
`windows-release.ps1` on a GitHub `windows-2025` runner (cameodb/cameodb run 47016800102, from
a temporary branch since removed; `verify.json` names its commit, `325c2ab`), WiX 6.0.2: preflight, build,
test, validate (38 PASS, 1 SKIP: self-signed.badssl.com unreachable for the `--insecure-source`
check) and msi PASS; imports system DLLs only. `cameodb.exe` `bb4b16a9…4b17` (48,939,008 B),
`cameodb-0.3.11-x64.msi` `629156c3…b755`, both reporting `cameodb 0.3.11`, signed with the
release key and verified against `cosign.pub`. `publish.sh` replaced only those two, their
`.bundle` and `.sha256`, `SHA256SUMS` and `MANIFEST.txt` (which gained a `windows` line naming
`6d923a2` and the added flag); the Mac, Linux and SBOM files and their signatures are unchanged. The superseded
Windows files are kept in `dist/0.3.11-windows-original/`.

## v0.3.10 — 2026-11-15

Prepared on 2026-11-09 at `e192087`. Scope and state: ROADMAP, "The 0.3.10 scope"
and "Reconciliation, 2026-11-09". Done so far, on the host (macOS) tree:

- `scripts/validate/deps.sh`: PASS, 10/10 (fmt, clippy, audit, deny; the three advisory
  exceptions renewed to review-by 2027-03-31, still via kameo 0.22.2 pinning libp2p 0.56; rustc
  1.99.0 in the tree and both Dockerfiles).
- `check-config --allow-unauthenticated`: OK on the root example, `crates/server/cameodb.toml` and
  `crates/server/windows/cameodb.toml`.
- `scripts/validate/cluster.sh`: 56/56 on an image built fresh on 2026-11-09, before the MCP and
  `raw_fold` commits (`64e23ac` onward), which touch no cluster path; the *peer down*,
  *newcomer* and *moved disks* phases among them, and min and max merged across nodes.
- MCP and storage changes checked on live indexes (19.7M and 7.2M rows) after each rebuild: the
  `describe_index` keys, every tokenizer's matching rule, and the zero-hit advice.
- Dependencies: `serde-saphyr` 2.1.1, `toml` 1.2.1.

Commit: `6ce9097`, `chore(release): 0.3.10`. Windows run at 0.3.10 on HPENVY, native, finished
2026-11-15 09:59 UTC from a clean tree, rustc 1.99.1: preflight, build, test, validate and msi all
PASS; `verify.json` and `verify-6ce90976e818.log` in `dist/0.3.10/windows-verify/`. The build
recorded `6ce9097` clean in `dist/0.3.10/.build-commit`.

Built targets:

| Artifact | sha256 |
|---|---|
| `mac/cameodb` (arm64, 32M) | `286ffa39…ea88` |
| `linux/cameodb` (x86_64-unknown-linux-musl, static-pie, 40M) | `11cb60fe…d1e9` |
| `linux/cameodb_0.3.10_amd64.deb` (13M) | `0216068f…3ba6` |
| `linux/cameodb-0.3.10-1.x86_64.rpm` (14M) | `0b7edfe1…8fb8` |
| `windows/cameodb.exe` (44M) | `37f3aeb4…6fb7` |
| `windows/cameodb-0.3.10-x64.msi` (16M) | `06b7da01…416d` |

SPDX (596 entries) and CycloneDX (595 components).

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS |  |  |  |
| unit           | PASS |  | PASS | windows: `cargo test --workspace` |
| posture        | PASS |  |  |  |
| auth           | PASS |  |  |  |
| provisioning   | PASS |  |  |  |
| tls            | PASS |  |  |  |
| remote-sources | PASS | PASS | PASS | musl: `dist/0.3.10/linux/cameodb` |
| artifact       | PASS |  |  |  |

`scripts/validate/all.sh` ran 2026-11-15 10:39-10:47 against `target/release/cameodb`, identical
to `dist/0.3.10/mac/cameodb`. `check-config --allow-unauthenticated` on the root example,
`crates/server/cameodb.toml` and `crates/server/windows/cameodb.toml` at the release binary: OK,
four accepted `internal` warnings each.

Skipped checks and why: none.
Compatibility tested, shard not in the repo: a shard written by the 0.3.10 release build at
`6ce9097` (the 0.3.9 generator plus `reclaim_deleted_ratio: 0.0` in `StorageConfig`), left as a
killed process leaves it, was opened by `compat_fixture_test`: all three tests pass, covering the
0.3.0 and 0.3.9 fixtures and the new shard. The 0.3.10 shard was then discarded, so no later build
re-checks opening 0.3.10-written (compressed) documents.
Known gaps acknowledged: yes — the standing list above, with the ignored-advisory count updated to 16.

Signed 2026-11-15 by goranc (every artifact has a `.bundle`). Published 2026-11-15, cameodb-web
`c40a754`; the six artifacts there were checked against `dist/0.3.10/` on 2026-11-30, byte for byte.

Signed off by: goranc

## v0.3.9 — 2026-11-05

Prepared on 2026-11-04 at `d71f362`; not yet cut. Done so far, on the host (macOS) tree:

- `scripts/validate/deps.sh`: PASS (fmt, clippy, audit, deny; the three advisory exceptions,
  RUSTSEC-2026-0118, RUSTSEC-2026-0119 and RUSTSEC-2024-0436, valid until 2026-12-31, still via
  kameo 0.22.2 pinning libp2p 0.56).
- `check-config --allow-unauthenticated`: OK on the root example, `crates/server/cameodb.toml` and
  `crates/server/windows/cameodb.toml`.
- Dependencies: zip, lzma-rust2 and ctutils updated; toml, toml_writer and serde-saphyr (published
  2026-11-03/04) deliberately left for after the cut.

Windows dry run at 0.3.8, on HPENVY, native (no Docker, no WSL2), with
`scripts\build\windows-release.ps1`: five runs, the last all PASS at `21a6b43` (2026-11-05) —
preflight, build, `cargo test --workspace` in full, validate 39/39 (smoke write and search,
OB30's data-directory checks including the Ctrl+C stop, remote-sources) and the MSI. The runs
before it found and fixed:

- ASCII-only scripts (Windows PowerShell 5.1 reads BOM-less UTF-8 as Windows-1252) and a
  backtick-escaped quote (`2377ff6`, `2de8f17`).
- `cameodb compact` failing to fsync a directory on Windows (`65a78b2`).
- Tantivy's `.managed.json`/`meta.json` replace refused while the antivirus held the file, which
  killed the writer on a first write to a new index; and a commit that found its writer gone
  never reopening it (`0e36b72`).
- Tests that assumed Unix paths, line endings, signals or file locking (`2de8f17`, `0e36b72`),
  and a `RUST_LOG` left in the window by an earlier run (`21a6b43`).

Docker Desktop on Windows is not checked, by decision: Windows runs the node natively, and the
mechanism was verified with OrbStack.

Commit: `3e36143`, `chore(release): 0.3.9`. Windows run at 0.3.9 on HPENVY, native, finished
2026-11-05 09:43 UTC from a clean tree: preflight, build, test, validate (39/39, none skipped) and
msi all PASS; `verify.json` and `verify-3e361431ce57.log` in `dist/0.3.9/windows-verify/`.
`release.sh --stage build,sbom` on the Mac accepted it against this commit.

Built targets, all by rustc 1.99.0 (`rust-toolchain.toml`):

| Artifact | sha256 |
|---|---|
| `mac/cameodb` (arm64, 32M) | `c7b2a65f…6ada` |
| `linux/cameodb` (x86_64-unknown-linux-musl, static-pie, 40M) | `0cd0486f…0001` |
| `linux/cameodb_0.3.9_amd64.deb` (13M) | `9de5f72b…2485` |
| `linux/cameodb-0.3.9-1.x86_64.rpm` (14M) | `cd9f9cd7…7cfe` |
| `windows/cameodb.exe` (43M, reports `cameodb 0.3.9`) | `1b10548c…5b66` |
| `windows/cameodb-0.3.9-x64.msi` (15M, packages the staged exe) | `e6478fa3…3465` |

SPDX (595 packages) and CycloneDX (594 components, `Cargo.lock`: 594), no local paths.

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS |  |  | 10/10 |
| unit           | PASS |  | PASS | windows: `cargo test --workspace` |
| posture        | PASS |  |  |  |
| auth           | PASS |  |  |  |
| provisioning   | PASS |  |  |  |
| tls            | PASS |  |  |  |
| remote-sources | PASS | PASS | PASS | musl: `dist/0.3.9/linux/cameodb` in `cameo-builder-base-amd64:1.99.0`, 4/4 |
| artifact       | PASS |  |  | 17 passed, 1 skipped |

`scripts/validate/all.sh` ran 2026-11-05 10:59–11:07 against `target/release/cameodb`, identical
to `dist/0.3.9/mac/cameodb`. `check-config --allow-unauthenticated` re-run on the three shipped
configs at the release binary: OK, the same four accepted `internal` warnings (tls, admin_api,
auth, rate).

Skipped checks and why: `artifact`, position independence on the local
`target/aarch64-unknown-linux-musl` build (aarch64-musl static-pie segfaults), not a shipped
target; the shipped x86-64 binary passed every check.
Known gaps acknowledged: yes — the standing list above is unchanged.

Signed and published 2026-11-05 by goranc: all ten artifacts signed by
`https://dl.cameodb.com/cosign.pub` (both SBOMs, the four Linux files, the Mac binary, the Windows
exe and MSI, and the two `windows-verify` files), `SHA256SUMS` verified. The first `MANIFEST.txt`
said "dirty at build time" because publish asked git at publish time, when this record was being
written; the build itself ran on a clean `3e36143`. Build now records the commit and tree state in
`dist/<version>/.build-commit` and publish reads that.

Signed off by: goranc

## v0.3.8 — 2026-10-25

Commit: `f791b99`, `chore(release): 0.3.8`. Built from a clean tree; `MANIFEST.txt` records it
(built 2026-10-25 18:56 UTC, all eight artifacts signed by `https://dl.cameodb.com/cosign.pub`).

Built targets, all by rustc 1.99.0 (`rust-toolchain.toml`):

| Artifact | sha256 |
|---|---|
| `mac/cameodb` (arm64, 30M) | `87f362d6…14e1` |
| `linux/cameodb` (x86_64-unknown-linux-musl, 38M) | `a77d6ce3…f063` |
| `linux/cameodb_0.3.8_amd64.deb` (12M) | `baa83301…7fff` |
| `linux/cameodb-0.3.8-1.x86_64.rpm` (13M) | `fbb8509e…dae` |
| `windows/cameodb.exe` (41M, sidecar reads `cameodb 0.3.8`) | `b4c5ffa2…45ac` |
| `windows/cameodb-0.3.8-x64.msi` (15M, packages the staged exe) | `0a359358…9cfa` |

SPDX and CycloneDX SBOMs are scoped to `Cargo.lock`. Windows was built on the Windows machine with
`scripts/build/build-msi.ps1 -Build` after the release commit, and `--stage build` accepted both
files on the release machine.

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS |  |  |  |
| unit           | PASS |  |  |  |
| posture        | PASS |  |  |  |
| auth           | PASS |  |  |  |
| tls            | PASS |  |  |  |
| remote-sources | PASS | PASS | PASS | the one suite that does not transfer between platforms |
| artifact       | PASS |  |  |  |

Verification was run and reported as passed by goranc; this entry records that, not the individual
run times or cluster metrics, which were not captured here.

`check-config --allow-unauthenticated` passed on the shipped configs: the root example,
`crates/server/cameodb.toml` (DEB/RPM) and `crates/server/windows/cameodb.toml` (MSI).

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119, RUSTSEC-2024-0436, all
review-by 2026-12-31, all still via kameo 0.22.2 pinning libp2p 0.56.

Notes for this release: the key-digest change is breaking — every configured digest is replaced
once on upgrade (`scripts/ops/key-rehash.sh`), and the CHANGELOG leads with it. Nodes of one
cluster are upgraded together, because an index created before `_seq` was retired gets a new
thumbprint and an older node reports it as diverged. tokio stays at 1.53.3 in `Cargo.lock`.

The validation scripts ignore `CAMEODB_*` variables set in the shell, except `CAMEODB_BIN` and
`CAMEODB_CA_CERT`.

Skipped checks and why: none.
Known gaps acknowledged: yes — the standing list above is unchanged.
Signed off by: goranc

## v0.3.7 — 2026-10-18 (in progress)

Commit: `64b68cc`, `chore(release): 0.3.7`. Built from a clean tree; `MANIFEST.txt` records it.

Built targets: macOS arm64 (31.8M, sha256
`b0723d0e1f27bf03a6304fd21db56ddc4b88c38a633f9326405c3c66fe6d769c`, byte-identical to
`target/release/cameodb`); x86_64-unknown-linux-musl (38M binary, built by rustc 1.99.0,
`cameodb_0.3.7_amd64.deb` 12M, `cameodb-0.3.7-1.x86_64.rpm` 13M); SPDX (587 packages) and CycloneDX
(586 components, against 586 in `Cargo.lock`). Built 2026-10-18 21:58. Windows x86_64: `cameodb.exe` (41M, sidecar reads `cameodb 0.3.7`, built
by rustc 1.99.0) and, new in this release, `cameodb-0.3.7-x64.msi` (15M), built on the Windows
machine at `f02678a` with WiX 7 and `WixToolset.Util.wixext`; `--stage build` re-run at `8143ef6`
found the MSI packaging the staged exe (sha256 `bdeb3814…517f`). That re-run rebuilt macOS, the
Linux binary and the `.deb` byte-identical to the validated ones; the `.rpm` differs only in its
header's build time — the binary inside it is the same `c201df9e…78b8`.

What the validation covered, and on what:

- **Host suites on the shipped binary,** `target/release/cameodb`, reporting `cameodb 0.3.7`
  (2026-10-18 22:03:18 → 22:10:20):

  ```
  PASS deps
  PASS unit
  PASS posture
  PASS auth
  PASS tls
  PASS remote-sources
  PASS artifact
  ```

  `artifact` skipped one check, position independence on `target/aarch64-unknown-linux-musl`: a
  local build since `build-musl.sh` defaults to the host architecture, not a shipped target. The
  shipped x86_64 binary passed it (static-pie).
- **Cluster suite** (`all.sh cluster`, image `cameodb:validate` built from `64b68cc`), 39/39 PASS
  (22:10:41 → 22:21:33). Metrics: storm new-index writes 71 ok/s; cross mints 141/s, bulks 545/s,
  searches 2,608/s, single writes 3,032/s; samemint 120/120; restarts converged in 0 s; a frozen peer
  noticed in 33 s. Bulks −23%, mints −14% and single writes −12% against 0.3.6's run, explained by
  two more runs on the same image: `quick_repair`, new and on by default, is the whole difference.

  | Metric | 0.3.6 | 0.3.7 default, two runs | 0.3.7, `quick_repair = false` |
  |---|---|---|---|
  | cross bulks | 709/s | 545, 544 | 759 |
  | cross single writes | 3,441/s | 3,032, 2,933 | 3,750 |
  | cross mints | 163/s | 141, 125 | 168 |

  With it off every write metric is back at or above 0.3.6 — about −28% bulk and −20% single
  writes for it, as CONFIGURATION measured on 2026-10-16 when the default was chosen. Not O1: its
  barrier does nothing with `wal_sync = true`, the default and the Docker config. Searches were
  2,608 and 2,635/s on, 2,245/s off, which the setting does not touch; read as noise. All three
  runs 39/39.
- `check-config --allow-unauthenticated` on the three shipped configs — the root example,
  `crates/server/cameodb.toml` (DEB/RPM) and, new, `crates/server/windows/cameodb.toml` (MSI) —
  returns the same four accepted `internal`-profile warnings as 0.3.6 (tls, admin_api, auth, rate).

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119, RUSTSEC-2024-0436, all
review-by 2026-12-31, all still via kameo 0.22.2 pinning libp2p 0.56.

Still to do:
- Windows: build `cameodb.exe` and the MSI on the Windows machine (`scripts/build/build-msi.ps1`),
  copy both with their `.version` sidecars into `dist/0.3.7/windows/`, re-run `--stage build`. The
  MSI is new: install, upgrade over nothing and over itself, service start/stop, uninstall keeping
  `C:\ProgramData\CameoDB`. **The first build, at `64b68cc` with WiX 7, failed to install:** its
  service failure actions read `Action="restart"`, which `wix build` accepts as a formatted value
  and the installer rejects at `MsiConfigureServices` ("invalid failure action"), rolling the
  install back. Fixed to `restartService` (`74ef358`); **that build failed too,** with error 1939
  and Windows error 5 (access denied) setting the failure actions: Windows needs `SERVICE_START`
  on the handle that sets a restart action, and Windows Installer's `MsiConfigureServices` opens it
  without — every other service setting applied. The restarts move to `util:ServiceConfig` from
  `WixToolset.Util.wixext`, whose custom action sets them, as WiX's build warning advised; the
  extension is a new build requirement (BUILDING.md). **The MSI built at `f02678a` installs:** the
  service runs, `sc.exe qfailure CameoDB` shows three restarts 10 s apart with a 86,400 s reset,
  and `sc.exe qsidtype CameoDB` shows the unrestricted SID. WIX1149, WiX's warning against the
  native `ServiceConfig` that still carries the delayed start, failure-actions flag, SID and
  pre-shutdown delay, is silenced in `build-msi.ps1` on that evidence; it does not change the MSI.
  The rest of the install pass on the same MSI, as reported by goranc: the program on `PATH` in a
  new shell, health answered, the service stopped and started, the MSI installed over itself with
  the service still running, and uninstalled — service gone, `C:\ProgramData\CameoDB\cameodb.toml`
  kept.
- ~~`remote-sources` on musl~~ **PASS, 4/4**: `dist/0.3.7/linux/cameodb` in
  `cameo-builder-base-amd64:1.99.0` (Debian 13, x86-64 emulated, its `/etc/ssl/certs`; curl added
  for the script's network check, which otherwise skips the suite) — both hosts fetched, the
  self-signed host refused, `--insecure-source` relaxing it. Outstanding since 0.3.6, now closed.
  **On Windows: PASS**, against
  `dist\0.3.7\windows\cameodb.exe` from the `f02678a` build, run on the Windows machine as reported
  by goranc (output not attached): both real hosts fetched, the self-signed host refused, and
  `--insecure-source` relaxing it.
- ~~Sign~~ **Signed 2026-10-19**: all eight artifacts (macOS, Linux binary, `.deb`, `.rpm`,
  Windows `.exe` and `.msi`, both SBOMs), each verified against the published public key.
- Publish, commit the web project.

Skipped checks and why: none yet.
Known gaps acknowledged:
Signed off by:

## v0.3.6 — 2026-10-08

Commit: the `chore(release): 0.3.6` commit, which follows fa4854e, the search 404 — the fix is
ordered before the version bump. `MANIFEST.txt` records the hash when the release is built.

Built targets: macOS arm64 (30M); x86_64-unknown-linux-musl (37M binary, `cameodb_0.3.6_amd64.deb`
12M, `cameodb-0.3.6-1.x86_64.rpm` 13M); Windows x86_64 (`cameodb.exe`, 40M, sidecar reads
`cameodb 0.3.6`); SPDX (582 packages) and CycloneDX (581 components, against 581 in `Cargo.lock`).
Built 2026-10-08 01:26–01:27, after the last change to `crates/`; the macOS binary is
byte-identical to `target/release/cameodb`. All seven artifacts signed (01:29). `MANIFEST.txt`
records the tip, `73b8fd5`, after `publish.sh` was repeated.

What the validation covered, and on what:

- **Host suites on the shipped binary,** `target/release/cameodb`, sha256
  `38f0524eaf314c5cb137d251531478bb5686a8b783a975e05147dc267c0f4fab`, byte-identical to
  `dist/0.3.6/mac/cameodb`, reporting `cameodb 0.3.6`:

  ```
  PASS deps
  PASS unit
  PASS posture
  PASS auth
  PASS tls
  PASS remote-sources
  PASS artifact
  ```

  An earlier full run (2026-10-08 00:17:25 → 00:21:00) was on a binary built 23:51, before the last
  edit to `crates/` (the MCP search tools no longer look an index up after an empty result, in
  `mcp/search.rs`); it also passed all seven, and is superseded by the run above. One `unit` run in
  between failed on `changing_a_flag_leaves_the_rest_of_the_schema_alone` while the machine was
  busy with Docker builds; it did not reproduce in 40+ runs alone and under load, and `unit` has
  passed on a quiet machine since — recorded as a load-induced flake, cause not confirmed (the
  assertion text was not captured).
- **`remote-sources` on Windows:** PASS against the Windows build, run on the Windows machine as
  reported by goranc (output not attached). On musl: not recorded.
- **Cluster suite** (`all.sh cluster`, three nodes in Docker), 39/39 PASS, including the new
  `probe missing` check: a missing index is a 404 through every node, and a new one is found
  through every node. The image was built from the tree before the MCP edit above.
  Metrics: storm new-index writes 73 ok/s; cross mints 163/s, bulks 709/s, searches 2,583/s,
  single writes 3,441/s; samemint 120/120; restarts converged in 0 s; a frozen peer noticed in
  38 s.
- `check-config --allow-unauthenticated` on both shipped configs returns the same four accepted
  `internal`-profile warnings as 0.3.5.

Benchmark, single node, release build, Apple M5 Pro (15 cores, 24 GB), `cameodb-bench`, closed loop,
15 s measured after a 5 s warmup, client on the same machine. Documents/s for bulk, operations/s
otherwise. Taken on 2026-10-07 at a4e13b3, before the 404 change; search was re-measured against
the shipped 0.3.5 binary on the same day.

| Arm | Baseline (ROADMAP) | default, 4 shards | 1 shard | 1 shard, `wal_sync` off |
|---|---|---|---|---|
| single writes, concurrency 16 | 588 (F9) | 591, p50 25 ms | 1,863, p50 8 ms | 40,465 |
| single writes, concurrency 64 | 1,836 (F9) | 2,011 | 1,883 | 55,989 |
| bulk 500, concurrency 16 | 129,674 (F9) | 125,724 | 152,994 | 153,765 |
| bulk 5,000, concurrency 32 | 327,691 (F9) | 340,402 | 191,476 | 194,733 |
| search, concurrency 4 | 13,819 (F5) | 16,698, p99 344 µs | 23,266, p99 246 µs | 23,300 |
| search, concurrency 12 | 26,916 (F5) | ~26,900, p99 ~790 µs | 34,093, p99 487 µs | 35,572 |

No arm reported a refused or failed request. Search at concurrency 12 alternated with the shipped
0.3.5: 0.3.5 at 26,957 and 27,370/s with p99 804 and 788 µs, 0.3.6 at 27,009 and 26,808/s with p99
820 and 809 µs — no regression. F5's p99 of 617 µs was taken on an older build on another day; 0.3.5
measures about 790 µs today, so the gap is the machine, not this release. A single shard trades
away large-batch bulk (191k against 340k documents/s at batch 5,000) for faster small writes and
search. Single writes near 2k/s at concurrency 64 are the macOS `F_FULLFSYNC` ceiling, not the
node. The numbers predate the 404 change, which adds a check on a schema each search already
loads; re-measure search on the rebuilt binary.

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119 and RUSTSEC-2024-0436, all via
libp2p 0.56.0, review-by 2026-11-01; none came due, none renewed.

Docker: `docker-push.sh 0.3.6 --no-push` built both platforms (`Verified: linux/amd64,linux/arm64`)
after the cargo caches were split per architecture, which a parallel push had tripped over
(`failed to unpack package hmac ... .cargo-ok: File exists`). The local image reports
`cameodb 0.3.6`, no `+fault-injection`, user `nonroot`. Not yet pushed.

Left open at sign-off, on goranc's call: `remote-sources` on musl is not recorded (the Windows run
is), the Docker image is built but not yet pushed, so its digest is not recorded, and the
`cameodb-web` commit is not made. Each is a step after the signed artifacts, not a change to them.

Known gaps acknowledged: yes — the standing list above is unchanged.

Signed off by: goranc

## v0.3.5 — 2026-09-28

Commit: e73083b (`release: 0.3.5`), the last commit to touch `crates/` or `Cargo.*`.

Built targets: macOS arm64 (24M), x86_64-unknown-linux-musl (32M binary, 8/8 hardening checks,
+ `cameodb_0.3.5_amd64.deb` 9.3M + `cameodb-0.3.5-1.x86_64.rpm` 10M), Windows x86_64
(`cameodb.exe`, 33M, sidecar reads `cameodb 0.3.5`), both SBOMs (SPDX 582 packages, CycloneDX 581
components against 581 in `Cargo.lock`). Linux built with Rust 1.98.1 in the container. All seven
artifacts signed.

Validation suite, 2026-09-28 20:27:55 → 20:46:16:

```
binary: /Users/gc/Code/cameodb/target/release/cameodb

  PASS deps
  PASS unit
  PASS posture
  PASS auth
  PASS tls
  PASS remote-sources
  PASS artifact
```

That binary is byte-identical to the staged `dist/0.3.5/mac/cameodb`
(sha256 `c6021b573f8a661276e212d1f839432e40475f081f14aac3809be6035e0537e7`) and reports
`cameodb 0.3.5` with no `+fault-injection` marker. The suite warned that `target/debug/cameodb` was
newer than the release build; that is the `unit` suite's own `cargo test` build, and the release
binary is the one tested.

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS | —    | —    | three transitive advisories ignored, all review-by 2026-11-01 — not yet due, none renewed |
| unit           | PASS | —    | —    | `cargo test --workspace` |
| posture        | PASS | —    | —    | |
| auth           | PASS | —    | —    | |
| tls            | PASS | —    | —    | |
| remote-sources | PASS | PASS | PASS | musl: staged `dist/0.3.5/linux/cameodb` in clean amd64 `alpine:latest` and `debian:bookworm-slim`, 4/4 each — see below. Windows: run on the Windows machine against the release build, PASS as reported by goranc (output not attached) |
| artifact       | —    | PASS | —    | read the musl binary through a container probe |

`remote-sources` on musl ran the staged artifact, not `target/`, in stock images with only
`bash`, `curl` and `ca-certificates` added and no `SSL_CERT_FILE` set — not in the builder image,
whose `SSL_CERT_FILE` and corporate CA would have tested the build host's trust store instead of a
user's. On a Debian image with no `ca-certificates` the fetch fails closed: "No CA certificates were
loaded from the system".

The Windows build warned `LNK4044: unrecognized option '/SDL'; ignored`. `/SDL` is a cl.exe
option that `.cargo/config.toml` passed to link.exe, where it never had an effect; it is removed.
The shipped `cameodb.exe` was checked directly: its PE header sets DYNAMIC_BASE, HIGH_ENTROPY_VA,
NX_COMPAT and GUARD_CF, and its load config reports CF instrumentation.

Shipped configs: `check-config --allow-unauthenticated` returns OK on both `cameodb.example.toml`
and `crates/server/cameodb.toml`, each with the four `internal`-profile warnings expected
(tls, admin_api, auth, rate).

Signed and staged: `dist/0.3.5/` holds all seven artifacts with a `.bundle` and `.sha256` each, plus
`SHA256SUMS`, `MANIFEST.txt` and both SBOMs. `shasum -c SHA256SUMS` verifies all seven. Every
signature was checked against the key `dl.cameodb.com` serves (byte-identical to the
`cameodb-web` copy) rather than taken from the manifest's "signed" column — `cosign verify-blob`
returns `Verified OK` for all seven.

`MANIFEST.txt` records `e73083b0bbd354a6d84d9a6bdc0512d61444bf76` with no dirty flag. The first
dry run marked it "(dirty at build time)": `publish.sh` reads `git status` when it runs, not when
the build ran, and this record was uncommitted then. The build itself logged no dirty-tree warning;
the manifest was regenerated with this file stashed.

`publish.sh --commit` copied everything into the `cameodb-web` checkout (run with this record stashed,
so the manifest stays clean): 17 files replaced and the six 0.3.5 `.deb`/`.rpm` files added. The
copy verifies there too, `shasum -c` and `cosign verify-blob` for all seven. The six 0.3.4 `.deb`/`.rpm`
files were left in place because `archive/v0.3.4/` still links them. The site's pages, `data/release.json`
and `llms.txt` now show 0.3.5, with the new commit, date, sizes and hashes; every hash on the site
appears in `SHA256SUMS`.

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119 (hickory-proto 0.25.x via
libp2p 0.56.0) and RUSTSEC-2024-0436 (unmaintained `paste`, via libp2p → if-watch). All three
review-by 2026-11-01; none came due, none renewed.

Skipped checks and why: none of the suites.

Docker Hub: `goranc/cameodb:0.3.5` and `latest` are the same index
(`sha256:dd1edd6dbd704c35ed7163c1ff00a6252c96e5f85cd91abc62c63e799c93681b`), amd64 and arm64, pushed
2026-09-28T19:39Z from an image built at 19:31Z, after e73083b. Both architectures pulled report
`cameodb 0.3.5` with no `+fault-injection` marker and run as `nonroot`; the arm64 image started and
`/_cluster/health` answered `green` with no panic logged. The site's Docker section names 0.3.5.

Known gaps acknowledged: yes — the standing list above is unchanged.

Signed off by: goranc

## v0.3.4 — 2026-09-07

Commit: fa3c972 — `MANIFEST.txt` records `fa3c9727f7eb28e46b5f59b7134430dd2ed119ab`, and that is
also the last commit to touch `crates/` or `Cargo.*`, so the recorded commit, the validated tree
and the current one are the same.

Built targets: macOS arm64 (23M), x86_64-unknown-linux-musl (31M binary + `cameodb_0.3.4_amd64.deb`
9.1M + `cameodb-0.3.4-1.x86_64.rpm` 9.8M), Windows x86_64 (`cameodb.exe`, 33M). All seven artifacts
signed.

Validation suite, 2026-09-07 22:43:06 → 22:52:19:

```
binary: /Users/gc/Code/cameodb/target/release/cameodb

  PASS deps
  PASS unit
  PASS posture
  PASS auth
  PASS tls
  PASS remote-sources
  PASS artifact
```

That binary is byte-identical to the staged `dist/0.3.4/mac/cameodb`
(sha256 `2746e44abae16f3a9b4afd6db92ba39528e3f676af763d77fa003cda2821e8f0`), so the result describes
the artifact that ships rather than a neighbouring build of it. It reports `cameodb 0.3.4` with no
`+fault-injection` marker, and neither do the staged linux or Windows binaries — the marker and the
build-stage refusal are new this release.

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS | —    | —    | three transitive advisories ignored, all review-by 2026-11-01 — not yet due, none renewed |
| unit           | PASS | —    | —    | `cargo test --workspace`, which for the first time includes the panic-isolation smoke test — it builds its own release binary, so the run is slower than 0.3.3's |
| posture        | PASS | —    | —    | now also checks the shipped systemd unit's `ExecStartPre` flags against the shipped config |
| auth           | PASS | —    | —    | |
| tls            | PASS | —    | —    | |
| remote-sources | PASS | —    | —    | **outstanding on musl and Windows** — trust store differs per platform, so this result does not transfer (procedure step 5) |
| artifact       | —    | PASS | —    | run with no argument, so it read the musl binary through a container probe rather than the host build named above |

Signed and staged: `dist/0.3.4/` holds all seven artifacts with a `.bundle` and `.sha256` each, plus
`SHA256SUMS`, `MANIFEST.txt` and both SBOMs. `shasum -c SHA256SUMS` verifies all seven. Signatures
spot-checked against the key `dl.cameodb.com` serves rather than taken from the manifest's own
"signed" column — `cosign verify-blob` returns `Verified OK` for `mac/cameodb`, `linux/cameodb` and
`windows/cameodb.exe`.

`publish.sh --commit` has copied everything into the `cameodb-web` checkout: 17 files replaced and
the six 0.3.4 `.deb`/`.rpm` files added, with `public/downloads/MANIFEST.txt` now reading
`CameoDB 0.3.4` at the same commit.

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119 (hickory-proto 0.25.x, needs
>=0.26.1 which libp2p 0.56.0 has not adopted) and RUSTSEC-2024-0436 (unmaintained `paste`, via
libp2p → if-watch). All three review-by 2026-11-01, so none came due for this release and none was
renewed.

Skipped checks and why: `remote-sources` on musl and Windows — see the table. Docker Hub publishing
was not part of this release; no step of the procedure asks for it.

Known gaps acknowledged: yes — the standing list above is unchanged, except that the systemd/DEB/RPM
interaction it warned about is now fixed and covered by `posture`.

Signed off by: g.c.

## v0.3.3 — 2026-09-03

Commit: ccf7a76 — `MANIFEST.txt` records `ccf7a7694f110a976918eeffcf610b4552040b0e`, which is the
tree the validation suite ran against, so for once the recorded commit and the validated one are
the same. Commits after it are this checklist record and nothing else.

Built targets: macOS arm64, x86_64-unknown-linux-musl (binary + `cameodb_0.3.3_amd64.deb` +
`cameodb-0.3.3-1.x86_64.rpm`), Windows x86_64 (`cameodb.exe`, 22M). All seven artifacts signed.

Validation suite, host build (macOS arm64), 2026-09-03 01:02:06 → 01:04:08:

```
binary: target/release/cameodb

  PASS deps
  PASS unit
  PASS posture
  PASS auth
  PASS tls
  PASS remote-sources
  PASS artifact
```

That binary is byte-identical to the staged `dist/0.3.3/mac/cameodb`
(sha256 `b90f335bdf25f925f4a895930a9bafca2c4268f63d2edcde2bc2b7759fdaaa8e`), so the result
describes the artifact that ships rather than a neighbouring build of it. It also still describes
the current tree: the last commit to touch `crates/` or `Cargo.*` was 5451fc6, before this binary
was built, and everything committed since is docs and scripts.

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS | —    | —    | three transitive advisories ignored, all review-by 2026-11-01 |
| unit           | PASS | —    | —    | |
| posture        | PASS | —    | —    | 44 checks; one had gone stale and is corrected in ccf7a76 — see below |
| auth           | PASS | —    | —    | |
| tls            | PASS | —    | —    | |
| remote-sources | PASS | —    | —    | **outstanding on musl and Windows** — trust store differs per platform, so this result does not transfer (procedure step 5) |
| artifact       | PASS | —    | —    | host run |

Published to DockerHub: `goranc/cameodb:0.3.3` (index `sha256:ff88023d`) and `:latest`
(`sha256:660a3d77`), both `linux/amd64` + `linux/arm64` with per-platform SLSA provenance.
Verified by running each tag on each platform — all four report `cameodb 0.3.3`. The two platform
manifests under `latest`, `sha256:5796dc97` (amd64) and `sha256:9d6aad62` (arm64), are the same
digests the `--no-push` rehearsal exported locally, so the rehearsal built the bits that shipped.
Publishing remains manual: no step of this procedure asks for it.

Signed and staged: `dist/0.3.3/` holds all seven artifacts with a `.bundle` and `.sha256` each,
plus `SHA256SUMS`, `MANIFEST.txt` and both SBOMs. Signatures spot-checked here against the key
`dl.cameodb.com` serves rather than taken from the manifest's own "signed" column —
`cosign verify-blob` returns `Verified OK` for `windows/cameodb.exe`, `mac/cameodb` and
`linux/cameodb`. The staged `mac/cameodb` is still `b90f335b`, the binary the suite ran against.

`publish.sh` has copied everything into the `cameodb-web` checkout: 17 files replaced and the six
0.3.3 `.deb`/`.rpm` files added, with `public/downloads/MANIFEST.txt` now reading `CameoDB 0.3.3`
at the same commit.

**Recorded error — a posture check had gone stale and failed against correct behaviour.**
`oversized single record on /document/stream is rejected` asserted `413`; the endpoint answers
`200` and reports the refusal as a reason on the line. The behaviour is right and the check was
wrong. The stream handler commits micro-batches as the body arrives, so refusing the whole
request with a status abandons an import that has already written documents it can no longer
report — a bare `413`, no counts, nowhere to resume — and it was changed to answer the way
`_bulk` answers a bad row. The check dates from `fda841e` and was never updated, so it reported a
defect that did not exist while no longer covering the one it was written for: that an oversized
record is not *written*. It now asserts the response body — `items_written` and the reason text —
because a `200` that quietly wrote the record would satisfy a status check. Confirmed against a
live node before changing it: `items_written` is `0` and the reason reads
`line 1: exceeds the 1 MB single-record limit`. The two sibling checks still answer `413`
legitimately, from the wire-level body limit, and `RSS stayed bounded` holds at 35 MB.

The same drift had reached `docs/API_REFERENCE.md`. The streaming-write response was documented
as `took_ms` and `items_received`, neither of which the server emits, and omitted `status`,
`lines_received` and `batches`, all three of which it does; `_bulk` was documented with `took_ms`
for what is `duration_ms`. A client written against that page would have broken on fields it
never receives. Both corrected against a live 0.3.3 node.

The lesson for the procedure: a check that asserts a status code goes stale silently when the
contract moves to the body, and it fails *loudly in the wrong direction* — the suite accuses the
product. Prefer asserting the answer over the envelope.

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119 (hickory-proto 0.25.x,
transitive via libp2p 0.56.0, needs hickory-proto >=0.26.1), RUSTSEC-2024-0436 (`paste`
unmaintained, transitive via libp2p → if-watch). All three review-by 2026-11-01, so none was
renewed for this release; `deps` passing is the gate that says no date has lapsed.

Skipped checks and why:
- `remote-sources` on musl and Windows (procedure step 5) — not run.
- `check-config` on the two shipped configs (procedure step 7) — not recorded.

Outstanding, and neither blocks the artifacts:
- **`cameodb-web` is not committed.** `publish.sh` only copies; the checkout is a separate repo
  and its last commit is still `96c83da` "Publish 0.3.2 binaries". 17 modified and 6 untracked
  files are sitting there (procedure step 10). Nothing is served until that is committed.
- **No `v0.3.3` tag, and no GitHub release object.** The release was tagged during the run and
  pushed to `origin` — annotated tag `01e68ab` over `ccf7a769`, the tree the artifacts were
  built from — and both the remote and the local tag were deleted on 2026-09-03. No remote
  carries it now; `upstream` never did. That leaves 0.3.3 as 0.3.0 through 0.3.2 were, none of
  which is tagged either. The artifacts do not depend on it: MANIFEST.txt records commit
  `ccf7a769`, `dl.cameodb.com` serves the signed binaries and DockerHub serves the images.

Known gaps acknowledged: yes
Signed off by: Goran Cvijanovic

## v0.3.2 — 2026-08-20

Commit: 84b5d90 (dirty at build time — the version bump and changelog move were not yet
committed when the artifacts were staged, so `MANIFEST.txt` will record a commit that predates
them; same situation as 0.3.1, and deliberate here to keep the staging tree ready for the
Windows build)
Built targets: macOS arm64, x86_64-unknown-linux-musl (binary + `cameodb_0.3.2_amd64.deb` +
`cameodb-0.3.2-1.x86_64.rpm`). **Windows outstanding.**

Validation suite, host build (macOS arm64), 2026-08-20 18:33:34 → 18:45:00:

```
binary: target/release/cameodb

  PASS deps
  PASS unit
  PASS posture
  PASS auth
  PASS tls
  PASS remote-sources
  PASS artifact
```

That binary is byte-identical to the staged `dist/0.3.2/mac/cameodb`
(sha256 `a810f9d4ef225bea54581d9abde12e77ac175ccae58170cce04d502f9ffe4adc`), so the result
describes the artifact that ships rather than a neighbouring build of it.

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS | n/a  | n/a  | workspace-wide, not per-target |
| unit           | PASS | —    | —    | 553 tests across 31 targets |
| posture        | PASS | —    | —    | 44 checks; gained an HTTP/2 section in 84b5d90 |
| auth           | PASS | —    | —    | |
| tls            | PASS | —    | —    | |
| remote-sources | PASS | —    | —    | **outstanding on musl and Windows** — trust store differs per platform, so this result does not transfer (procedure step 5) |
| artifact       | PASS | PASS | —    | see below; musl re-run at 18:56:31 against the 0.3.2 binary |

The `artifact` PASS inside the 18:33 run inspected the *0.3.1* musl binary — the only one that
existed at the time, built 2026-08-17. It passed while reporting `cameodb 0.3.1`, which is why
the suite is not by itself evidence about this version. The 0.3.2 musl binary was then checked
twice: by `artifact.sh` inside `build-musl.sh` as a build gate, and by a standalone re-run at
18:56:31. Both 8/8, both reporting `cameodb 0.3.2`. Worth teaching the suite to compare the
artifact's version against the manifests, since a stale binary passes every hardening check it
has.

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119 (hickory-proto 0.25.x,
transitive via libp2p 0.56.0, needs hickory-proto >=0.26.1), RUSTSEC-2024-0436 (`paste`
unmaintained, transitive via libp2p → if-watch). All three review-by 2026-11-01 — not due,
not renewed. `cargo audit` clean over 578 crates.

SBOM: SPDX 579 packages, CycloneDX 578 components against a 578-package `Cargo.lock`, no local
paths in either header.

`check-config` on both shipped configs (`cameodb.example.toml`, `crates/server/cameodb.toml`):
OK — 5 and 4 accepted warnings. Both gained a `limits` warning since 0.3.1, from the middle
verdict added in 5390e5f. The example config's fifth is `node_key` reporting a 0644
`./data/cameodb/node_identity.json`; that is a local untracked file (gitignored at
`.gitignore:124`) and not a property of the shipped config.

Skipped checks and why:
- `remote-sources` on musl and Windows (procedure step 5) — not run.

Not yet done, release is incomplete:
- **`dist/0.3.2/windows/cameodb.exe` does not exist.** Build it on the Windows machine and copy
  it to exactly that path, then `--stage sign`.
- `--stage sign` and `publish.sh` have not run, so there are no `.bundle`, `.sha256`,
  `SHA256SUMS` or `MANIFEST.txt` files under `dist/0.3.2/` yet.
- `cameodb-web` has not been updated.
- The version bump and changelog move are still uncommitted; commit them before signing so the
  recorded commit describes the artifacts.

Known gaps acknowledged: yes
Signed off by:

## v0.3.1 — 2026-08-16

Commit: cb1b188 (dirty at build time — the version bump and changelog move were committed
after staging; nothing else in the tree changed between build and this commit)
Built targets: macOS arm64, x86_64-unknown-linux-musl (binary + `cameodb_0.3.1_amd64.deb` +
`cameodb-0.3.1-1.x86_64.rpm`), x86_64 Windows

Validation suite, host build (macOS arm64), 2026-08-16 15:00:50 → 15:03:08:

```
binary: target/release/cameodb

  PASS deps
  PASS unit
  PASS posture
  PASS auth
  PASS tls
  PASS remote-sources
  PASS artifact
```

`remote-sources` also run inside the musl builder container against
`target/x86_64-unknown-linux-musl/release/cameodb`, invoked directly rather than through
`scripts/validate/remote-sources.sh`: the builder image (`cameo-builder-base-amd64`) has
neither `curl` nor `wget`, so the script's own reachability pre-check fails closed and skips
the whole suite silently. All four checks the script would have made were run by hand and
passed — fetched `dl.cameodb.com/cameodb.spdx.json` and a GitHub raw file, and a self-signed
cert was rejected by default and accepted only with `--insecure-source`. Worth fixing in the
builder image or the script before the next release, so this doesn't need doing by hand again.

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS | n/a  | n/a  | workspace-wide, not per-target |
| unit           | PASS | —    | —    | |
| posture        | PASS | —    | —    | |
| auth           | PASS | —    | —    | |
| tls            | PASS | —    | —    | |
| remote-sources | PASS | PASS (manual, see above) | PASS | |
| artifact       | PASS | PASS | PASS | musl binary passed `artifact.sh` inside `build-musl.sh` as a build gate |

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119 (hickory-proto 0.25.x,
transitive via libp2p 0.56.0, needs hickory-proto >=0.26.1), RUSTSEC-2024-0436 (`paste`
unmaintained, transitive via libp2p → if-watch). All three review-by 2026-11-01 — not due,
not renewed.

`check-config` on both shipped configs (`cameodb.example.toml`,
`crates/server/cameodb.toml`): OK, 3 accepted warnings each (plaintext, unauthenticated admin
API, no auth) — the documented `internal`-profile posture, unchanged from 0.3.0.

Skipped checks and why:
- None. All suites run on all targets.

Known gaps acknowledged: yes
Signed off by:

## v0.3.0 — 2026-08-11

Commit: f1285de
Built targets: macOS arm64, x86_64-unknown-linux-musl (binary + `cameodb_0.3.0_amd64.deb` +
`cameodb-0.3.0-1.x86_64.rpm`), x86_64 Windows

Validation suite, host build (macOS arm64), 2026-08-11 10:51:16 → 10:53:21:

```
binary: target/release/cameodb

  PASS deps
  PASS unit
  PASS posture
  PASS auth
  PASS tls
  PASS remote-sources
  PASS artifact
```

That binary is byte-identical to the staged `dist/0.3.0/mac/cameodb`
(sha256 `26e5c1a2c1e0e441eb83aab5565667ae0d9c90b6b229f57da1782262b870b1a8`), so the result
describes the artifact that ships, not a neighbouring build of it.

| Suite | Host build | musl | windows | notes |
|-------|-----------|------|---------|-------|
| deps           | PASS | n/a  | n/a  | workspace-wide, not per-target |
| unit           | PASS | —    | —    | |
| posture        | PASS | —    | —    | |
| auth           | PASS | —    | —    | includes the credential-leak regression probe added in 6303ec1 |
| tls            | PASS | —    | —    | |
| remote-sources | PASS | —    | —    | **outstanding on musl and Windows** — trust store differs per platform, so this result does not transfer (procedure step 5) |
| artifact       | PASS | —    | —    | host run; the musl binary passed `artifact.sh` inside `build-musl.sh` as a build gate |

Advisory exceptions reviewed: RUSTSEC-2026-0118, RUSTSEC-2026-0119 (hickory-proto 0.25.x,
transitive via libp2p 0.56.0, needs hickory-proto >=0.26.1), RUSTSEC-2024-0436 (`paste`
unmaintained, transitive via libp2p → if-watch). All three review-by 2026-11-01, so none was
renewed for this release.

Skipped checks and why:
- `remote-sources` on musl and Windows — not yet run. Required before publishing.
- `check-config` on the two shipped configs (procedure step 7) — not yet recorded.

Not yet done, release is incomplete:
- **`dist/0.3.0/windows/cameodb.exe` predates the credential fix and must be rebuilt.** It was
  copied here 2026-08-11 00:08, and 6303ec1 — which stops the API key being sent to
  user-supplied source hosts — was committed at 10:09 the same day, so the staged `.exe` cannot
  contain it. The `cameodb` binary carries the client CLI, so this affects `schema detect` and
  `data load` on Windows. The macOS and musl artifacts were rebuilt after the fix (10:45,
  10:50) and are unaffected.
- `--stage sbom` and `--stage sign` have run — `dist/0.3.0/` holds both SBOMs and a verified
  `.bundle` per artifact — but `windows/cameodb.exe.bundle` signs the stale executable above.
  Rebuilding the `.exe` invalidates that bundle and its `.sha256`; re-run `--stage sign`.
- `publish.sh` has not been committed, and `cameodb-web` has not been updated.

Known gaps acknowledged: yes
Signed off by:
