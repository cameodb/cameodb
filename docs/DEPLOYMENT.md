## 🐳 Docker Deployment

CameoDB provides configurations for both single-node and multi-node cluster deployments using Docker.

### Build Local Docker Image (Development)

`--no-push` builds every platform the push would publish — it is the rehearsal for a release,
so checking only one architecture would let the other fail for the first time mid-push — and
leaves a runnable image in the local store:

```bash
# Build amd64 + arm64, load locally, publish nothing
./scripts/build/docker-push.sh --no-push

# Or build manually
docker buildx build -t cameodb:local --load .
```

### Build and Push to DockerHub

Build multi-platform images (amd64 + arm64) and push to DockerHub:

```bash
# Build + push with latest tag
./scripts/build/docker-push.sh

# Build + push with version tag
./scripts/build/docker-push.sh 0.4.0

# Build only (no push) for testing
./scripts/build/docker-push.sh 0.4.0 --no-push
```

**Prerequisites:**
- Docker Desktop with buildx enabled
- Logged in to DockerHub: `docker login`

### Build Distribution Packages (Binary + DEB/RPM)

Build optimized binaries and packages using Docker:

```bash
# Once per machine: the builder the script uses (docker-push.sh creates it too)
docker buildx create --name cameo-builder --driver docker-container

# Build for amd64 (default)
./scripts/build/build-packages.sh

# Build for arm64
./scripts/build/build-packages.sh arm64

# Build for both architectures
./scripts/build/build-packages.sh amd64 arm64
```

**Outputs:**
- Binary: `target/{triple}/release/cameodb`
- DEB package: `cameodb_{version}_{arch}.deb`
- RPM package: `cameodb-{version}-1.{arch}.rpm`

### SBOM Generation (Software Bill of Materials)

