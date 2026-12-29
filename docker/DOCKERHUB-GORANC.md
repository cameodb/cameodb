# CameoDB has a new home: cameodb/cameodb

**For new installations, use [`cameodb/cameodb`](https://hub.docker.com/r/cameodb/cameodb).** That page has the full guide.

If you already run `goranc/cameodb`, nothing breaks: the releases here, 0.4.0 among them, are built from the same source. To move, change the name of the image and keep your volume:

```bash
docker pull cameodb/cameodb:0.4.0
```

> **Coming from 0.3? Back up first.** 0.4.0 converts the data on its first start, and 0.3 cannot read it afterwards. `latest` is 0.4.0 now. The steps are on the [main page](https://hub.docker.com/r/cameodb/cameodb), under "Upgrading from 0.3".

## What it is

CameoDB is an ACID document store and a full-text search engine in one Rust binary, with a web Studio for people and an MCP endpoint for agents.

```bash
docker run -d --name cameodb \
  -p 127.0.0.1:9480:9480 \
  -v cameodb-data:/data/cameodb \
  cameodb/cameodb:latest
```

Open **http://localhost:9480** for Studio, and point your agent at `http://localhost:9480/mcp`.

**Authentication is off in this image.** Give the node a key before you publish the port beyond your own machine. The [main page](https://hub.docker.com/r/cameodb/cameodb) shows how.

[cameodb.com](https://cameodb.com) · [Source](https://github.com/cameodb/cameodb) · [Changelog](https://github.com/cameodb/cameodb/blob/main/CHANGELOG.md)
