# CameoDB

**The engine built to connect your data to AI.** CameoDB stores your data, indexes every field and controls who can read what, in one Rust binary. Your AI reaches it over MCP, and people through a web Studio.

- **Studio in the box.** Open the node in a browser to search and browse your indexes. Nothing to install.
- **Built for agents.** Agents search over MCP, and each key reaches only the indexes you give it.
- **One write path.** A document is readable by its id when the write returns, and searchable within a few seconds, after the next commit.
- **No master.** Nodes form a leaderless cluster and share the documents between them.

> **Upgrading from 0.3? Back up first.** 0.4.0 converts the data on its first start, and 0.3 cannot read it afterwards. `latest` is 0.4.0 now. The steps are under "Upgrading from 0.3" below.

## Quick start

```bash
docker run -d --name cameodb \
  -p 127.0.0.1:9480:9480 \
  -v cameodb-data:/data/cameodb \
  cameodb/cameodb:latest
```

Load 16,559 books to have something to look at:

```bash
docker run --rm --network container:cameodb cameodb/cameodb:latest \
  client data load books https://dl.cameodb.com/examples/data/booksummaries.tsv
```

Then open **http://localhost:9480**. That is Studio.

| Address | What is there |
|---|---|
| `http://localhost:9480/studio/` | Studio: search, browse and look through your indexes |
| `http://localhost:9480/console/` | the Console, for whoever runs the node: load, storage, and what agents are told |
| `http://localhost:9480/mcp` | the MCP endpoint, for Claude, Cursor and other agents ([how to connect](https://cameodb.com/aimcp.html)) |
| `http://localhost:9480/api/…` | the HTTP API ([reference](https://github.com/cameodb/cameodb/blob/main/docs/API_REFERENCE.md)) |

The command line client is in the same image:

```bash
docker run --rm -it --network container:cameodb cameodb/cameodb:latest client --interactive
```

## Before you open the port to others

**Authentication is off in this image.** Whoever reaches the port can read, change and delete everything, which is why the quick start publishes it on `127.0.0.1` only. Before you publish it wider, give the node a key.

Create one. The key is shown once, so keep it; the node only needs its `sha256:…` digest, printed below it:

```bash
docker run --rm cameodb/cameodb:latest keygen --role admin --label ops
```

Start the node with the digest:

```bash
docker run -d --name cameodb -p 9480:9480 \
  -v cameodb-data:/data/cameodb \
  -e CAMEODB_SECURITY_ENABLED=true \
  -e CAMEODB_API_KEY_HASH=sha256:<digest> \
  -e CAMEODB_API_KEY_ROLE=admin \
  cameodb/cameodb:latest
```

Clients send `Authorization: Bearer <key>`, and Studio asks for the key. For more keys, narrower roles, tenants and HTTPS, see the [configuration reference](https://github.com/cameodb/cameodb/blob/main/docs/CONFIGURATION.md).

A node without keys answers to IP addresses, `localhost` and container names such as `cameodb`. Any other DNS name has to be in `allowed_hosts`, or the request is refused with `421`.

## Upgrading from 0.3

0.4.0 gives every index a file of its own. It converts the data when it first starts, and there is no way back but a backup. With the data in the volume `cameodb-data`:

```bash
docker stop -t 150 cameodb

# the backup
docker run --rm -v cameodb-data:/data:ro -v "$PWD":/backup alpine \
  tar czf /backup/cameodb-0.3.tar.gz -C /data .

docker pull cameodb/cameodb:0.4.0
docker rm cameodb
# then start it as before, with cameodb/cameodb:0.4.0
```

If you mount a directory instead of a volume, copy the directory. If you mount your own `cameodb.toml`, check it with the new version first. It names every setting that moved or is gone, and it says so if authentication is off:

```bash
docker run --rm -v "$PWD/cameodb.toml:/etc/cameodb/cameodb.toml:ro" \
  cameodb/cameodb:0.4.0 check-config -c /etc/cameodb/cameodb.toml
```

To go back to 0.3, unpack the backup into a new volume and start 0.3 on that. The [changelog](https://github.com/cameodb/cameodb/blob/main/CHANGELOG.md) marks everything to look at with "Check before upgrading".

## Tags

| Tag | Meaning |
|---|---|
| `latest` | the newest release |
| `X.Y.Z` | one release, such as `0.4.0`. Pin this in production, so that an upgrade happens when you choose |

Every tag is built for `linux/amd64` and `linux/arm64`.

## Data and configuration

| | |
|---|---|
| `/data/cameodb` | the data. Without a volume here, it is lost with the container |
| `/etc/cameodb/cameodb.toml` | the configuration. Mount your own over it to change anything |
| port `9480` | HTTP: Studio, API and MCP |
| port `9580` | traffic between the nodes of a cluster. Publish it for a cluster only |

The container runs as the user `65532`, without root. A directory you mount has to be writable by it:

```bash
mkdir -p data && sudo chown 65532:65532 data
docker run -d --name cameodb -p 127.0.0.1:9480:9480 \
  -v "$PWD/data:/data/cameodb" cameodb/cameodb:latest
```

Common settings are environment variables too:

| Variable | Meaning |
|---|---|
| `CAMEODB_TOTAL_MEMORY_LIMIT_MB` | memory for caches and writers (`4096` in this image) |
| `CAMEODB_MAX_RECORD_SIZE_MB` | the largest document accepted (`64`) |
| `CAMEODB_LOG_LEVEL` | how much is logged |
| `CAMEODB_SECURITY_ENABLED`, `CAMEODB_API_KEY_HASH`, `CAMEODB_API_KEY_ROLE` | authentication with one key |
| `CAMEODB_CLUSTER_ENABLED`, `CAMEODB_CLUSTER_NAME`, `CAMEODB_SEED_NODES`, `CAMEODB_CLUSTER_PSK` | a cluster |

The image also limits how fast one caller may search and write, at about half of what a node with 8 cores can do. A caller past it is answered `429`. For a large load, raise the rates under `[security.limits]` in your own `cameodb.toml`.

## Docker Compose

```yaml
services:
  cameodb:
    image: cameodb/cameodb:0.4.0
    ports:
      - "127.0.0.1:9480:9480"
    volumes:
      - cameodb-data:/data/cameodb
    stop_grace_period: 150s
    restart: unless-stopped

volumes:
  cameodb-data:
```

The grace period gives a busy node the time to close its files. With `docker stop`, that is `docker stop -t 150 cameodb`. A three-node cluster is in the repository's [docker/](https://github.com/cameodb/cameodb/tree/main/docker) directory.

## More

- [cameodb.com](https://cameodb.com) and [what is new in 0.4.0](https://cameodb.com/blog/cameodb-v0-4-0-studio-agent-memory-and-a-store-per-index.html)
- [Source and issues](https://github.com/cameodb/cameodb)
- [Deployment](https://github.com/cameodb/cameodb/blob/main/docs/DEPLOYMENT.md), [configuration](https://github.com/cameodb/cameodb/blob/main/docs/CONFIGURATION.md) and [MCP](https://github.com/cameodb/cameodb/blob/main/docs/MCP.md)

**License.** The core is Apache-2.0, the client SDK MIT, and the server FSL-1.1-ALv2, which becomes Apache-2.0 two years after each release. Free to use and to ship inside your product. [Details](https://github.com/cameodb/cameodb/blob/main/LICENSE)