CameoDB provides SBOM generation for supply chain security and compliance using [syft](https://github.com/anchore/syft). Both SPDX and CycloneDX formats are generated and published.

**Prerequisites:**
```bash
# Install syft 1.42.3+
brew install syft  # macOS
# Or download from: https://github.com/anchore/syft/releases
```

**Generate SBOMs (both formats):**

```bash
# From Docker image (default)
./scripts/security/generate-sbom.sh                    # latest tag
./scripts/security/generate-sbom.sh 0.4.0               # specific version

# From native binary (M1 Mac, Linux)
cargo build --release
./scripts/security/generate-sbom.sh --native

# From source code (most complete)
./scripts/security/generate-sbom.sh --source
```

**Outputs:**
- `cameodb.spdx.json` - SPDX 2.3 format (written to `scripts/security/`)
- `cameodb.cyclonedx.json` - CycloneDX format (written to `scripts/security/`)

**Verify and Inspect SBOMs:**

```bash
# SPDX - uses 'packages' array
jq -r '.packages[].name' scripts/security/cameodb.spdx.json
jq '.packages | length' scripts/security/cameodb.spdx.json

# CycloneDX - uses 'components' array
jq -r '.components[].name' scripts/security/cameodb.cyclonedx.json
jq '.components | length' scripts/security/cameodb.cyclonedx.json

# Show tool/version info
jq '.creationInfo' scripts/security/cameodb.spdx.json
jq '.metadata.tools' scripts/security/cameodb.cyclonedx.json
```

**Manual Generation (single format):**

```bash
# SPDX only
syft goranc/cameodb:latest -o spdx-json --file cameodb.spdx.json

# CycloneDX only
syft goranc/cameodb:latest -o cyclonedx-json --file cameodb.cyclonedx.json

# From a binary built on this machine
syft target/release/cameodb \
  -o spdx-json --file cameodb.spdx.json
```

**Publish SBOMs:** a release makes and publishes its own with `scripts/release/sbom.sh`. To publish one
made by hand:

```bash
# Upload both formats from scripts/security/
scp scripts/security/cameodb.spdx.json scripts/security/cameodb.cyclonedx.json \
  user@dl.cameodb.com:/var/www/dl.cameodb.com/
```

**Available at:**
- https://dl.cameodb.com/cameodb.spdx.json
- https://dl.cameodb.com/cameodb.cyclonedx.json

### 1. Single-Node Deployment

Ideal for local development and testing. This uses the `docker/docker-compose.yml` file with the default `cameodb-docker.toml` configuration. Clustering is off in it.

**Setup & Run:**
```bash
# 1. Ensure the data directory exists, and that the container's user can write to it.
#    On Linux the container runs as uid 65532; Docker Desktop maps the owner itself.
mkdir -p data/cameodb
sudo chown -R 65532:65532 data/cameodb

# 2. From the project root, start the container
docker compose -f docker/docker-compose.yml up -d --build
```

`--build` builds `cameodb:latest` from the source tree again. Without it, the image of the last build
runs, whatever changed since.

- **Access Point**: `http://localhost:9480`
- **Data Persistence**: Data is stored in the project's `data/cameodb` directory.

### 2. Multi-Node Cluster Deployment

Runs a 3-node cluster with a load balancer. This uses the `docker/docker-compose-cluster.yml` file. The nodes find each other through their seed nodes (`CAMEODB_SEED_NODES`).

**Setup & Run:**
```bash
# 1. Create data directories for each node
mkdir -p data/cameodb/node{1,2,3}
sudo chown -R 65532:65532 data/cameodb          # Linux, as above

# 2. The secret every node of the cluster shares. Without it the compose file uses a public
#    throwaway key: fine for a trial on one machine, for nothing else.
export CAMEODB_CLUSTER_PSK=$(openssl rand -hex 32)

# 3. From the project root, start the cluster
docker compose -f docker/docker-compose-cluster.yml up -d --build
```

- **Access Points**:
  - **Load Balanced**: `http://localhost:9480` (via NGINX)
  - **Node 1 (Direct)**: `http://localhost:9481`
  - **Node 2 (Direct)**: `http://localhost:9482`
  - **Node 3 (Direct)**: `http://localhost:9483`
- **Data Persistence**: Each node's data is stored in a separate subdirectory within `data/cameodb/`.
- **Swarm Configuration**: `CAMEODB_CLUSTER_ENABLED`, `CAMEODB_CLUSTER_NAME`, `CAMEODB_CLUSTER_PORT`, `CAMEODB_SEED_NODES` (whom to dial), `CAMEODB_CLUSTER_NODES` (every member, so the node knows whom to wait for) and `CAMEODB_CLUSTER_PSK`. Name, nodes and PSK are the same on every node; keep the PSK, since a node restarted with another cannot join. A clustered node outside profile `local` does not start without one.
- **A node's data directory is its identity.** `node_identity.json` lives in it, beside the shards. A node restarted with its directory rejoins as itself; one started with an empty directory is a new node — refused while the cluster holds an index (below) — and its old identity stays on every node's ring. Until there is an operation to remove it, the old identity's key ranges cannot be written: single writes to them answer `503` naming it. Data on a lost node is not on any other: there is no replication yet. Keep each node's data directory, and restore it whole rather than starting a node empty.
- **An index is created once every node knows every other's shards.** Nodes tell each other which shards they hold when they connect. Until each has heard from every node in `cluster_nodes`, a first write to a new index and `PUT /api/{index}/_config` answer `503`, whichever node is asked, and a node still waiting for a peer it is connected to, or not in sync with one, reports `yellow` with the peer and the reason under `nodes_not_ready`. It takes a fraction of a second after the last node starts; a script that creates indexes right after a start should retry a `503`.
- **A cluster that holds an index takes in no new node.** A node the members have never known brings shards of its own, and taking them in would hand it key ranges whose documents stay where they are: a later write of an existing id would land on the new node and leave the old copy behind. So while any index exists, on whichever member, all of them leave such a node's shards out of their ring and tell it why; the node stops with that reason and a failing exit status. Grow a cluster before it holds data, or start a new one; a node restarted on its own data directory is never refused. An index dropped while a member was away does not count, once that member can hear of it: should every member that knows of the drop be down when it returns, a node that joined meanwhile stops, and has to be started again when one of them is back.
- **Two clusters with the same key stay apart.** A cluster gets an ID of its own as soon as all of `cluster_nodes` are up and know each other, `cluster_id` in `/_cluster/health`, and each member keeps it in its data directory. (With no `cluster_nodes` it gets it with its first index.) When nodes of two clusters meet, by a wrong seed or a copied configuration, neither stops: each leaves the other's nodes out, serves its own data, and is `yellow` with those nodes under `nodes_not_ready`, until the wrong seed is gone or one of the two has another `psk`. That holds for clusters without any index too, so two that were formed apart cannot be joined into one: to move a node from one cluster to another, start it on an empty data directory. A cluster that is not whole yet, and a new node, belong to none: refused by a cluster that holds an index, they stop. So bring a new cluster up whole before other nodes can reach it.
- **Every node of a cluster has the same `cluster_name`.** A new node with another name is left out, by the members and by itself, and neither stops: each is `yellow` and names the other under `nodes_not_ready` with its `cluster_name`. Correct the name and start the node again. Give each cluster its own name, so that a node that reaches the wrong one is left out from the first moment. Members that know each other already stay together whatever their names, so an upgrade from 0.3, which compared none, parts no cluster; each logs a warning, and the names can be made the same one node at a time.

### Moving a node to another machine

When a machine fails and its disks are sound — or its data directory is restored whole from a
backup taken while the node was stopped — the node can be started on another machine, with
another address, and rejoin as itself. Its identity, `node_identity.json`, and its libp2p key are
in the data directory, so the cluster sees the same node with the same shards, not a new one (a new
one is refused while the cluster holds an index; see above).

1. **Make sure the old machine cannot start the node again.** Nothing stops two copies of one node
   on two machines from both running, and two copies accept different writes for the same keys.
   Take the old disks out, or keep the old machine off the network until it is wiped.
2. **Bring every directory in `storage.data_paths` over whole**, at the paths the new machine's
   configuration names: the shard directories, `_system`, `metadata.redb` and `node_identity.json`
   together. A partial copy is not this node. Give them to the user the node runs as:
   `sudo chown -R cameodb:cameodb <path>` for the packages.
3. **Configure the new machine as the old one was**, except for its own addresses: `bind_address`
   under `[network.http]` and `[network.cluster]`, and the same `cluster_name` and PSK. `seed_nodes`
   lists the other members, which is how it finds them — nothing needs to know its new address in
   advance.
4. **Release the old machine's claim**, if the node there did not stop cleanly: its `cameodb.owner` is in
   the directory, names the old host, and the start is refused until it is removed. With step 1 certain,
   run `sudo -u cameodb cameodb unlock <path>` for each data path; see
   [One process per data directory](#one-process-per-data-directory).
5. **Start it.** It dials its seeds; the members learn its new address from that connection, one that was
   itself away meanwhile from any member that has it, and
   their node registry, and the snapshot they keep of it, takes the new address. Check
   `/_cluster/health` on every node: `connected_nodes` and `total_nodes` as before the failure
   (the node is counted once, under its new address), and `cluster_total_shards` unchanged.
6. **Correct the other nodes' configuration**: replace the old address in their `seed_nodes` and
   `cluster_nodes`, and restart them one at a time when it suits. Until then they run on, but one that
   loses every peer redials its `seed_nodes`, and a stale address there can keep it cut off. Seeds given
   as DNS names need only the DNS changed: the name is looked up at each dial.

`scripts/validate/cluster.sh` rehearses this: its *moved disks* phase starts node3's data
directory under another hostname and checks the identity, the documents, the node count, and a
member restarted afterwards. It stops the node cleanly first, so it does not meet step 4.

### One process per data directory

A data directory serves one process at a time. Two processes writing the same redb files damage
them — this is how a `metadata.redb` was found damaged on 2026-11-03 — so a node claims every
directory in `storage.data_paths` before it reads anything there, and `cameodb compact` does the
same:

- `cameodb.lock` is held with an exclusive OS lock for the life of the process, and released by
  the OS however the process ends.
- `cameodb.owner` names the holder — host, process id, start time, version, node — and is removed
  on a clean exit.

A second process is refused with the holder's name. **Containers and bind mounts:** a container
on macOS or Windows (Docker Desktop, OrbStack), WSL2 on `/mnt/c`, and some NFS mounts reach the
directory through a layer that does not carry the OS lock, so a node in a container and a node on
its host could otherwise both open the same files. The owner record crosses that layer: a record
naming another host refuses the start, and a container's host name is its own.

After an unclean exit — a crash, `kill -9`, a power loss — the record stays behind:

- a start on **the same host** (a restarted container keeps its host name) takes it over and logs
  the stale record;
- a start on **another host** (a container *re-created* after a crash has a new host name) is
  refused until the record is removed. Once the process it names is known not to be running:

```bash
cameodb unlock /data/cameodb      # shows the record, then removes it
```

`unlock` refuses while a process on this machine holds the directory. Neither file is part of a
backup: restore without them, or remove a restored `cameodb.owner` with `unlock`.

### Custom Data Directory Setup

To keep the data on a disk of its own, move it there with the node stopped. A node pointed at an **empty**
directory is a new, empty node, whatever the old directory holds.

**Installed from a package**, with `/data01/cameodb` as the example:

```bash
sudo systemctl stop cameodb
sudo mkdir -p /data01
sudo cp -a /var/lib/cameodb /data01/cameodb      # -a keeps owner and modes
sudo editor /etc/cameodb/cameodb.toml            # [storage] data_paths = ["/data01/cameodb"]
sudo -u cameodb cameodb check-config -c /etc/cameodb/cameodb.toml
sudo systemctl start cameodb
```

Remove `/var/lib/cameodb`'s contents once the node serves from the new place.

**In Docker**, the container sees `/data/cameodb` whatever the host calls it, so `data_paths` stays as it is
and the volume changes:

```bash
docker compose -f docker/docker-compose.yml down
sudo mkdir -p /data01 && sudo cp -a data/cameodb /data01/cameodb
sudo chown -R 65532:65532 /data01/cameodb
# in docker/docker-compose.yml:  - /data01/cameodb:/data/cameodb
docker compose -f docker/docker-compose.yml up -d
```

### Common Docker Commands

```bash
# From the project root; docker/docker-compose-cluster.yml for the cluster

# Check status
docker compose -f docker/docker-compose.yml ps

# View logs
docker compose -f docker/docker-compose.yml logs -f

# Stop and remove containers; the data stays in its directory
docker compose -f docker/docker-compose.yml down
```

## 🔐 Securing a Deployment

Authentication is off by default, and a `local` node is allowed to stay that way. Anything
reachable from another host should not.

### Before you start the node

```bash
cameodb check-config -c /etc/cameodb/cameodb.toml
```

One line per rule, non-zero exit on any failure — run it in the deploy step, before the
service starts. A node whose config contradicts its `[node] profile` refuses to boot rather
than starting in a posture you did not ask for; `external` will not start without TLS,
authentication, and `/_admin/*` disabled.

The check also fails a node that is reachable off-box with authentication off — a failure the
node itself only warns about, so a deploy step catches it and an upgrade does not stop a node
over a value nobody wrote. Add `--allow-unauthenticated` to accept that exposure on the
invocation; the packaged systemd unit passes it on its own `ExecStartPre` line for that reason.
See
[Configuration → Security and Posture](CONFIGURATION.md#security-and-posture).

### Key material on disk

The DEB and RPM create `/etc/cameodb/keys` owned by `root:cameodb`, mode `0750`: the service
reads the digests and cannot change them. On another install, create it the same way with
`sudo install -d -o root -g cameodb -m 750 /etc/cameodb/keys`.

```bash
# Writes the digest for the server, and the key for whoever will use it; neither is ever
# overwritten. The key is 0600. The digest is 0640 in the group of its directory — here
# cameodb — so the service reads it as written.
sudo cameodb keygen --role writer --label ingest --allowed-indexes logs \
  --hash-out /etc/cameodb/keys/ingest \
  --key-out /root/ingest.key

# And an admin key of your own: without one in force, the node refuses every reload of its keys.
sudo cameodb keygen --role admin --label ops \
  --hash-out /etc/cameodb/keys/ops --key-out /root/ops.key

# Hand /root/ingest.key to its owner over a channel you trust, then remove it.
```

```toml
[security]
enabled = true

[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/ingest"
role = "writer"
label = "ingest"
allowed_indexes = ["logs"]

[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/ops"
role = "admin"
label = "ops"
```

| File | Mode | Owner | Why |
|------|------|-------|-----|
| `/etc/cameodb/keys/` | `750` | root:cameodb | Created by the packages. The service lists and reads it, and cannot add to it |
| `/etc/cameodb/keys/*` | `640` | root:cameodb | Read at startup and on reload. A digest is not secret, but a **writable** one lets anyone mint themselves a role — CameoDB warns if group or others can write it |
| `/etc/cameodb/cameodb.toml` | `640` | root:cameodb | Holds digests and paths, never a key |
| A client's key file | `600` | the human or service using it | This one *is* the credential. The client warns if anyone else can read it |

Only digests ever reach the server. A key exists in the clear exactly twice: on the terminal
that minted it, and wherever its holder stores it.

### Keys provisioned through the node

A service that signs users up — a portal — mints and revokes their keys through the node
instead of a person editing files. It holds one `provisioner` key, which manages keys and
reaches no data; the node writes the keys it mints to files under `/etc/cameodb/keys.d`,
which the packages create writable by the service, and reloads them at once.

```bash
# Once, as the operator: the provisioner key, kept with the operator's own keys.
sudo cameodb keygen --role provisioner --label portal \
  --hash-out /etc/cameodb/keys/portal --key-out /root/portal.key

# And an admin key, if the node has none yet.
sudo cameodb keygen --role admin --label ops \
  --hash-out /etc/cameodb/keys/ops --key-out /root/ops.key
```

```toml
include = ["keys.d/*.toml"]

[security]
enabled = true

[security.managed_files]
dir = "keys.d"
keys = "keys.toml"               # users and agents, each scoped by its own allowed_indexes
tenant = "{tenant}.toml"         # companies as tenants; leave it out where there are none
groups = "groups.toml"           # groups of indexes that scopes name as @group; likewise

[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/portal"
role = "provisioner"
label = "portal"

[[security.api_keys]]
key_hash_file = "/etc/cameodb/keys/ops"
role = "admin"
label = "ops"
```

**The admin key is not optional.** A change made through the API is read back with the rest of the
configuration before it is written, and a configuration in which no key holds `node-admin` is refused: with
the portal's key alone, the node starts and then refuses every key the portal asks for.

```bash
# What the portal does, here through the client; it can call the HTTP API directly.
cameodb client --api-key-file portal.key keys create --role writer \
  --label jane@company.com --indexes 'docs-*' --key-out jane.key
cameodb client --api-key-file portal.key keys list
# A subscription change: the same key, new indexes (PATCH /_keys/{key_id}).
cameodb client --api-key-file portal.key keys set-indexes 6eb82d35 --indexes 'docs-*,reports-*'
# A pause and a fixed term, the same key throughout: suspended, resumed, given an expiry.
cameodb client --api-key-file portal.key keys update 6eb82d35 --suspend
cameodb client --api-key-file portal.key keys update 6eb82d35 --resume --expires-at 2027-03-31T23:59:59Z
cameodb client --api-key-file portal.key keys revoke 6eb82d35
# Indexes with no common prefix, gathered once and named by every key that needs them.
cameodb client --api-key-file portal.key groups put bulletin --indexes 'bulletin_hr,bulletin_it'
cameodb client --api-key-file portal.key keys create --role reader \
  --label ana@company.com --indexes '@bulletin' --key-out ana.key
# The publisher whose data that is becomes a tenant, and owns the indexes loaded before it.
cameodb client --api-key-file portal.key tenants put publisher --indexes '@bulletin'
cameodb client --api-key-file portal.key tenants adopt publisher bulletin_hr
# The publisher manages its own people: the portal mints its first administrator, which mints,
# re-scopes and revokes the publisher's keys from then on.
cameodb client --api-key-file portal.key tenants create-key publisher --role provisioner \
  --label it@publisher.com --key-out publisher-admin.key
cameodb client --api-key-file publisher-admin.key tenants create-key publisher \
  --role maintainer --label ops@publisher.com --key-out ops.key
# The whole company paused, its keys, scope and indexes kept, and resumed.
cameodb client --api-key-file portal.key tenants put publisher --suspend
cameodb client --api-key-file portal.key tenants put publisher --resume
```

| File | Mode | Owner | Why |
|------|------|-------|-----|
| `/etc/cameodb/keys.d/` | `750` | cameodb:cameodb | Created by the packages; the node writes managed key files here |
| `/etc/cameodb/keys.d/*` | `600` | cameodb | Written by the node, a temp file renamed into place; a hand edit lasts until the next change through the API |

The portal's key is the operator's: it lives in `keys/` or `cameodb.toml`, which the node
cannot write, and the API mints only `maintainer`, `writer` and `reader` keys — a maintainer
only with a scope, its own or its tenant's — and a provisioner only into a tenant, where it
administers that tenant alone. A portal can never mint itself an admin or another portal.
Rotate it like any key. `allowed_tenants` on it bounds it to some tenants; `allowed_indexes` on
it bounds what it grants — every key it mints or changes, and every tenant scope it sets, must
lie within that list, so a portal for one product cannot hand out keys to another's indexes. A
tenant's administrator changes nothing the portal decides — the tenant's settings and scope,
which indexes it owns, groups — and `max_keys` on the tenant bounds how many keys it mints.

**Give every key the portal mints an `allowed_indexes` list.** A key without one reaches every
index — beside tenants, every tenant's too, since a tenant's scope bounds its own keys and
reserves nothing from anyone else. Naming a tenant's index in an individual's list is how it is
shared.

On Windows the MSI creates `C:\ProgramData\CameoDB\keys.d` with the service allowed to
write it; the same `include` and `[security.managed_files]` lines work unchanged, since paths
are relative to the config file. A file changed there reloads the keys by itself.

### OAuth for MCP clients

For users who connect ChatGPT, claude.ai or Claude Desktop by URL rather than by pasting a header,
turn on [`[security.oauth]`](CONFIGURATION.md#oauth-for-mcp-clients-securityoauth): they sign in
once on the node's own page with the key they already hold — a key minted by hand, or by a portal
through `/_keys`.

```bash
# The signing secret: 0640 in the group of /etc/cameodb/keys, like a key's digest. It is a
# credential — anyone holding it can mint tokens for any key — so it never leaves that folder.
sudo cameodb keygen --oauth-secret-out /etc/cameodb/keys/oauth-signing
```

```toml
[security.oauth]
enabled = true
issuer = "https://db.example.com"
signing_key_file = "/etc/cameodb/keys/oauth-signing"
```

- **Behind a proxy**, `issuer` is the public URL, and the proxy passes `/.well-known/*` and
  `/oauth/*` to the node with everything else. A proxy that forwards every path needs no change.
- **On a cluster**, copy the same secret file to every node and give them the same `issuer`: the
  node holds no OAuth state, so any node redeems a code another issued. Revoking a key reaches
  tokens on the nodes its revocation reaches.
- **Rotating the secret** signs every client out; users sign in again with their key. Write a new secret
  file, point `signing_key_file` at it on every node, and restart each: a reload does not read
  `[security.oauth]` again.
- Users add the connector with the URL `https://db.example.com/mcp` and no header. Clients that
  take a header — Claude Code, scripts — keep using the key directly.

### Configuring from the environment

For a node whose config comes from a secret manager rather than a file, one key can be
supplied entirely through the environment:

```ini
# /etc/cameodb/cameodb.env  (0640 root:cameodb)
CAMEODB_SECURITY_ENABLED=true
CAMEODB_API_KEY_HASH=sha256:1db44a37dcf74ef70439a8887862839803d9686a41fe7c9d75d8fdfa0c72cdb1
CAMEODB_API_KEY_ROLE=admin
```

```ini
# systemctl edit cameodb
[Service]
EnvironmentFile=/etc/cameodb/cameodb.env
```

There is no `CAMEODB_API_KEY` on the server side on purpose: a node never needs a key in the
clear. That variable belongs to the client.

### TLS certificate renewal

A node serving HTTPS itself (`[network.http.tls]`) re-reads its certificate and key on the same
SIGHUP, so `systemctl reload cameodb` from the renewal tool's deploy hook installs a renewed
certificate without a restart; see
[TLS certificate renewal](CONFIGURATION.md#tls-certificate-renewal). Behind a proxy that holds
the certificate, such as Caddy, the node has none to renew.

### Rotation

Keys are read at startup and re-read on demand: `POST /_admin/keys/reload` (a `node-admin`
route) or SIGHUP — `kill -HUP`, or `systemctl reload` on a unit carrying
`ExecReload=/bin/kill -HUP $MAINPID`, which the shipped unit has. Rotating without a
restart:

1. `keygen` the replacement and add it as a second `[[security.api_keys]]` entry
2. Reload — the node now accepts both keys
3. Move clients across
4. Remove the old entry and reload again

Rolling this across a cluster is a rolling reload, one node at a time; a node with the new
key configured still accepts the old one until step 4. A reload that would leave no key
holding `node-admin` is refused, as is any configuration the node could not boot with —
the ring already in effect keeps deciding requests in both cases.

A file in an `include` folder, such as `keys.d`, needs no reload: the node watches those folders and reads a
change within a second. It does not watch the digests in `keys/`. And a reload covers keys, tenants, groups and,
by SIGHUP, the certificate. A change to `[security.limits]`, `[security.audit]`, `[security.oauth]` or
`implicit_index_creation` is reported as not applied and waits for a restart, as does everything outside
`[security]`.

### The audit trail

Off by default. Turned on, it answers who read which index and how much each key wrote —
which is the question an incident asks and the one nothing else here can answer.

```toml
[security.audit]
enabled = true
file = "/var/log/cameodb/audit.jsonl"
max_file_bytes = 104857600      # rotate past 100 MiB
max_files = 5                   # keep .1 … .5, oldest deleted
```

Operational points:

- **The file is written by the node**, which creates the parent directory if needed and
  rotates in place. It needs write access to that directory as the user the service runs as
  — for the packaged systemd unit that is `cameodb`. The DEB and RPM create
  `/var/log/cameodb` for it, `cameodb:cameodb` `0750`; elsewhere, `install -d -o cameodb -g
  cameodb -m 750 /var/log/cameodb` before first start.
- **Do not point `logrotate` at it.** Rotation is internal, by size; an external rotator that
  renames the active file leaves the node writing to a file nobody can find until restart.
- **In a container, put it on a mounted volume.** A path inside the container's own
  filesystem is exactly as durable as the container.
- **Budget for volume by shape, not by request rate.** Reads and admin actions cost a line
  each; writes are counted per key and index per `rollup_secs`, so ingest volume barely moves
  the file. A read-heavy deployment is the one to size for.
- **Without `file`, the trail is memory only** — `buffer_capacity` records, readable at
  `GET /_admin/audit`, gone on restart.
- **Watch `dropped`.** `GET /_admin/audit` reports a running total of records lost to a full
  writer queue; non-zero means the trail has gaps, and a `gap` record marks each one. It
  should be zero.

Every record is also emitted on the `tracing` target `cameodb::audit`, so a deployment
already shipping logs can route the trail with `RUST_LOG=warn,cameodb::audit=info` and skip
the file entirely.

Settings reference: [CONFIGURATION.md](CONFIGURATION.md). Record shapes and the endpoint:
[API_REFERENCE.md](API_REFERENCE.md).

### What this does not cover

Worth stating plainly before you rely on it:

- **Cluster peers are trusted by the PSK, not by API keys.** Peer-to-peer traffic is
  kameo-over-libp2p with Noise, and `allowed_indexes` is not a defense against a compromised
  cluster member — it is enforced at the HTTP/MCP ingress, where identity exists.
- **The cluster PSK has no rotation path.** Changing it means stopping every node.
- **No lockout or throttle on failed authentication.** Against a 256-bit key it buys nothing
  and is itself a denial-of-service lever. Refusals are counted and logged instead.
- **The audit trail is not tamper-evident.** It is a file the node writes; nothing signs or
  chains the records. Ship it off the node if you need it to survive the node.
- **An OAuth token cannot be revoked on its own.** It ends when it expires, or with the key it came from.
- **Keys minted through the node live on that node.** In a cluster, `/_keys`, `/_tenants` and
  `/_groups` change the node that received the call; broadcasting them is planned, not built. Provision
  a single node, or call every node.

## 🐧 Production Deployment with systemd

CameoDB ships with a systemd service file (`crates/server/cameodb.service`) configured for production workloads with jemalloc memory tuning.

**Installing.** The DEB enables the service and starts it. The RPM leaves both to you:
`sudo systemctl enable --now cameodb`. Both restart a node that was running when they upgrade it. Coming from
0.3, read [Upgrading data from 0.3](#upgrading-data-from-03-one-file-per-index) **before** installing: the
first start of 0.4 converts the data.

**Removing.** `apt remove` and `dnf remove` leave the data and a config you edited. `apt purge cameodb` **deletes the
data**: `/var/lib/cameodb`, `/etc/cameodb`, `/var/log/cameodb` and the `cameodb` user.

**Stopping.** `systemctl stop cameodb` ends requests, commits, and closes every index's file, which takes seconds.
What does not end is given up after 120 s, so the service file has systemd wait 150 (`TimeoutStopSec`), as the compose
files do (`stop_grace_period`). `docker stop` waits 10 s unless told otherwise: `docker stop -t 150 <container>`. A second
signal ends the node at once. A node killed before its files are closed loses nothing it acknowledged, but with
`quick_repair = false` its next start [reads each file whole](CONFIGURATION.md#what-quick_repair-decides).

### Jemalloc Memory Tuning

CameoDB uses `tikv-jemallocator` as its memory allocator on Linux. The service file sets `MALLOC_CONF` for optimal performance with pinned shard threads:

```ini
Environment=MALLOC_CONF=background_thread:true,percpu_arena:percpu,oversize_threshold:0,dirty_decay_ms:2000,muzzy_decay_ms:0
```

| Setting | Value | Purpose |
|---------|-------|---------|
| `background_thread:true` | — | Background purging doesn't block writer threads |
| `percpu_arena:percpu` | — | One arena per CPU core, optimal for pinned shard threads |
| `oversize_threshold:0` | — | All allocations share per-CPU arenas |
| `dirty_decay_ms:2000` | 2s | Dirty pages held for 2s before background purge (tuned for 8-32 parallel writers) |
| `muzzy_decay_ms:0` | immediate | Muzzy pages released immediately |

To override per-deployment, use `systemctl edit cameodb` rather than editing the packaged service file:

```bash
sudo systemctl edit cameodb
# Add:
[Service]
Environment=MALLOC_CONF=background_thread:true,percpu_arena:percpu,oversize_threshold:0,dirty_decay_ms:1000,muzzy_decay_ms:0
```

### Admin Memory Operations

CameoDB exposes memory management endpoints for runtime diagnostics and manual intervention:

```bash
# On a node with authentication enabled these need a key holding node-admin,
# which in practice means an admin key: -H "Authorization: Bearer $CAMEODB_API_KEY"

# Get process + jemalloc memory statistics
curl -s http://localhost:9480/_admin/memory

# Trigger decay-based memory purge (respects dirty_decay_ms)
curl -s -X POST http://localhost:9480/_admin/memory/purge

# Trigger aggressive purge (bypasses decay timers)
curl -s -X POST 'http://localhost:9480/_admin/memory/purge?force=true'
```

Or through the client, which reads `CAMEODB_API_KEY` / `--api-key-file` itself:

```bash
cameodb client admin memory stats
cameodb client admin memory purge --force
```

These endpoints are useful after large bulk ingestions to verify memory has been returned to the OS, or during memory pressure investigations.

### Reclaiming Disk After a Large Delete

Deleting documents does not shrink the data files. redb, which holds the documents, keeps the
freed space inside the index's `store.redb` (one per index in each shard,
`shard-<uuid>/<index>/store.redb`) and reuses it for later writes, but never returns it to the
filesystem. Dropping a whole index needs none of this: its directory is deleted, and its space
is back at once. Return what deleted documents left with the node stopped:

```bash
systemctl stop cameodb
sudo -u cameodb cameodb compact -c /etc/cameodb/cameodb.toml --dry-run   # what each file would give back
sudo -u cameodb cameodb compact -c /etc/cameodb/cameodb.toml
systemctl start cameodb
```

Run it as the user that owns the data directory, as here: files that `--rewrite` makes belong to whoever ran
it, and the service cannot open one of root's. It refuses to start
while a node holds its data directories — a node in a container included, see "One process per
data directory" — rewrites each file in place so it needs no free disk of its
own, and took about 1.5 s per GB in testing (1,028 MB → 310 MB per shard after deleting 75%).
It works on up to eight files at once, with a 256 MB cache for each: four 1.4 GB shards took
18 s and peaked at 1.5 GB of memory, against 29 s one at a time. The work is bound by the disk,
not the CPU, so on a spinning disk or a server busy with other work, give a lower `--jobs N`. A shard the node did not close cleanly is repaired first, which takes
longer.

**One index at a time.** `--index <NAME>` limits the run to that index's `store.redb` in each
shard; give it again for more indexes. It works with `--dry-run` and `--rewrite` too:

```bash
sudo -u cameodb cameodb compact -c /etc/cameodb/cameodb.toml --index logs --dry-run
sudo -u cameodb cameodb compact -c /etc/cameodb/cameodb.toml --index logs
```

Data a 0.3 node left keeps every index of a shard in one file, so `--index` refuses until
`cameodb migrate` (or one start of the node) has given each index its own; a name with a file
in no shard is refused too, rather than compacting nothing.

**Interrupting it is safe, and running it again continues.** Ctrl+C lets the files in
progress finish, starts no more, and lists the ones it did not reach; run `compact` again to
do them. Every step inside a file is a committed transaction, so nothing is lost even if it is
killed outright — a second Ctrl+C stops at once — but a file stopped mid-compaction is
repaired in full the next time anything opens it, `compact` or the node.

**What to expect from a small delete.** `compact` ends a file at the size `--dry-run`
reports: the pages still holding data. A delete of a few percent of a shard gives back about
that few percent, and less while ingest keeps running, because new writes reuse the freed
pages before compaction can return them. A shard of 1.6 TB with a few percent of its
documents deleted came down by 0–6% per file. If a file ends well above its `--dry-run`
size, the space is there but compaction could not move a page into it; that is the case for
`--rewrite`, below. If it ends at its `--dry-run` size, the file holds that much data and
neither form will make it smaller.

#### `--rewrite`: copy each file into a new one

```bash
systemctl stop cameodb
sudo -u cameodb cameodb compact -c /etc/cameodb/cameodb.toml --rewrite --dry-run   # sizes, and which files have room
sudo -u cameodb cameodb compact -c /etc/cameodb/cameodb.toml --rewrite             # original deleted once the copy is in place
sudo -u cameodb cameodb compact -c /etc/cameodb/cameodb.toml --rewrite --keep      # original kept as store.redb.old
systemctl start cameodb
```

`--rewrite` copies every table of a file into `store.redb.rewrite` beside it, checks each
table's row count, compacts the copy, and renames it over `store.redb`. Until that rename the
original is only read, so at every moment `store.redb` is one complete file or the other. It
does not depend on how the old file's free space is laid out, and for a file whose documents
are all compressed already it ends at the size in-place compaction can reach.

It is also what compresses documents written before compression existed. A node compresses a
document when it writes it, so a data directory from 0.3.9 or earlier keeps its documents as
they were until each is next written. A rewrite compresses every document of every index as it
copies, against a dictionary built from that index's first documents, and the file ends
correspondingly smaller. It compresses with the method the config names,
`[storage] document_compression` — LZ4 unless set — whatever each row was written with, so a
rewrite is also how a data directory moves from LZ4 to zstd or back in one pass, and the dry run
reports what that move would save. `compact --dry-run` measures in-place compaction, which compresses
nothing, so it does not show this: `compact --rewrite --dry-run` does. It compresses a sample of
each index's documents and reports the size the file would end at, an estimate from the sample
that is usually within a third of the result. The free disk it checks for is still the size of the
data as it lies now.

- **Free disk.** Each copy needs about the size `--dry-run` reports, on the same filesystem as
  the file. That is checked before each file starts, and a file without room is left alone
  and named in the summary. Rewrites run one at a time unless `--jobs N` says otherwise;
  several at once on one filesystem share its free space rather than each counting all of it.
- **`--keep`.** The original stays beside each file it rewrites, as `store.redb.old`, and
  `metadata.redb.old` and `_system/store.redb.old` for the node's own (a hard link, taking no extra space
  until the rename), and goes on taking its full size until deleted: start the node, check
  it, then `rm` the `.old` files. With `--keep` the disk fills as the run goes on, so a run over
  many large files can stop for lack of room partway; delete the `.old` files kept so far, or
  rerun without `--keep`. A `store.redb.old` left from an earlier run is never overwritten.
- **Interrupting.** Ctrl+C abandons the copies in progress and deletes them; the originals are
  as they were. A copy left by a killed run is deleted when the next rewrite of that file
  starts.

The search index (the Tantivy segments beside each `store.redb`) is not affected by `compact`. Its deleted documents go when its
segments merge, and that can be asked for while the node runs, per index:

```bash
curl -s -X POST http://localhost:9480/_admin/index/<index>/merge   # or: cameodb client admin index <index> merge
```

It returns at once, with what it started, and each shard logs `Merge complete` with its size
before and after. It needs free disk for the merged segment while it runs. See the API
reference for the report.

### Upgrading data from 0.3: one file per index

A 0.3 node keeps one `store.redb` per shard for every index, and the Tantivy indexes under
`indices/`. From 0.4 each index has its own file, in its own directory:

```text
shard-<uuid>/
├── _registry.redb        the indexes the shard holds, and the drop markers
└── <index>/
    ├── store.redb
    └── <Tantivy segments>
```

The node upgrades each shard itself on its first start, one shard at a time and before the shard
opens, and prints `Upgrading <shard> …` and `Upgraded <shard> in …` on the console and in the
log. **Stop the node and take a backup of the data directory before installing the package**: installing it over
a running node restarts that node, which upgrades the data at once, and there is no way back but a backup. To
have the upgrade done and seen before the node is back, run it with the node stopped:

```bash
systemctl stop cameodb
cp -a /var/lib/cameodb /backup/cameodb-0.3     # or a snapshot of the disk
# install the new package; a stopped node stays stopped
sudo -u cameodb cameodb check-config -c /etc/cameodb/cameodb.toml    # names any setting that moved or is gone
sudo -u cameodb cameodb migrate -c /etc/cameodb/cameodb.toml
systemctl start cameodb
```

**With `quick_repair = false`, end the writes and searches first and wait until the 0.3 node is quiet.** After each commit
it opens the segments of the index again, and stopped while it does, it leaves the shard's file open although it ends
normally: the next start repairs the file by reading it whole, hours for terabytes. It is quiet when this shows nothing
for some minutes:

```bash
sudo env LC_ALL=C pidstat -d -t -p $(pidof -s cameodb) 5 | \
  awk '/warmup-shard|writer-shard|cameodb-read/ && ($5>0 || $6>0)'
```

**The configuration 0.3 installed works as it is.** If you changed `/etc/cameodb/cameodb.toml`, it stays: the RPM puts
the new default beside it as `cameodb.toml.rpmnew`, and for the DEB `dpkg` asks and proposes to keep yours. The one 0.3
installed sets five settings that are gone and never did anything; the node ignores them and names them when it starts
([The settings that are gone](CONFIGURATION.md#the-settings-that-are-gone)). What stops the node, before anything is
upgraded, is one of the four limits still under the name it had before 0.3.3: `check-config` fails on it and says
[where it went](CONFIGURATION.md#the-spellings-these-replaced).

`migrate` claims the data directories as the node does, so it refuses while a node holds them.

**A cluster** is upgraded one node at a time: nodes of 0.3.11 and 0.4 work together meanwhile. Wait until
`/_cluster/health` of every node is `green` before the next one.

- **What it costs.** The index directories move up by renames, and each shard's file becomes the
  file of the index with the most rows in it, by a rename: no copy, whatever its size. Every
  other index of the shard has its tables copied into a file of its own, each table's row count
  checked, then deleted from the original in one transaction. So the upgrade needs free disk for
  the copies of the smaller indexes only, and takes about as long as copying them: in testing,
  280 MB/s, and a shard of one 5.6 GB index and four small ones upgraded in 0.3 s. What the
  copied indexes took in the original stays in it as free space, which its index reuses as it
  grows; `cameodb compact --index <NAME>` gives it back to the disk. A copy the disk has no room
  for stops the upgrade with an error and is deleted; the original is as it was. Free space and
  run it again.
- **A node does not start on a shard it could not upgrade.** It exits with the error, which names
  the shard and what is in the way: no room for a copy, or a file that is no index
  (a `.DS_Store`, say) among the index directories, which the upgrade has by then moved from `indices/` to
  `_migrating/`. No document is lost; clear the cause and start it again. Do not go back to 0.3 on such a
  shard: restore the backup first.
- **Two indexes whose names differ only in case** (`Logs` and `logs`) stop the upgrade on a disk
  that ignores case, as macOS and Windows disks do by default: they shared one directory there.
  Look for such names, and drop one, **before** installing 0.4. If the upgrade has already stopped on them,
  restore the backup, drop one with the 0.3 release, and upgrade again: 0.3 does not find the indexes of a
  shard whose upgrade has begun.
- **Interrupting it is safe.** Stopped at any point, by Ctrl+C, a kill or a crash, the next
  `migrate` or node start carries on where it was.
- **No way back.** A 0.3 node does not read the new layout. Take a backup of the data directory
  with the node stopped before the upgrade if you may need to go back. Do not start a 0.3 node on
  upgraded data: it finds none of its indexes, and keeps what it is sent in a `store.redb` and an
  `indices/` of its own beside them. A 0.4 node then refuses the shard, with every index as it
  was, until those two are moved out of the shard's directory.
- **Left-overs.** A `store.redb.old` kept by an earlier `compact --keep` stays at the shard level,
  untouched; delete it once the node is serving.

### When `metadata.redb` is damaged or missing

`metadata.redb`, in the first directory of `storage.data_paths`, holds the node's cluster
bookkeeping: cluster configuration and ID, shard assignments and the node registry.
It holds no documents — each index's are in its own `store.redb` in each shard. The node checks it with redb's
integrity check every time it starts, before reading it.

- **Single node** (`[network.cluster] enabled = false`): a missing file is made again from the shards. A damaged one is renamed
  `metadata.redb.damaged-<UTC timestamp>`, an error — shown at the default log level — names both
  files, and the node rebuilds the file from its shards and starts. Every document is served as before. The `.damaged-*` file is
  kept only for whoever wants to look at it; remove it once the node is serving.
- **Cluster member**: the node refuses to start and names the file, damaged or missing; a damaged one is left in
  place. A missing one is refused only when the node's shards hold an index: without one there is nothing to lose,
  and the cluster decides whether to take the node in. The shards beside it are not affected. Put a good file in its place, either
  - the node's own, from a backup taken while it was stopped, or
  - another member's: stop that member, copy its `metadata.redb`, start it again. The file says which node
    holds which shard, which is the same on every member; who this node is, is in `node_identity.json`.

  Without the file the node would know none of the others, take their shards for a stranger's and serve its own
  alone: its searches would miss the rest, and writes sent to it would be stored a second time. Do **not** start it
  on an empty directory either: there it is a new node, which the cluster refuses, and the documents in the
  directory set aside are on no other node.

  A single node that is to become the first of a cluster has the file already, from its runs without a cluster. A node
  restored from the shards alone, never in a cluster, makes it by one start with clustering off.

`_system/store.redb`, beside it, holds the node's edited MCP texts, answer shapes and Studio files,
and no documents.
Damaged, it is set aside the same way, as `store.redb.damaged-<UTC timestamp>`, on a cluster member
too: the node starts with the defaults, and takes the edits back from its peers when it connects. On
a single node, make them again.

Two processes writing one data directory damage it this way; the node now refuses a second
process on its directories — see "One process per data directory".

### When an index's `store.redb` is damaged

Each index keeps its documents in a `store.redb` of its own in every shard, so damage to one
file touches one index on one shard. The node starts, and serves every other index as before.
It finds the damage when it reads the file, at start or later, and then:

- logs one error naming the index, the file and what was found;
- reports `yellow` on `/_cluster/health`, whose `damaged_indexes` names the index and on how many
  of the node's shards its file is damaged;
- answers a search of that index from its other shards, with `stats.shards.failed` and `errors`
  saying what is missing. A shard whose file is damaged in part still answers what it can read;
- refuses what it cannot do with that shard with `503` and `index '<name>' is damaged`: writes
  whose documents belong there, and a search when no shard can answer.

Health reports what the node has met, not the result of a scan: damage in a part of a file nothing
has read yet is not known. The node does not repair the file or set it aside, since the index would
then answer with documents missing and nothing to say so. To put it right, either:

- **restore it**: stop the node, put back the index's whole directory in that shard — `store.redb`
  and the search index beside it, from one backup taken while the node was stopped — and start the
  node. Documents written to that shard since the backup are gone; or
- **load it again**: save the schema (`GET /api/{index}/_config`; damaged on every shard, it cannot
  be read and has to come from a copy), delete the index with
  `DELETE /api/{index}?delete_schema=true` (without `delete_schema` it is a clear, which a damaged
  file refuses), create it with the saved schema, and load its documents.

A damaged file usually means a failing disk, a copy taken from a running node, or two processes on
one data directory: find which before loading the data back.

## 🍎 macOS: Homebrew

On Apple Silicon, Homebrew installs CameoDB and runs it as a service under your own user:

```bash
brew install cameodb/tap/cameodb
brew services start cameodb        # now, and at every login
curl -s http://localhost:9480/_cluster/health
```

| | macOS | Linux packages |
|---|---|---|
| Program | `/opt/homebrew/bin/cameodb` | `/usr/local/bin/cameodb` |
| Config | `/opt/homebrew/etc/cameodb/cameodb.toml` | `/etc/cameodb/cameodb.toml` |
| Data | `/opt/homebrew/var/cameodb` | `/var/lib/cameodb` |
| Logs | `/opt/homebrew/var/log/cameodb/cameodb.YYYY-MM-DD.log`, 14 days | the journal |
| Key digests | `/opt/homebrew/etc/cameodb/keys` | `/etc/cameodb/keys` |
| Runs as | you, from login | the `cameodb` user, from boot |
| Service | `brew services`: started again 10 s after a failure | `cameodb.service`, `Restart=on-failure` |
| Listens on | `127.0.0.1:9480`, profile `local` | `0.0.0.0:9480`, profile `internal` |

Unlike the packages for servers, this node answers the Mac it runs on and nothing else. As there,
nothing authenticates a caller until `[security]` is enabled.

**The service.**

```bash
brew services info cameodb
brew services stop cameodb         # the same graceful shutdown as Ctrl+C; it no longer starts at login
brew services restart cameodb      # after a change to the config
tail -f /opt/homebrew/var/log/cameodb/cameodb.$(date -u +%F).log      # the log's day is UTC
```

A node that fails to start says why in that log, including a config it refuses. What it says
before the log is opened, such as a config that cannot be read at all, is in `service.log` beside it.
launchd, which runs the service, was seen to allow a stop 60 seconds, less than the 120 the node may
take; one cut short there is recovered at the next start, as after a crash, which `quick_repair` keeps
short.

**Configuration.** Edit the file, check it, restart:

```bash
cameodb check-config -c /opt/homebrew/etc/cameodb/cameodb.toml
brew services restart cameodb
```

**Serving other machines.** Mint a key and enable `[security]` first (see
[Securing a Deployment](#-securing-a-deployment)), then set `profile = "internal"` and
`bind_address = "0.0.0.0"`. macOS asks whether to let the program accept connections if its
firewall is on.

**Offline commands** such as `compact` need the files to themselves, so stop the service first:

```bash
brew services stop cameodb
cameodb compact -c /opt/homebrew/etc/cameodb/cameodb.toml --dry-run
brew services start cameodb
```

**Upgrading.** `brew upgrade cameodb`, then `brew services restart cameodb`: the old version runs
until the restart. An edited config is kept, and the new default is put beside it as
`cameodb.toml.default`.

**Uninstalling.** `brew services stop cameodb`, then `brew uninstall cameodb`. The config, data and
logs stay; delete `cameodb` under `/opt/homebrew/etc`, `/opt/homebrew/var` and
`/opt/homebrew/var/log` to remove everything.

### The program alone

The release also has the bare program, `mac/cameodb`, for a Mac without Homebrew or one that only
runs the client. Put it in a directory of your own, and that on your `PATH` once:

```bash
xattr -d com.apple.quarantine cameodb 2>/dev/null   # a browser download is quarantined; Gatekeeper refuses to run it
chmod +x cameodb
mkdir -p ~/bin && mv cameodb ~/bin/
echo 'export PATH="$HOME/bin:$PATH"' >> ~/.zshrc && exec zsh
cameodb --version
```

To upgrade, replace the file the same way. A binary you build from source can be linked into
the same place instead of copied; see
[DEVELOPMENT.md](DEVELOPMENT.md#cameodb-on-your-path).

## 🪟 Windows: the MSI installer

`cameodb-<version>-x64.msi` installs CameoDB as a Windows service, the way the `.deb` and `.rpm`
install it under systemd. It needs 64-bit Windows and an administrator: it installs a service
and writes to Program Files and ProgramData.

```powershell
msiexec /i cameodb-0.4.0-x64.msi                           # with a progress window
msiexec /i cameodb-0.4.0-x64.msi /qn /l*v cameodb-install.log  # silent, logged
```

| | Windows | Linux packages |
|---|---|---|
| Program | `C:\Program Files\CameoDB\cameodb.exe`, on the system `PATH` | `/usr/local/bin/cameodb` |
| Config | `C:\ProgramData\CameoDB\cameodb.toml` | `/etc/cameodb/cameodb.toml` |
| Data | `C:\ProgramData\CameoDB\data` | `/var/lib/cameodb` |
| Logs | `C:\ProgramData\CameoDB\logs\cameodb.YYYY-MM-DD.log`, 14 days | the journal; `/var/log/cameodb` for `[logging]` and the audit file |
| Key digests | `C:\ProgramData\CameoDB\keys`: the service reads, Administrators write | `/etc/cameodb/keys`, `root:cameodb` `0750` |
| Runs as | `NT SERVICE\CameoDB`, a virtual account: no password, no user to manage | the `cameodb` user |
| Service | `CameoDB`: automatic start, restarted 10 s after a failure | `cameodb.service`, `Restart=on-failure` |
| Listens on | `0.0.0.0:9480`, profile `internal` | `0.0.0.0:9480`, profile `internal` |

The installed config is the Linux packages' own, with Windows paths and a log file. So, as on
Linux, nothing authenticates a caller until `[security]` is enabled, and every route, including
`/_admin/*`, is open to whoever can reach the port; the node starts and warns, and
`cameodb check-config` fails until it is closed. On Windows the firewall also stands in the way:
the port answers this machine only until a rule allows it (below).

The data and log folders are readable by Administrators, SYSTEM and the service alone, as
`/var/lib/cameodb` is `0700`; run the commands below from an elevated PowerShell.

**The service.**

```powershell
Get-Service CameoDB
Stop-Service CameoDB       # the same graceful shutdown as Ctrl+C; up to two minutes on a large node
Start-Service CameoDB      # returns once the node is listening
Restart-Service CameoDB
$day = (Get-Date).ToUniversalTime().ToString('yyyy-MM-dd')      # the log's day is UTC
Get-Content C:\ProgramData\CameoDB\logs\cameodb.$day.log -Wait
```

A node that fails to start says why in that log, including a config it refuses. A config that
cannot be read at all fails before the log is opened; `cameodb check-config -c <PATH>` says what
is wrong with it.

**Configuration.** Edit `C:\ProgramData\CameoDB\cameodb.toml`, check it, restart:

```powershell
cameodb check-config -c C:\ProgramData\CameoDB\cameodb.toml
Restart-Service CameoDB
```

**Serving other machines.** Mint a key and enable `[security]` first (see
[Securing a Deployment](#-securing-a-deployment)), then open the port. The profile follows who
can reach it, as on Linux: `internal` for a trusted network, `external` — which also requires
TLS — for an untrusted one.

```powershell
New-NetFirewallRule -DisplayName "CameoDB" -Direction Inbound -Protocol TCP -LocalPort 9480 -Action Allow
```

To keep the node to this machine instead, set `profile = "local"` and
`bind_address = "127.0.0.1"`.

**Offline commands** such as `compact` need the files to themselves, so stop the service first:

```powershell
Stop-Service CameoDB
cameodb compact -c C:\ProgramData\CameoDB\cameodb.toml --dry-run
cameodb compact -c C:\ProgramData\CameoDB\cameodb.toml
Start-Service CameoDB
```

**Upgrading.** Run the newer `.msi`. It stops the service, replaces the program, and starts it
again; the config, data and logs are left as they are, but for one release: coming from 0.3, stop the service
and back up `C:\ProgramData\CameoDB\data` first, since the first start of 0.4 converts the data and there is no
way back (see [Upgrading data from 0.3](#upgrading-data-from-03-one-file-per-index)). An edited config is never overwritten, so
a setting new in a release keeps its default until you add it.

**Uninstalling.** From *Settings → Apps*, or `msiexec /x cameodb-<version>-x64.msi`. The program,
the service and the `PATH` entry go; `C:\ProgramData\CameoDB` stays, with your config, data and
logs. Delete that folder to remove everything.

**Unsigned installers.** A build without an Authenticode signature installs and runs normally on
an unmanaged machine, but Windows shows its publisher as *Unknown*: SmartScreen asks before it
runs a downloaded `.msi` (*More info → Run anyway*). Machines under company policy — AppLocker,
App Control for Business, Smart App Control, SmartScreen enforced — may refuse the installer or
the program outright. A release meant for such machines needs a signed build; see
[docs/BUILDING.md](BUILDING.md#building-the-windows-installer-msi).

**Running without installing.** On a development machine `cameodb.exe` runs in a terminal as it
is: no installer, no service, no administrator. Put it in a folder of its own and start it there:

```powershell
mkdir C:\cameodb
cd C:\cameodb
copy <repository>\target\release\cameodb.exe .
.\cameodb.exe                    # Ctrl+C stops it, with the same graceful shutdown as the service
```

and from a second terminal:

```powershell
cd C:\cameodb
.\cameodb.exe client health      # the client defaults to http://localhost:9480
```

Without a config file the node runs on its defaults, which suit one machine:

| | Default |
|---|---|
| Listens on | `127.0.0.1:9480`, this machine only, so its profile is `local` and the firewall does not ask |
| Config | `cameodb.toml` (or `.yaml`, `.yml`) in the folder it is started from, then `config\cameodb.toml` there; none is needed |
| Data | `.\data\cameodb`, under that folder |
| Logs | the terminal |

Both paths are relative to the folder the node is started from, so start it from the same one
each time: from another, it finds no config and starts an empty node beside the first. For
settings of your own, write a config there and check it:

```powershell
cmd /c ".\cameodb.exe generate-config > cameodb.toml"
.\cameodb.exe check-config -c cameodb.toml
```

`cmd /c`, because `>` in Windows PowerShell 5.1 writes UTF-16, which the node does not read: it would start on
its defaults as if there were no file.

Write `.\cameodb.exe`, not `cameodb`: with the MSI also installed, `cameodb` on `PATH` is the
installed program. The two cannot both listen on `9480` — stop the service first
(`Stop-Service CameoDB`), or give this one another port and tell the client:

```powershell
.\cameodb.exe --http-port 9490
.\cameodb.exe client --connect http://localhost:9490 health
```

An `.exe` copied from another machine, rather than built on this one, may carry Windows'
downloaded-file mark and be stopped by SmartScreen; `Unblock-File .\cameodb.exe` removes it.

For more details, see the [Docker README](../docker/README.md), which includes the latest swarm environment variables and configuration guidance.

