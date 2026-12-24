<div align="center">
  <h1>CameoDB</h1>
  <p><strong>The Precision Layer between Data and AI</strong></p>
  <p>An MCP search database: full-text, key-value and documents in one Rust binary.</p>

  [![Rust](https://img.shields.io/badge/rust-1.85%2B-blue.svg)](https://www.rust-lang.org)
  [![License](https://img.shields.io/badge/license-Apache--2.0_%2F_MIT_%2F_FSL--1.1-green.svg)](LICENSE)
</div>

## ✨ What is CameoDB?

### A Unified Architecture for AI

CameoDB fuses an ACID key-value store, a document model, and a full-text search engine into a single Rust binary. Agents query over MCP for grounded answers: no separate system to sync, no pipeline to keep alive, no guessing.

### One write path, one source of truth

[`redb`](https://www.redb.org) for key-value durability, a flexible document model, and [`tantivy`](https://github.com/quickwit-oss/tantivy) for full-text search, behind one write path in one process. A document is readable by ID the moment the write returns and searchable after the next commit, and `redb` carries every write safely through a restart.

### Native Field Projection for Lean AI Context

Stop paying tokens for fields the model never needed. CameoDB projects inside the engine, on the shard that holds the document, so only the fields you request are serialized and sent, and a peer never ships the coordinator what it would discard. Smaller responses cost less to move and keep your LLM context window focused.

### Each Value Stored Once

CameoDB writes a value once, not once per feature that reads it. A document's key is stored as the key and is not repeated in its body, and a [ghost field](docs/API_REFERENCE.md) searches one stored text through as many analyzers as it needs instead of keeping a copy per stemmed column. The document body and its search index are both kept; what the engine avoids is multiplying copies of the same text, which matters most for long, multilingual fields.

Built on the **Kameo** actor framework and **Tokio**, CameoDB is also decentralized and leaderless: full-text search runs across distributed nodes without the overhead of a central master.

## 🚀 Key Features

* **Unified Storage Architecture:** Every shard is an atomic unit containing both a KV store (for data/WAL) and an inverted index (for full-text search), written through one path, so a document is readable by ID when the write returns and searchable after the next commit.
* **Built for Agents (MCP):** A Model Context Protocol surface an agent searches through, scoped per key, with every tool checked against the capability and index it needs. See the [MCP Server](docs/MCP.md) guide.
* **Studio, in the Binary:** A browser workbench the node serves itself at `/studio/`: search and filter an index, read records, look through schemas, watch load, memory and storage, and edit what AI agents are told over MCP. It holds no data and asks for a key where the node does, and you can give it your own look, in Studio itself or with `cameodb studio`. See [Studio](docs/CONFIGURATION.md#studio-studio).
* **Lean Context by Design:** Field projection on the shard that holds the document, and hits sized for their reader (below), so a response carries what the model asked for and nothing it has to pay tokens to skip.
* **Each Value Stored Once:** A document's key is not repeated in its body, and ghost fields (below) search one stored text through as many analyzers as needed without storing it again, so a multilingual text is kept once rather than once per stemmed column.
* **Decentralized Topology:** Zero master nodes. Utilizes Consistent Hashing and a custom Kademlia DHT behavior for seamless peer discovery and routing.
* **Supervised Smart Commits:** Intelligently batches writes with micro-second precision to optimize throughput while maintaining strict crash durability.
* **Tiered Cache Sizing:** Dynamically budgets memory across active shards based on system RAM to ensure steady-state operational safety.
* **Sophisticated Schema Detection:** Automatically infers and maps indices from raw data payloads via versatile columnar structural testing and verifiable format detections.
* **Intelligent Data Loader:** Robust ingestion pipeline that transparently handles multiple formats (`CSV`, `TSV`, `JSON`, `JSONL`/`NDJSON`) and on-the-fly decompression (`Gzip`, `Zip`). It supports loading from local disk, mounted network paths, and directly streaming from HTTP(S) endpoints.
* **Language-Aware Search:** Each text field names its analyzer, so a query for one form of a word finds the others: Snowball stemmers for English, Italian, German, French, Spanish and Portuguese (Italian and Portuguese with steps of our own that bring together the plurals and feminines Snowball leaves apart, `it_stem` and `pt_stem`; each but English also accent-insensitive, as `<lang>_stem_fold`, with `de_stem_fold` reading `ae`/`oe`/`ue` as umlauts), and a Croatian dictionary lemmatizer of our own (`hr_stem`, and `hr_stem_fold` for queries typed without diacritics), built from a CC0 corpus of 3 billion words, which reads Serbian Cyrillic as Latin. See [Tokenizers](docs/API_REFERENCE.md) and [tools/hr-lexicon](tools/hr-lexicon/README.md).
* **Ghost Fields:** One stored text, searched through as many analyzers as it needs. A ghost field is a search column filled from another field — for every document, or for those whose language field says `en` — and never stored, so a multilingual text is kept once rather than once per stemmed column.
* **Hits Sized for Their Reader:** One field of a threat-intelligence record can hold hundreds of thousands of addresses, so each array in a hit is capped (1000 elements by default) and the hit says what it lost in `_truncated_arrays`. A cut array leads with the elements the query matched, their stored positions in `_matched_elements`, so the evidence for a hit is in the hit however long the field.
* **Consistent Crash Recovery:** Guarantees data consistency during startup by automatically recovering and syncing uncommitted records from the ACID datastore (KV) into the search index.
* **Graceful Shutdowns:** Multi-phase process ensuring zero WAL replay on clean reboots.
* **Contained Faults:** A panic fails one request rather than the process — caught at the read pool, the per-index write guard, the request handler and index warming. A writer thread that dies is respawned over the same store, and `/_cluster/health` turns red for a node whose data path has stopped serving (a dead or wedged writer, a wedged read pool) even while the cluster still calls itself green.
* **Production Memory Management:** Jemalloc allocator with per-CPU arenas, background purge threads, and runtime admin endpoints for memory diagnostics and manual intervention.
* **Writer Core Pinning:** Optional CPU core affinity for shard writer threads to improve cache locality and reduce scheduling jitter on the write hot path.
* **TLS/HTTPS Support:** Native HTTPS support via rustls for encrypted client connections and secure API access.

## 📦 Quick Start (Docker)

Get a single-node CameoDB instance up and running instantly using Docker.

```bash
# Pre-create data directory with user permissions
mkdir -p $(pwd)/data/cameodb
chown -R 65532:65532 $(pwd)/data/cameodb

# 1. Run the CameoDB Server
docker run -d \
  --name cameodb-server \
  -p 9480:9480 \
  -p 9580:9580 \
  -v $(pwd)/data/cameodb:/data/cameodb \
  cameodb/cameodb:latest

# 2. Launch the Interactive CLI (connects to the server)
docker run -it --rm \
  --network host \
  cameodb/cameodb:latest \
  client --interactive --connect http://localhost:9480
```
*(CameoDB's HTTP API is now available on `http://localhost:9480`, and CameoDB Studio, to browse and search it, on `http://localhost:9480/studio/`)*

For more deployment options (Docker Compose, multi-node clusters), see the [Deployment Guide](docs/DEPLOYMENT.md).

## 🔐 TLS/HTTPS Configuration

CameoDB supports native HTTPS via rustls for encrypted client connections. This is essential for production deployments where data security is required.

### Quick Start with TLS

1. **Generate a self-signed certificate** (for development or a test node — nothing verifies it, so both ends have to be yours):
```bash
# Create a self-signed certificate and private key
openssl req -x509 -newkey rsa:4096 -keyout key.pem -out cert.pem -days 365 -nodes \
  -subj "/C=US/ST=State/L=City/O=Organization/CN=localhost"
```

2. **Configure TLS in cameodb.toml**:
```toml
[network.http]
bind_address = "127.0.0.1"
port = 9480

[network.http.tls]
enabled = true
cert_file = "/path/to/cert.pem"
key_file = "/path/to/key.pem"
```

Loopback, so this infers `profile = "local"` and needs nothing further. Serving TLS to
other hosts means a non-loopback `bind_address`, which requires a declared `profile` and
the posture that goes with it — authentication included. See
[Security profiles](#security-profiles) below, and check any config before starting the
node with `cameodb check-config -c cameodb.toml`.

3. **Start the server**:
```bash
cameodb
# Server will now be available on https://localhost:9480
```

### Production Certificates

For production deployments, use certificates from a trusted Certificate Authority (CA):

1. **Obtain certificates** from Let's Encrypt, DigiCert, or your organization's CA
2. **Configure the paths** in your `cameodb.toml`:
```toml
[network.http.tls]
enabled = true
cert_file = "/etc/letsencrypt/live/yourdomain.com/fullchain.pem"
key_file = "/etc/letsencrypt/live/yourdomain.com/privkey.pem"
```

### Linux System Certificate Paths

For production Linux deployments, follow standard filesystem hierarchy and security practices:

**Recommended directory structure:**
```
/etc/cameodb/certs/          # CameoDB-specific certificate directory
├── cert.pem                 # Certificate file (644 root:root)
├── key.pem                  # Private key file (600 root:root)
└── ca-cert.pem              # CA certificate for client validation (644 root:root)
```

**Standard Linux certificate locations:**
- **System-wide certificates**: `/etc/ssl/certs/` (symlinks to actual certs)
- **Private keys**: `/etc/ssl/private/` (restricted access, 700 root:root)
- **Let's Encrypt**: `/etc/letsencrypt/live/<domain>/`
- **Custom applications**: `/etc/<appname>/certs/` (CameoDB approach)

**Security best practices for production:**
```bash
# Create certificate directory
sudo mkdir -p /etc/cameodb/certs
sudo chmod 755 /etc/cameodb/certs

# Copy certificates with proper permissions
sudo cp cert.pem /etc/cameodb/certs/
sudo cp key.pem /etc/cameodb/certs/

# Set restrictive permissions
sudo chmod 644 /etc/cameodb/certs/cert.pem    # Certificate can be world-readable
sudo chmod 600 /etc/cameodb/certs/key.pem     # Private key must be restricted
sudo chown root:root /etc/cameodb/certs/*.pem
```

**Systemd service integration:**
When running CameoDB as a systemd service, ensure the service user can read the certificates:
```ini
[Service]
User=cameodb
Group=cameodb
# Add read access to certificates
ExecStartPre=/bin/chmod 644 /etc/cameodb/certs/cert.pem
ExecStartPre=/bin/chmod 640 /etc/cameodb/certs/key.pem
```

**Configuration with standard paths:**
```toml
[network.http.tls]
enabled = true
cert_file = "/etc/cameodb/certs/cert.pem"
key_file = "/etc/cameodb/certs/key.pem"
```

This approach follows the **Filesystem Hierarchy Standard (FHS)** and ensures proper isolation and security for production deployments.

### Client Connection with TLS

When connecting to a TLS-enabled CameoDB server:

```bash
# Interactive CLI with HTTPS
cameodb client --interactive --connect https://localhost:9480

# Only for a self-signed certificate you issued yourself, on a node you control
cameodb client --interactive --connect https://localhost:9480 --insecure
```

**`--insecure-source` for remote data sources:**
```bash
# Fetch a schema from an external HTTPS URL whose certificate does not validate
cameodb client schema detect https://external.com/schema.csv --insecure-source

# Same for a data load
cameodb client data load myindex https://external.com/data.csv --insecure-source
```

The two flags are deliberately separate and neither implies the other:

| Flag | Relaxes verification for |
|------|--------------------------|
| `--insecure` | the connection to the CameoDB server |
| `--insecure-source` | remote schema/data source URLs only |

Accepting an untrusted data source must not also stop verifying the connection carrying
your writes, which is what a single combined flag did.

### TLS Configuration Options

| Option | Description | Required |
|--------|-------------|----------|
| `enabled` | Enable/disable TLS (default: `false`) | No |
| `cert_file` | Path to PEM certificate file | Yes (when enabled) |
| `key_file` | Path to PEM private key file | Yes (when enabled) |

### Security Considerations

- **Certificate Validation**: Clients validate server certificates by default. `--insecure` accepts an unverified certificate, so use it only for a certificate you issued yourself on a node you control — never to work around a validation failure you did not expect.
- **TLS Stack**: rustls with the `ring` provider on both sides. Outbound HTTPS from the client verifies against the OS trust store (`rustls-platform-verifier`), so a corporate CA installed system-wide is honoured. No OpenSSL, vendored or otherwise.
- **Key Permissions**: Ensure private key files have restricted permissions (`chmod 600 key.pem`).
- **Certificate Rotation**: Update certificates before expiration; CameoDB requires restart to load new certificates.
- **Mutual TLS (mTLS)**: Not currently supported. All client connections are accepted if the TLS handshake succeeds.
- **Verification**: `scripts/validate/tls.sh` starts a real HTTPS listener and checks that bad certificate material fails before startup completes.

### Troubleshooting TLS

**Certificate errors**: Verify certificate and key files are valid PEM format:
```bash
openssl x509 -in cert.pem -text -noout  # Validate certificate
openssl rsa -in key.pem -check -noout   # Validate private key
```

**Connection refused**: Ensure the server is listening on HTTPS (check startup logs for "HTTPS Server starting on https://").

**Client certificate verification failed**: Use `--insecure` flag for self-signed certificates, or add the CA certificate to your system's trust store.

## 📚 Documentation

Dive deeper into CameoDB's architecture and APIs:

- 📖 **[HTTP API Reference](docs/API_REFERENCE.md)**: Full details on Search, Ingestion, and Index Management.
- 🏗️ **[Architecture & Routing](docs/ARCHITECTURE.md)**: How the distributed leaderless routing works under the hood.
- ⚙️ **[Configuration Guide](docs/CONFIGURATION.md)**: Adjusting shard counts, cache sizes, and swarm ports.
- 📦 **[Building & Packaging](docs/BUILDING.md)**: Instructions for compiling cross-platform binaries and generating RPM/DEB packages.
- 💻 **[Development Setup](docs/DEVELOPMENT.md)**: Getting a clean macOS or Linux machine ready to build, test and validate CameoDB.
- 🚢 **[Deployment](docs/DEPLOYMENT.md)**: Running CameoDB as a service, in containers, and as a cluster.
- 🤖 **[MCP Server](docs/MCP.md)**: Enabling, securing and feeding the Model Context Protocol surface an agent searches through.
- 🧭 **[Architecture Decisions](docs/ADR.md)**: Why the system is shaped the way it is.
- 🧪 **[Scripts](scripts/README.md)**: Build, setup, validation and testing scripts, and what each one checks.
- 📊 **[Data Ingestion Examples](examples/README.md)**: Sample python scripts and datasets (TED Talks, Book Summaries) to try out right away.

## 🛠️ Single Binary Architecture

CameoDB is distributed as a single, self-contained executable. It acts as the database server, a powerful CLI client, a schema operator, and a bulk data loader, and it carries Studio, the browser workbench.

```bash
# Start the database server (HTTP API available on port 9480)
cameodb
```

### 🦸 Zero to Hero (Interactive CLI)
The easiest way to explore CameoDB is through its interactive REPL, which provides auto-completion, history, and colorized JSON outputs.

```bash
# Launch the interactive client (connects to localhost:9480 by default)
cameodb client --interactive

# Inside the REPL, try:
cameodb@localhost ▶ health
cameodb@localhost ▶ schema detect ./examples/data/booksummaries.tsv
cameodb@localhost ▶ data load books ./examples/data/booksummaries.tsv
cameodb@localhost ▶ search books "title:Hitchhiker" limit 10
cameodb@localhost ▶ delete books --id 12345
cameodb@localhost ▶ delete books --id 12345,12346,12347
cameodb@localhost ▶ admin memory stats
cameodb@localhost ▶ admin memory purge --force
```

### 🗜️ Supported Ingestion Formats
The CLI client features a robust ingestion pipeline that transparently handles:
- **Formats:** `CSV`, `TSV`, `JSON` (Documents/Arrays), and `JSONL/NDJSON`.
- **Compression:** Automatically detects and decompresses `Gzip (.gz/.gzip)` and `Zip (.zip)` archives on the fly.
- **Sources:** Ingest data from local disk files, mounted network paths, or by streaming directly from public `HTTP/HTTPS` URLs.

### 🔎 Schema Detection and Ids
Detection reads a local file up to 1 GB whole, and a larger one from the head and in blocks spread over the rest, then types each column by every value it saw. To see what it found and why:

```bash
cameodb client schema detect ./wifi_kpi_hourly.csv --report
```

The id is the column filled and unique in every scanned row, preferring names such as `sha256`, `uuid` or `*_id`. When no single column is unique, name the columns whose values together are — the report suggests them — and they are joined with `|`, each staying a field of its own:

```bash
cameodb client data load wifi ./wifi_kpi_hourly.csv --id Hr,cmMacAddress
```

The index records its id, and later loads key documents the same way without `--id`. A schema can be edited and applied before loading (`schema detect … > schema.json`, then `schema load wifi schema.json`); once the index holds documents, a change to the id needs its documents deleted first — `data load --recreate` does that, keeping the schema, and loads again. A change to a field's type or tokenizer needs the edited schema applied in between: `delete wifi` (keeps the schema), `schema load wifi schema.json`, then load.

A load sends one batch at a time unless told otherwise. `--parallel N` (1 to 16) keeps up to N batches in flight, converting rows to documents beside the reading, so the nodes index while the next batches are read:

```bash
cameodb client data load wifi ./wifi_kpi_hourly.csv --id Hr,cmMacAddress --parallel 4
```

On a 3-node cluster the 5.2 GB, 5.17-million-row file above loaded in 185 s with `--parallel 4` against 357 s one batch at a time; 8 and 16 added little there, the nodes' writers being the limit. A batch repeating an id sent before waits for the batches ahead of it, so the later row still replaces the earlier one. The ceiling is half of the 32 requests a node takes at once in the shipped configuration, leaving the rest to searches.

## 🔒 Security

### Authentication

Off by default; when enabled, every route except liveness requires
`Authorization: Bearer <key>`. Keys are minted by the server and stored only as SHA-256
digests, so a leaked config file contains nothing that can authenticate:

```bash
cameodb keygen --role writer --label team-a --allowed-indexes docs,wiki
```

The key is printed once to stdout and the `[[security.api_keys]]` stanza to stderr. Five
roles bundle five capabilities — `admin` (everything), `maintainer` (reads and writes, and
declares, changes and drops indexes), `writer` (read and write), `reader` (read only) and
`provisioner` (manages keys through the node and reaches no data) — and `allowed_indexes`
restricts a key to named indexes for every role.

`--key-out` and `--hash-out` write the two files the rest of the design already expects, never
overwritten: the key `0600`, and the digest `0640` in the group of its directory, so in the
packages' `/etc/cameodb/keys` the service reads it with nothing more to do:

```bash
cameodb keygen --role writer --label team-a \
  --key-out ~/.cameodb/team-a.key \        # for the client's --api-key-file
  --hash-out /etc/cameodb/keys/team-a       # for the config's key_hash_file
```

```toml
[security]
enabled = true

[[security.api_keys]]
key_hash = "sha256:…"          # or key_hash_file = "/etc/cameodb/keys/team-a"
role = "writer"
label = "team-a"
allowed_indexes = ["docs", "wiki"]
```

The bundled client presents a key three ways. A file or the environment is preferred over
`--api-key`, whose value is visible in `ps` on most systems:

```bash
cameodb client --api-key-file ~/.cameodb/team-a.key list indexes
export CAMEODB_API_KEY="cameo_v1_…"     # or CAMEODB_API_KEY_FILE
cameodb client search docs "invoice"
```

The client will not send a key over plaintext HTTP to anything but loopback — pass
`--allow-plaintext-key` when the hop is already protected by a tunnel or a mesh. In the
interactive shell, a key is bound to the origin it was given for: `connect` elsewhere drops
it rather than handing your credential to whatever host was typed, and `connect` back
restores it. `key file <path>`, `key show` and `key clear` change the credential mid-session.

Scoping holds everywhere a key can reach, not only where it names an index: `/_indexes` and
the MCP catalog list only the indexes a key may see, each MCP tool is checked against the
capability it needs and the index it names, and an MCP session may only be continued by the
key that opened it.

`tools/list` advertises only the tools a caller could actually call, so an agent is never
offered one that will be refused.

### Keys for many users: `include` and provisioning

A service that signs users up — a portal — does not edit files. It holds one `provisioner` key
and mints, rescopes and revokes keys over HTTP, for users and agents (`/_keys`, each key scoped by
its own `allowed_indexes`, changed in place with `PATCH /_keys/{key_id}`) or for companies as
tenants (`/_tenants`, with their own index scope and quotas). Indexes with no common prefix are
gathered into a group (`/_groups`) that scopes name as `@group`, and an index loaded before its
tenant existed is adopted by it (`PUT /_tenants/{tenant}/indexes/{index}`). A company manages
its own people through a tenant administrator — a `provisioner` key minted into its tenant,
which mints, rescopes and revokes that tenant's keys and nothing else, up to `max_keys`. A
tenant's `read_shares` let its keys read indexes it does not own, such as a published
catalogue, and change nothing in them. A key, or a whole tenant, is suspended and resumed in
place, and a key can carry an expiry. Rates are set per key and per tenant, a tenant's shared by
its keys, and the client waits out a `429` rather than failing a load. A
provisioner key with `allowed_indexes` of its own grants only within them, so two services can
share a node.
The node writes the keys, as digests, into a folder the config `include`s, and the key ring
reloads at once, quotas keeping their usage count:

```toml
include = ["keys.d/*.toml"]            # key and tenant files beside this one

[security.managed_files]
dir = "keys.d"
keys = "keys.toml"                     # users and agents with no tenant
tenant = "{tenant}.toml"               # one file per tenant
groups = "groups.toml"                 # groups of indexes, named @group in scopes
```

```bash
cameodb client --api-key-file portal.key keys create --role writer \
  --label jane@company.com --indexes 'docs-*' --key-out jane.key
```

Files you write by hand are read too, and a change to any of them is picked up without a
restart or a reload. See [Keys managed through the node](docs/CONFIGURATION.md#keys-managed-through-the-node-securitymanaged_files),
the [API reference](docs/API_REFERENCE.md) and [Deployment](docs/DEPLOYMENT.md#keys-provisioned-through-the-node).
On a cluster a change applies on the node that received it.

Not yet: an MCP client presents its key as an HTTP header, so a client that cannot set one
cannot authenticate. Every MCP tool today is a read; the capability table denies by default, so
a write tool added later fails closed until it is classified.

### Security profiles

Declare how far a node can be reached and the server enforces the rules that go with that
answer, refusing to start if the rest of the config contradicts it:

```toml
[node]
profile = "internal"   # local | internal | external
```

| | `local` | `internal` | `external` |
|---|---|---|---|
| Reachable from | this machine only | a trusted network | untrusted networks |
| Bind address | loopback only | any | any |
| TLS | optional | warned if off | **required** |
| CORS `"*"` | allowed (warned) | rejected | rejected |
| `/_admin/*` | allowed | allowed | **must be disabled** |
| Cluster PSK | warned | **required** | **required** |
| Authentication | optional | warned if off | **required** |

Choose by who can reach the bind address, not by what the environment is for. The names are
deliberately not `dev` / `staging` / `prod`: every rule keys off the bind address, so a
lifecycle name invites picking by what the box is *for* and being rejected for it. A test node
other people can reach is `internal`; `local` means loopback and nothing else, whether it is
running a test suite or a production single-node deployment on the same host as its client.

Omitting `profile` is valid only for a loopback bind, which infers `local`; a node reachable
from other hosts must state its posture. Check a config without starting the node:

```bash
cameodb check-config -c cameodb.toml
```

Defaults are loopback-bound with no cross-origin browser access.

### Other controls

- **TLS/HTTPS**: rustls with the `ring` provider (see [TLS Configuration](#tlshttps-configuration) above)
- **Cluster PSK**: membership gate for the libp2p swarm (XSalsa20 via `pnet`), configured with `[network.cluster] psk_file` or `psk`. It controls *who may join*; the transport is already encrypted by Noise regardless. Enabling it disables QUIC, since `pnet` wraps TCP only.
- **Request limits**: wire-level body limit, per-record cap, request timeout, and an admission guard that sheds with `503` plus `Retry-After` — refusing at the door, before a body is read, any request whose predicted wait cannot fit the budget it has left — while leaving `/_cluster/health` and `/_admin/*` answerable so a shedding node stays diagnosable.
- **Supply Chain**: `cargo audit` and `cargo deny` (config in `deny.toml`); advisory exceptions carry review dates that `scripts/validate/deps.sh` enforces.
- **Verification**: [`scripts/validate/`](scripts/validate/README.md) is the gate: CI runs its `deps` and `unit` suites on every push and pull request to `develop` and `main`, the rest run by hand. Run it before a release and record the result in [RELEASE-CHECKLIST.md](RELEASE-CHECKLIST.md).

If you discover a vulnerability, please refer to our [Security Policy](.github/SECURITY.md).

## 🤝 Contributing

We welcome contributions! Whether it's adding new features, fixing bugs, or improving documentation, check out our [Contributing Guidelines](.github/CONTRIBUTING.md) to get started.

Please review our [Code of Conduct](.github/CODE_OF_CONDUCT.md) before participating in the community.

## 📄 License

CameoDB uses a multi-license model — see [LICENSE](LICENSE) for details. In short: the core crates are Apache-2.0, the client SDK and bench harness are MIT, and the server is FSL-1.1-ALv2 (a.k.a. FSL-1.1-Apache-2.0 — converting to Apache-2.0 two years after release). License texts live in [licenses/](licenses/).

## 📊 Measured Performance

### Croatian analyzers (`hr_stem`, `hr_stem_fold`)

Measured against hand-checked Croatian (hr500k, hrLex); method and data in [tools/hr-lexicon](tools/hr-lexicon/README.md).

| Metric | Result |
|---|---|
| Base-form query F1, `hr_stem` | 97.1% |
| Base-form query F1, `hr_stem_fold` | 96.9% |
| Base form typed without diacritics, share of accented occurrences reached (`hr_stem_fold`) | 97.6% |
| Analysis cost | about 40 ns per token on frequent words, about 200 ns on rare ones |
| Embedded data (both analyzers) | 5.45 MB, mapped straight from the binary |
| Dictionary | 1.7 million word forms, learned from a 3.46-billion-token corpus |
