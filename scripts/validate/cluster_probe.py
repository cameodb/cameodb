#!/usr/bin/env python3
"""HTTP side of the cluster suite. cluster.sh owns the containers; this owns the requests.

Every subcommand exits 0 when its property holds and 1 when it does not, and prints what it
saw either way, so the shell side can turn the exit code into a PASS or FAIL line and still
show the evidence. Nodes come from CLUSTER_NODES, a comma-separated list of base URLs.

  converge <seconds>                       every node sees every node, names none as not in sync
                                           (AA15), and agrees on the ring
  nodes <n>                                every node counts <n> nodes in the cluster
  storm <seconds> <writers> <deleters>     the actor-cycle load; prints METRIC lines
  probe <timeout>                          a fresh-index write and an index delete on every node
  seed <index> <count>                     write <count> documents, spread across the nodes
  declare <index>                          declare an index, which puts it on every node
  count <index> <count>                    every node finds exactly <count> of them, and names no
                                           node or shard as missing from the answer
  stats                                    the swarm counters from each node's health body
  pings-clean                              no node has failed a liveness ping
  warm <index>                             a bulk batch through every node until each answers fast
  mints <seconds> <writers>                new-index writes with varied ids through every node
  bulks <seconds> <writers> <index>        bulk writes through every node into an existing index
  writes <seconds> <writers> <index>       single writes with varied ids through every node
  searches <seconds> <writers> <index>     searches through every node, each a cluster-wide fan-out
  bulkmints <seconds> <writers>            each bulk write creates its own index, through every node
  samemint <rounds> <writers>              every node writes to one new index at the same moment
  metrics <index> <count>                  min and max of `n` over what `seed` wrote, through every
                                           node: 0 and count - 1, merged across the nodes
  rewrite <index> <count>                  the documents `seed` wrote, written again with a new
                                           title: found new through every node, never old
  missing                                  a missing index is a 404 through every node; one just
                                           written through any node is found through every node
  fault <seconds> <from> <to> <index>      node1's health, searches and writes while a peer is
                                           faulted between <from> and <to>; prints METRIC lines
  arrays <index> <count> <elements>        documents with an array of <elements> addresses, then
                                           searches through every node: each hit's array capped
                                           at the default or the asked-for number, with the
                                           original length reported; past the maximum refused
  ghosts <index>                           a schema with ghost fields declared through one node is
                                           held alike by every node; a write through each feeds
                                           the ghosts, found by stem through every node, never
                                           returned
  merges <index> <count>                   values counted, grep verified, a json path sorted and a
                                           term regex run over documents spread across the nodes,
                                           asked through every node: each merges every node's share
  missed <index>                           <index> dropped, and an MCP text edited, through node1,
                                           whatever the other nodes answer: what a node that is
                                           away has to be told once it is back
  hangups <count>                          clients that hang up in the middle of <count> schema
                                           changes, edits and drops through every node
  alike <seconds>                          every node holds the same within <seconds>: the ring, the
                                           cluster's ID, the schema of every index, those named
                                           gone* on every node or on none, the edited MCP texts
                                           and answer shapes
  owner <tenant> <index>                   an index written through one node, adopted by <tenant>
                                           through another and released through the third: every
                                           node reports each owner, at one schema version
"""
import collections
import concurrent.futures
import json
import os
import socket
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

NODES = [n for n in os.environ.get("CLUSTER_NODES", "").split(",") if n]
OP_TIMEOUT = 20


def call(method, url, body=None, timeout=OP_TIMEOUT):
    """(status, seconds, parsed body or None). Status is an int, or a word for no response."""
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(url, data=data, method=method,
                                 headers={"Content-Type": "application/json"})
    started = time.time()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            status = r.status
    except urllib.error.HTTPError as e:
        raw = e.read()
        status = e.code
    except Exception as e:  # timeout, reset, refused
        return ("timeout" if "timed out" in str(e) else type(e).__name__), time.time() - started, None
    try:
        parsed = json.loads(raw) if raw else None
    except ValueError:
        parsed = None
    return status, time.time() - started, parsed


def health(node):
    status, _, body = call("GET", node + "/_cluster/health", timeout=5)
    return body if status == 200 and isinstance(body, dict) else None


def ring_view():
    """One line per node, and whether the views agree with each other and with the nodes."""
    views = [health(n) for n in NODES]
    lines = []
    for node, v in zip(NODES, views):
        if v is None:
            lines.append(f"{node} no health")
        else:
            lines.append(f"{node} connected {v.get('connected_nodes')}/{len(NODES)} "
                         f"ring {v.get('cluster_total_shards')} local {v.get('active_shards')}"
                         + "".join(f", waiting for {n.get('node_name') or n['node_id']}: {n['reason']}"
                                   for n in v.get("nodes_not_ready", [])))
    if any(v is None for v in views):
        return False, lines
    # The ring every node should hold is the sum of what each node owns. Agreeing with each
    # other is not enough: three nodes that all missed the same peer agree too.
    owned = sum(v.get("active_shards") or 0 for v in views)
    ok = owned > 0 and all(v.get("connected_nodes") == len(NODES)
                           and v.get("cluster_total_shards") == owned
                           and not v.get("nodes_not_ready") for v in views)
    return ok, lines


def cmd_nodes(expected):
    """Every node counts `expected` nodes in the cluster: a node that came back at a new address
    is the node it was, not one more."""
    ok = True
    for node in NODES:
        body = health(node)
        total = body.get("total_nodes") if body else None
        good = total == expected
        ok &= good
        print(f"  {node}: total_nodes {total}" + ("" if good else f"   <-- expected {expected}"))
    print(f"every node counts {expected} nodes" if ok else "a node counts the wrong number of nodes")
    return 0 if ok else 1


def cmd_converge(seconds):
    started = time.time()
    while True:
        ok, lines = ring_view()
        if ok:
            print(f"converged in {time.time() - started:.0f}s ({lines[0].split(' ', 1)[1]})")
            return 0
        if time.time() - started >= seconds:
            print(f"not converged after {seconds}s: " + "; ".join(lines))
            return 1
        time.sleep(1)


def percentile(values, p):
    if not values:
        return 0.0
    ordered = sorted(values)
    return ordered[min(len(ordered) - 1, int(round(p / 100 * (len(ordered) - 1))))]


def cmd_storm(seconds, writers, deleters):
    """Drive the two ask edges that once formed a cycle across nodes, on every node at once.

    A write to a brand-new index makes the orchestrator canvass its peers for a schema from
    inside its mailbox; a cluster-wide index delete fans out to every node. A deadlock between
    them is permanent, so it shows in `probe` afterwards, not here. Here it shows as the
    latency and timeout numbers this prints, which are the baseline the cluster work moves.
    """
    counts = collections.defaultdict(collections.Counter)
    took = collections.defaultdict(list)
    lock = threading.Lock()
    stop = threading.Event()
    run = f"{int(time.time()) % 100000}"

    def record(kind, status, seconds_):
        with lock:
            counts[kind][str(status)] += 1
            took[kind].append(seconds_)

    def writer(node, tag):
        i = 0
        while not stop.is_set():
            status, t, _ = call("PUT", f"{node}/api/w{run}n{tag}x{i}/document",
                                {"id": "a", "doc": {"title": f"t{i}", "n": i}})
            record("new-index write", status, t)
            i += 1

    def deleter(node, tag):
        j = 0
        while not stop.is_set():
            idx = f"d{run}n{tag}x{j}"
            status, t, _ = call("PUT", f"{node}/api/{idx}/document",
                                {"id": "a", "doc": {"title": "gone soon"}})
            record("create for delete", status, t)
            status, t, _ = call("DELETE", f"{node}/api/{idx}")
            record("index delete", status, t)
            j += 1

    threads = []
    for k, node in enumerate(NODES):
        threads += [threading.Thread(target=writer, args=(node, f"{k}{t}"), daemon=True)
                    for t in range(writers)]
        threads += [threading.Thread(target=deleter, args=(node, f"{k}{t}"), daemon=True)
                    for t in range(deleters)]
    for t in threads:
        t.start()
    time.sleep(seconds)
    stop.set()
    # A call parked in a stuck actor returns only at its own timeout.
    for t in threads:
        t.join(OP_TIMEOUT + 5)

    for kind in ("new-index write", "create for delete", "index delete"):
        c = counts[kind]
        total = sum(c.values())
        ok = c.get("200", 0) + c.get("201", 0)
        other = {k: v for k, v in sorted(c.items()) if k not in ("200", "201")}
        t = took[kind]
        print(f"METRIC storm {kind:<17} {total:>4} ops  {ok / seconds:5.2f} ok/s  "
              f"p50 {percentile(t, 50):5.2f}s  p99 {percentile(t, 99):5.2f}s  "
              f"max {max(t, default=0):5.2f}s  not-ok {json.dumps(other)}")
    return 0


# A request slower than this under the cross-node load is a stall, not a slow disk: every
# one of them does a few milliseconds of local work, and the stalls this looks for end at a
# 5 s or 60 s timeout.
CROSS_STALL_SECS = 5.0


def cross_load(label, seconds, writers, request):
    """Run `request(node, tag, i)` from `writers` threads per node for `seconds`.

    Prints one METRIC line and exits 1 if any request failed or stalled. Every node takes
    requests at once, as it does behind a load balancer: that is what sends forwards both ways
    between nodes, which a single entry node never does.
    """
    took, statuses = [], collections.Counter()
    lock = threading.Lock()
    stop = time.time() + seconds

    def loop(node, tag):
        i = 0
        while time.time() < stop:
            status, t = request(node, tag, i)
            with lock:
                took.append(t)
                statuses[str(status)] += 1
            i += 1

    threads = [threading.Thread(target=loop, args=(node, f"{k}{w}"), daemon=True)
               for k, node in enumerate(NODES) for w in range(writers)]
    for t in threads:
        t.start()
    for t in threads:
        t.join(seconds + OP_TIMEOUT + 70)

    ok = statuses.get("200", 0) + statuses.get("201", 0)
    failed = {k: v for k, v in sorted(statuses.items()) if k not in ("200", "201")}
    stalled = sum(1 for t in took if t > CROSS_STALL_SECS)
    print(f"METRIC cross {label:<10} {len(took):>6} ops {ok / seconds:8.1f} ok/s  "
          f"p50 {percentile(took, 50):5.2f}s  p99 {percentile(took, 99):5.2f}s  "
          f"max {max(took, default=0):5.2f}s  over {CROSS_STALL_SECS:.0f}s {stalled}  "
          f"not-ok {json.dumps(failed)}")
    good = took and not failed and not stalled
    print(f"{len(took)} requests, none failed or took over {CROSS_STALL_SECS:.0f}s" if good else
          f"{sum(failed.values())} failed and {stalled} took over {CROSS_STALL_SECS:.0f}s "
          f"of {len(took)}")
    return 0 if good else 1


def cmd_mints(seconds, writers):
    """New-index writes through every node, each with its own id.

    Unlike the storm, whose writes all carry id "a" and so mint every index on the one node
    that owns that key, varied ids spread the mints over every node — which is what tenants
    creating indexes behind a load balancer do. Each node then canvasses its peers for a schema
    while they canvass it.
    """
    run = int(time.time()) % 100000

    def request(node, tag, i):
        status, t, _ = call("PUT", f"{node}/api/m{run}n{tag}x{i}/document",
                            {"id": f"k{tag}x{i}", "doc": {"title": f"t{i}", "n": i}},
                            timeout=OP_TIMEOUT)
        return status, t

    return cross_load("mints", seconds, writers, request)


def cmd_bulks(seconds, writers, index):
    """Bulk writes of 30 documents through every node into an index every node already holds.

    Each batch spreads over every shard, so every node forwards shares to every other node at
    the same time. The timeout is past the peer timeout (60 s), so a forward that waits it out
    shows as its latency rather than as this client giving up first.
    """
    def request(node, tag, i):
        docs = [{"id": f"x{tag}b{i}d{d}", "doc": {"title": "cross", "n": d}} for d in range(30)]
        status, t, body = call("POST", f"{node}/api/{index}/_bulk", docs, timeout=75)
        # A batch is answered 207 with documents refused inside it — a node whose shard map is
        # missing a peer's shards does exactly that — so a refused document fails the batch.
        if status in (200, 207) and isinstance(body, dict) and body.get("errors"):
            return "partial", t
        return status, t

    return cross_load("bulks", seconds, writers, request)


def cmd_writes(seconds, writers, index):
    """Single writes through every node into an index every node holds, each with its own id.

    Two writes in three belong to a shard on another node, and the router sends each to its
    owner, where it arrives as a peer's op — so this is the owners' peer entry under load.
    """
    def request(node, tag, i):
        status, t, _ = call("PUT", f"{node}/api/{index}/document",
                            {"id": f"w{tag}x{i}", "doc": {"title": "cross", "n": i}},
                            timeout=OP_TIMEOUT)
        return status, t

    return cross_load("writes", seconds, writers, request)


def cmd_searches(seconds, writers, index):
    """Searches through every node at once, each one fanned out to every node.

    A search with no routing key asks every node's shards; the receiving node serves its own
    half locally and gathers the peers'. Many at once is what shows whether either half is
    served one at a time.
    """
    def request(node, tag, i):
        status, t, _ = call("POST", f"{node}/api/{index}/search",
                            {"query": "title:cross", "limit": 10}, timeout=OP_TIMEOUT)
        return status, t

    return cross_load("searches", seconds, writers, request)


def cmd_bulkmints(seconds, writers):
    """Bulk writes through every node, each into an index of its own that does not exist yet.

    The node that receives one mints the schema from the whole batch, then forwards each other
    node its share. Minting needs the orchestrator's mailbox, so this is the fan-out that ran
    from inside it: two nodes doing so at once waited on each other's mailboxes.
    """
    run = int(time.time()) % 100000

    def request(node, tag, i):
        docs = [{"id": f"x{tag}b{i}d{d}", "doc": {"title": "minted", "n": d}} for d in range(30)]
        status, t, body = call("POST", f"{node}/api/bm{run}n{tag}x{i}/_bulk", docs, timeout=75)
        if status in (200, 207) and isinstance(body, dict) and body.get("errors"):
            return "partial", t
        return status, t

    return cross_load("bulkmints", seconds, writers, request)


def cmd_samemint(rounds, writers):
    """First writes to one new index, through every node at the same moment, round after round.

    The ids differ, so each write routes to its own owner and several nodes mint the same index
    at once — a tenant's first burst into a new index behind a load balancer. Exactly one of
    them may mint; the rest adopt its schema. Prints the index prefix on its last line so the
    shell can count, from the node logs, how many nodes minted each index.
    """
    run = int(time.time()) % 100000
    prefix = f"sm{run}r"
    took, statuses = [], collections.Counter()
    lock = threading.Lock()
    threads_per_round = writers * len(NODES)
    for r in range(rounds):
        index = f"{prefix}{r}x"
        gate = threading.Barrier(threads_per_round)

        def write(node, k):
            gate.wait()
            status, t, _ = call("PUT", f"{node}/api/{index}/document",
                                {"id": f"k{k}", "doc": {"title": f"t{k}", "n": k}},
                                timeout=OP_TIMEOUT)
            with lock:
                took.append(t)
                statuses[str(status)] += 1

        threads = [threading.Thread(target=write, args=(node, n * writers + w), daemon=True)
                   for n, node in enumerate(NODES) for w in range(writers)]
        for t in threads:
            t.start()
        for t in threads:
            t.join(OP_TIMEOUT + 5)

    ok = statuses.get("200", 0) + statuses.get("201", 0)
    failed = {k: v for k, v in sorted(statuses.items()) if k not in ("200", "201")}
    stalled = sum(1 for t in took if t > CROSS_STALL_SECS)
    print(f"METRIC cross samemint {len(took):>4} writes to {rounds} indexes  ok {ok}  "
          f"p50 {percentile(took, 50):5.2f}s  p99 {percentile(took, 99):5.2f}s  "
          f"max {max(took, default=0):5.2f}s  not-ok {json.dumps(failed)}")
    good = took and not failed and not stalled
    print(("none failed or stalled" if good else
           f"{sum(failed.values())} failed and {stalled} took over {CROSS_STALL_SECS:.0f}s")
          + f"; index prefix {prefix}")
    return 0 if good else 1


def cmd_probe(timeout):
    ok = True
    stamp = int(time.time() * 1000) % 10**9
    for k, node in enumerate(NODES):
        idx = f"probe{k}x{stamp}"
        w, wt, _ = call("PUT", f"{node}/api/{idx}/document",
                        {"id": "p", "doc": {"title": "probe"}}, timeout=timeout)
        d, dt, _ = call("DELETE", f"{node}/api/{idx}", timeout=timeout)
        good = w in (200, 201) and d == 200
        ok &= good
        print(f"  {node}: write {w} in {wt:.1f}s, delete {d} in {dt:.1f}s"
              + ("" if good else "   <-- stuck or refused"))
    print(f"all {len(NODES)} nodes answered" if ok else "a node is stuck or refusing")
    return 0 if ok else 1


def cmd_seed(index, count):
    failed = 0
    for i in range(count):
        node = NODES[i % len(NODES)]
        status, _, _ = call("PUT", f"{node}/api/{index}/document",
                            {"id": f"d{i}", "doc": {"title": "survivor", "n": i}})
        failed += status not in (200, 201)
    print(f"wrote {count - failed}/{count} documents to '{index}'")
    return 0 if failed == 0 else 1


def cmd_declare(index):
    """An index every node holds, whichever its documents go to. One made by writes is only on the
    nodes they went to, and a node without it refuses to drop it while a member is away."""
    schema = {"fields": {"title": {"type": "text"}, "n": {"type": "i64"}}}
    status, _, body = call("PUT", f"{NODES[0]}/api/{index}/_config", schema)
    stored = body.get("nodes") if isinstance(body, dict) else None
    print(f"declaring '{index}': {status}, stored on {stored} of {len(NODES)} nodes")
    return 0 if status == 200 and stored == len(NODES) else 1


def cmd_count(index, count):
    """Every document `seed` wrote is found through every node. A write is searchable at the index's
    next commit, a few seconds away, so wait for it; one that is lost is still missing after that.
    The answer has to be whole too: a node the cluster refused, asked for its share still, was named
    as failed in every search, with every document found (AA22)."""
    def found(node):
        status, _, body = call("POST", f"{node}/api/{index}/search",
                               {"query": "title:survivor", "limit": 1})
        if not isinstance(body, dict):
            return status, None, None
        stats = body.get("stats", {})
        absent = len(stats.get("nodes", {}).get("failed", [])) + stats.get("shards", {}).get("failed", 0)
        return status, body.get("total_hits"), absent

    deadline = time.time() + 15
    while True:
        views = {node: found(node) for node in NODES}
        ok = all(view == (200, count, 0) for view in views.values())
        if ok or time.time() >= deadline:
            break
        time.sleep(0.5)
    for node, (status, hits, absent) in views.items():
        lost = "" if (status, hits) == (200, count) else "   <-- lost"
        partial = f"   <-- {absent} nodes and shards missing from the answer" if absent else ""
        print(f"  {node}: {status}, {hits} of {count} found{lost}{partial}")
    print(f"every node finds all {count}" if ok else "a node is missing documents, or says its answer is partial")
    return 0 if ok else 1


def cmd_metrics(index, count):
    """Min and max of `n` over the documents `seed` wrote, asked through every node: the answer
    merges every node's share, so each node reports 0 and count - 1 whichever shard holds them."""
    ok = True
    for node in NODES:
        status, _, body = call("POST", f"{node}/api/{index}/search",
                               {"query": "title:survivor", "limit": 0,
                                "metrics": {"min": ["n"], "max": ["n"]}})
        metrics = body.get("metrics") if status == 200 and isinstance(body, dict) else None
        low = (metrics or {}).get("min", {}).get("n")
        high = (metrics or {}).get("max", {}).get("n")
        good = low == 0 and high == count - 1
        ok &= good
        print(f"  {node}: {status}, min {low}, max {high}" + ("" if good else f"   <-- expected 0 and {count - 1}"))
    print(f"every node merges min 0 and max {count - 1}" if ok else "a node merged the wrong range")
    return 0 if ok else 1


def cmd_rewrite(index, count):
    """Write every document `seed` wrote again with a new title, then search through every node:
    the new version is found for each, and the old one for none. A write of an existing id that
    the ring places on a shard other than the one holding it leaves the old copy behind (V1).
    """
    failed = 0
    for i in range(count):
        node = NODES[i % len(NODES)]
        status, _, _ = call("PUT", f"{node}/api/{index}/document",
                            {"id": f"d{i}", "doc": {"title": "rewritten", "n": i}})
        failed += status not in (200, 201)
    if failed:
        print(f"{failed} of {count} rewrites refused")
        return 1
    # A write is searchable at the index's next commit, a few seconds away, so wait for it. An old
    # copy left on a shard the ring no longer routes the id to is never overwritten, and stays.
    def seen(node):
        found = {}
        for title in ("rewritten", "survivor"):
            status, _, body = call("POST", f"{node}/api/{index}/search",
                                   {"query": f"title:{title}", "limit": 1})
            found[title] = body.get("total_hits") if status == 200 and isinstance(body, dict) else None
        return found

    deadline = time.time() + 15
    while True:
        views = {node: seen(node) for node in NODES}
        ok = all(v["rewritten"] == count and v["survivor"] == 0 for v in views.values())
        if ok or time.time() >= deadline:
            break
        time.sleep(1)
    for node, found in views.items():
        good = found["rewritten"] == count and found["survivor"] == 0
        print(f"  {node}: {found['rewritten']} rewritten, {found['survivor']} old copies still found"
              + ("" if good else "   <-- stale"))
    print(f"every node finds the {count} rewritten and no old copy" if ok
          else "an old copy outlived its rewrite")
    return 0 if ok else 1


def cmd_missing():
    """A search is a 404 only when no node holds the index: never created, or deleted with its
    schema. One written a moment ago through another node is found, however many nodes have not
    yet heard of it."""
    ok = True
    stamp = int(time.time() * 1000) % 10**9
    query = {"query": "title:probe", "limit": 1}

    def expect(node, idx, want, what):
        nonlocal ok
        for route in ("search", "search/stream"):
            status, _, body = call("POST", f"{node}/api/{idx}/{route}", query)
            code = body.get("code") if isinstance(body, dict) else None
            good = status == want and (want != 404 or code == "index_not_found")
            ok &= good
            if not good:
                print(f"  {node} {route} {what}: {status} {code}   <-- expected {want}")

    for k, writer in enumerate(NODES):
        idx = f"missing{k}x{stamp}"
        for node in NODES:
            expect(node, idx, 404, "before any write")
        w, _, _ = call("PUT", f"{writer}/api/{idx}/document", {"id": "p", "doc": {"title": "probe"}})
        ok &= w in (200, 201)
        for node in NODES:
            expect(node, idx, 200, f"just written through {writer}")
        d, _, _ = call("DELETE", f"{writer}/api/{idx}?delete_schema=true")
        ok &= d == 200
        for node in NODES:
            expect(node, idx, 404, "after the delete")
        print(f"  written through {writer}: write {w}, delete {d}")
    print("every node agrees on what exists" if ok else "a node answered against what exists")
    return 0 if ok else 1


def cmd_arrays(index, count, elements):
    """A hit's arrays are capped on whichever node answers, whichever node holds the document.

    The documents are written by id, so they spread across the nodes' shards; a search through
    any node fans out to all of them, and every hit has to come back capped and say so."""
    ok = True
    addresses = [f"10.{n >> 16 & 255}.{n >> 8 & 255}.{n & 255}" for n in range(elements)]
    for i in range(count):
        node = NODES[i % len(NODES)]
        status, _, _ = call("PUT", f"{node}/api/{index}/document",
                            {"id": f"r{i}", "doc": {"title": "intel", "string_ipv4": addresses}},
                            timeout=120)
        ok &= status in (200, 201)
    if not ok:
        print(f"could not write {count} documents of {elements} addresses to '{index}'")
        return 1

    deadline = time.time() + 30
    while time.time() < deadline:
        _, _, body = call("POST", f"{NODES[0]}/api/{index}/search", {"query": "title:intel", "limit": 0})
        if isinstance(body, dict) and body.get("total_hits") == count:
            break
        time.sleep(1)

    def check(node, request, want):
        status, secs, body = call("POST", f"{node}/api/{index}/search", request, timeout=60)
        hits = body.get("hits", []) if isinstance(body, dict) else []
        lengths = {len(h.get("string_ipv4", [])) for h in hits}
        reported = {h.get("_truncated_arrays", {}).get("string_ipv4") for h in hits}
        size = len(json.dumps(body)) if body is not None else 0
        good = (status == 200 and len(hits) == count and lengths == {want}
                and reported == {elements})
        print(f"  {node} {request.get('array', 'default')}: {status}, {len(hits)} hits, "
              f"lengths {sorted(lengths)}, reported {sorted(r for r in reported if r)}, "
              f"{size} bytes in {secs:.2f}s" + ("" if good else f"   <-- expected {want} each"))
        return good

    for node in NODES:
        ok &= check(node, {"query": "title:intel", "limit": count}, 1000)
        ok &= check(node, {"query": "title:intel", "limit": count, "array": 5}, 5)
        status, _, _ = call("POST", f"{node}/api/{index}/search",
                            {"query": "title:intel", "array": 100001})
        ok &= status == 400
        if status != 400:
            print(f"  {node} array past the maximum: {status}   <-- expected 400")
    print(f"every node capped all {count} hits" if ok else "a node returned an uncapped or unreported array")
    return 0 if ok else 1


def cmd_ghosts(index):
    """Ghost fields across the cluster: declared once, held at one thumbprint everywhere, and fed
    by a write through any node — so a stem search through any node finds every row."""
    ok = True
    declaration = {"fields": {
        "text": {"type": "text"},
        "lang": {"type": "string"},
        "text_en": {"type": "text", "tokenizer": "en_stem",
                    "ghost": {"source": "text", "when": {"field": "lang", "in": ["en"]}}},
        "text_rest": {"type": "text",
                      "ghost": {"source": "text", "when": {"field": "lang", "not_in": ["en"]}}},
    }}
    status, _, body = call("PUT", f"{NODES[0]}/api/{index}/_config", declaration)
    stored = body.get("nodes") if isinstance(body, dict) else None
    if status != 200 or stored != len(NODES):
        print(f"declaring '{index}': {status}, stored on {stored} nodes   <-- expected 200 on all")
        return 1

    thumbprints = set()
    for node in NODES:
        _, _, config = call("GET", f"{node}/api/{index}/_config")
        fields = {f.get("name"): f for f in (config or {}).get("fields", [])}
        thumbprints.add((config or {}).get("thumbprint"))
        if fields.get("text_en", {}).get("ghost") != declaration["fields"]["text_en"]["ghost"]:
            print(f"  {node} does not report text_en as declared: {fields.get('text_en')}")
            ok = False
    if len(thumbprints) != 1:
        print(f"  the nodes hold different schemas: {sorted(map(str, thumbprints))}")
        ok = False

    for k, node in enumerate(NODES):
        status, _, _ = call("PUT", f"{node}/api/{index}/document",
                            {"id": f"en{k}", "doc": {"lang": "en", "text": f"running node{k}"}})
        ok &= status in (200, 201)
    status, _, _ = call("PUT", f"{NODES[-1]}/api/{index}/document",
                        {"id": "hr", "doc": {"lang": "hr", "text": "running"}})
    ok &= status in (200, 201)
    status, _, body = call("PUT", f"{NODES[0]}/api/{index}/document",
                           {"id": "named", "doc": {"lang": "en", "text": "x", "text_en": "y"}})
    if status != 400:
        print(f"  a write naming a ghost: {status}   <-- expected 400")
        ok = False

    deadline = time.time() + 30
    while time.time() < deadline:
        _, _, body = call("POST", f"{NODES[0]}/api/{index}/search", {"query": "text:running", "limit": 0})
        if isinstance(body, dict) and body.get("total_hits") == len(NODES) + 1:
            break
        time.sleep(1)

    for node in NODES:
        for query, want in (("text_en:run", len(NODES)), ("text_rest:running", 1)):
            status, _, body = call("POST", f"{node}/api/{index}/search", {"query": query, "limit": 10})
            hits = body.get("hits", []) if isinstance(body, dict) else []
            carried = [h.get("id") for h in hits if "text_en" in h or "text_rest" in h]
            good = status == 200 and len(hits) == want and not carried
            ok &= good
            print(f"  {node} {query}: {status}, {len(hits)} hits" +
                  ("" if good else f"   <-- expected {want}, none carrying a ghost ({carried})"))
    print("every node holds and feeds the ghosts alike" if ok else "a node disagrees about the ghosts")
    return 0 if ok else 1


def cmd_merges(index, count):
    """The searches 0.3.11 merges across nodes, asked through every node over documents written
    through every node, so each answer is the sum of every node's share:

    - `metrics.values` of `kind` with `top 2`: a 50%, b and c 25% each — a and b listed (a tie
      goes to the lower value), c's count in `other`, nothing marked inexact;
    - `grep` of `needle\\d+` over `body`: exactly the documents holding it, the report not partial;
    - a sort on the json path `cells.amount`: the highest three in order, wherever they live;
    - the term regex `kind:/[bc]/`: half the documents.
    """
    declaration = {"fields": {
        "title": {"type": "text"},
        "kind": {"type": "string"},
        "body": {"type": "text"},
        "body_sub": {"type": "text", "tokenizer": "trigram", "ghost": {"source": "body"}},
        "cells": {"type": "json"},
    }}
    status, _, body = call("PUT", f"{NODES[0]}/api/{index}/_config", declaration)
    if status != 200:
        print(f"declaring '{index}': {status} {body}   <-- expected 200")
        return 1

    kinds = ["a", "b", "a", "c"]
    failed = 0
    for i in range(count):
        node = NODES[i % len(NODES)]
        text = f"line one\nfn handler_{i}()\n" + (f"needle{i} here\n" if i % 3 == 0 else "")
        status, _, _ = call("PUT", f"{node}/api/{index}/document",
                            {"id": f"m{i}", "doc": {"title": "merge", "kind": kinds[i % 4],
                                                     "body": text, "cells": {"amount": i}}})
        failed += status not in (200, 201)
    if failed:
        print(f"{failed} of {count} writes refused")
        return 1
    deadline = time.time() + 30
    while time.time() < deadline:
        _, _, body = call("POST", f"{NODES[0]}/api/{index}/search", {"query": "title:merge", "limit": 0})
        if isinstance(body, dict) and body.get("total_hits") == count:
            break
        time.sleep(1)

    a = sum(1 for i in range(count) if kinds[i % 4] == "a")
    b = sum(1 for i in range(count) if kinds[i % 4] == "b")
    c = count - a - b
    want_values = {"counts": [{"value": "a", "count": a}, {"value": "b", "count": b}], "other": c}
    want_grep = sum(1 for i in range(count) if i % 3 == 0)
    want_sorted = [f"m{i}" for i in range(count - 1, count - 4, -1)]
    ok = True
    for node in NODES:
        def search(request):
            status, _, body = call("POST", f"{node}/api/{index}/search", request)
            return status, body if isinstance(body, dict) else {}

        status, body = search({"query": "title:merge", "limit": 0,
                               "metrics": {"values": ["kind"], "top": 2}})
        got = body.get("metrics", {}).get("values", {}).get("kind")
        good = status == 200 and got == want_values
        ok &= good
        print(f"  {node} values: {status}, {got}" + ("" if good else f"   <-- expected {want_values}"))

        status, body = search({"query": "title:merge", "limit": 0,
                               "grep": {"field": "body", "pattern": "needle\\d+"}})
        hits, report = body.get("total_hits"), body.get("grep") or {}
        good = status == 200 and hits == want_grep and not report.get("partial")
        ok &= good
        print(f"  {node} grep: {status}, {hits} matched, report {report}"
              + ("" if good else f"   <-- expected {want_grep}, not partial"))

        status, body = search({"query": "title:merge", "limit": 3, "fields": ["id"],
                               "sort": {"field": "cells.amount", "order": "desc"}})
        got = [h.get("id") for h in body.get("hits", [])]
        good = status == 200 and got == want_sorted
        ok &= good
        print(f"  {node} json sort: {status}, {got}" + ("" if good else f"   <-- expected {want_sorted}"))

        status, body = search({"query": "kind:/[bc]/", "limit": 0})
        hits = body.get("total_hits")
        good = status == 200 and hits == b + c
        ok &= good
        print(f"  {node} term regex: {status}, {hits}" + ("" if good else f"   <-- expected {b + c}"))
    print("every node merges values, grep, a json sort and a term regex across the nodes" if ok
          else "a node merged a search wrongly")
    return 0 if ok else 1

def cmd_stats():
    """The swarm counters each node keeps, as METRIC lines. Always exits 0."""
    for node in NODES:
        v = health(node) or {}
        print(f"METRIC {node} dial_failures {v.get('dial_failures')} "
              f"bootstrap_successes {v.get('bootstrap_successes')} "
              f"routing_updates {v.get('routing_updates')}")
    return 0


def cmd_warm(index, limit=60):
    """Send a bulk batch through every node until all of them answer inside a second.

    A node that restarted holds no schema for an index minted while it was away, and its first
    write there canvasses the peers from inside its mailbox — seconds, when a peer restarted
    with it. A fault injected in that window lands on requests already queued behind the
    canvass, which then wait out the whole request timeout, and the fault's numbers measure
    that timing rather than the build. This is the settling step before one.
    """
    started = time.time()
    rounds = 0
    while True:
        rounds += 1
        slowest = []
        for k, node in enumerate(NODES):
            docs = [{"id": f"warm{rounds}n{k}d{d}", "doc": {"title": "warm", "n": d}}
                    for d in range(30)]
            status, took, _ = call("POST", f"{node}/api/{index}/_bulk", docs, timeout=OP_TIMEOUT)
            slowest.append((node, status, took))
        if all(st in (200, 201) and took < 1.0 for _, st, took in slowest):
            print(f"every node answers in under 1s after {time.time() - started:.0f}s "
                  f"({rounds} round{'s' if rounds > 1 else ''})")
            return 0
        if time.time() - started >= limit:
            print("not settled after {}s: {}".format(limit, "; ".join(
                f"{n} {st} in {t:.1f}s" for n, st, t in slowest)))
            return 1
        time.sleep(1)


# Detection takes up to 2 × interval + timeout + 10 s: libp2p lets the first missed ping pass,
# and the second is sent on a fresh stream whose opening has a fixed 10 s timeout. At the
# defaults (10 s, 10 s) that is 40 s; a margin on top for the health poll.
NOTICE_WITHIN_SECS = 45
FAST_SECS = 2.0


def cmd_pings_clean():
    """Every node reports no failed liveness ping. Run after load: a busy node that answers
    pings late would be declared lost while it is serving, which is worse than not detecting."""
    reported = []
    for node in NODES:
        v = health(node) or {}
        if "ping_failures" not in v:
            print(f"{node} does not report ping_failures; this build has no liveness pings")
            return 0
        reported.append((node, v["ping_failures"]))
    bad = [f"{n} {c}" for n, c in reported if c]
    print("no node failed a liveness ping" if not bad else "failed pings: " + ", ".join(bad))
    return 0 if not bad else 1


def cmd_fault(seconds, fault_from, fault_to, index):
    """What the first node's clients see while another node is faulted.

    The shell side does the faulting on the same clock: it starts this, waits `fault_from`
    seconds, faults the peer, and restores it at `fault_to`. Health is polled every second,
    searches fan out to every node, and single writes go to `index` (which must already exist,
    so no write here mints a schema). Exits 1 if health ever failed to answer in 5 s — the one
    property that must hold on a node whose peer is gone.
    """
    node = NODES[0]
    started = time.time()
    events = []
    lock = threading.Lock()

    def rec(kind, at, status, took, extra=None):
        with lock:
            events.append((at - started, kind, status, took, extra))

    def loop(kind, fn, pause):
        while time.time() - started < seconds:
            at = time.time()
            status, took, extra = fn()
            rec(kind, at, status, took, extra)
            time.sleep(max(0, pause - (time.time() - at)))

    def health_once():
        status, took, body = call("GET", node + "/_cluster/health", timeout=5)
        view = (body.get("connected_nodes"), body.get("status")) if isinstance(body, dict) else None
        return status, took, view

    def search_once():
        status, took, _ = call("POST", f"{node}/api/survivor/search",
                               {"query": "title:survivor", "limit": 1})
        return status, took, None

    counter = iter(range(10**9))
    counter_lock = threading.Lock()

    def next_id():
        with counter_lock:
            return next(counter)

    # Past the router's own give-up (two attempts at the transport timeout), so a write the
    # cluster refused reads as its status, not as this client losing patience first.
    write_timeout = 45

    def write_once():
        i = next_id()
        status, took, _ = call("PUT", f"{node}/api/{index}/document",
                               {"id": f"f{i}", "doc": {"title": "during", "n": i}},
                               timeout=write_timeout)
        return status, took, None

    def bulk_once():
        # Spread over every shard, so each batch has a share for the frozen node.
        base = next_id() * 1000
        docs = [{"id": f"b{base + k}", "doc": {"title": "during", "n": k}} for k in range(30)]
        status, took, body = call("POST", f"{node}/api/{index}/_bulk", docs, timeout=write_timeout)
        if status not in (200, 207):
            return status, took, None
        # Each document is stored or has a reason naming it by its place in the batch, and only
        # a batch stored whole is a 200.
        written, errors = body.get("items_written", 0), body.get("errors", [])
        named = {e.split(":")[0] for e in errors if e.startswith("document ")}
        told = written + len(errors) == len(docs) and len(named) == len(errors)
        return status, took, (written, told and (status == 200) == (not errors))

    # Several single writers: one parked on a key the frozen node owns must not hide whether
    # writes to every other key kept going.
    loops = [("health", health_once, 1.0), ("search", search_once, 0.5),
             ("bulk", bulk_once, 0.5)] + [("write", write_once, 0.2)] * 4
    threads = [threading.Thread(target=loop, args=a, daemon=True) for a in loops]
    for t in threads:
        t.start()
    for t in threads:
        t.join(seconds + write_timeout + 30)

    def phase(t):
        return "before" if t < fault_from else ("during" if t < fault_to else "after")

    for kind in ("write", "bulk", "search"):
        for ph in ("before", "during", "after"):
            es = [e for e in events if e[1] == kind and phase(e[0]) == ph]
            if not es:
                continue
            t = [e[3] for e in es]
            ok = sum(1 for e in es if e[2] in (200, 201, 207))
            other = collections.Counter(str(e[2]) for e in es if e[2] not in (200, 201, 207))
            docs = ""
            if kind == "bulk":
                written = sum(e[4][0] for e in es if e[4])
                partial = sum(1 for e in es if e[2] == 207)
                docs = f"  docs {written}/{30 * len(es)} (207 {partial})"
            print(f"METRIC fault {kind:<6} {ph:<6} {len(es):>4} ops  ok {ok:>4}  "
                  f"p50 {percentile(t, 50):5.2f}s  max {max(t):5.2f}s  not-ok {json.dumps(dict(other))}"
                  f"{docs}")
    health = sorted(e for e in events if e[1] == "health")
    healthy_view = health[0][4] if health else None
    noticed = next((e[0] for e in health
                    if fault_from <= e[0] < fault_to + 5 and e[4] != healthy_view), None)
    print("METRIC fault node1 health noticed the fault "
          + (f"{noticed - fault_from:.0f}s after it began" if noticed is not None
             else f"never (stayed {healthy_view})"))
    # Health can name the peer as not in sync before its connection is given up: a request that did
    # not find it is enough. The loss is when it counts one node fewer, and only from then on is a
    # request refused at once.
    lost = next((e[0] for e in health
                 if fault_from <= e[0] < fault_to and e[4] and healthy_view
                 and e[4][0] < healthy_view[0]), None)
    print("METRIC fault node1 counted one node fewer "
          + (f"{lost - fault_from:.0f}s after it began" if lost is not None else "never"))

    # RESULT lines are verdicts the shell side turns into PASS/FAIL, one per property.
    answered = [e for e in events if e[1] == "bulk" and e[4]]
    silent = sum(1 for e in answered if not e[4][1])
    partial = sum(1 for e in answered if e[2] == 207)
    print(f"RESULT {'FAIL' if silent or not partial else 'PASS'} every bulk answer names each "
          f"document it did not store, under a 207 ({len(answered)} answers, {partial} partial, "
          f"{silent} that did not)")
    within = NOTICE_WITHIN_SECS
    if noticed is not None and noticed - fault_from <= within:
        print(f"RESULT PASS node1 health noticed the frozen peer within {within}s "
              f"({noticed - fault_from:.0f}s)")
    else:
        print(f"RESULT FAIL node1 health noticed the frozen peer within {within}s "
              + ("(never)" if noticed is None else f"({noticed - fault_from:.0f}s)"))

    # Once the peer is known lost, a request for it should be answered at once, not waited on.
    if lost is not None:
        settled = lost + 2
        late = [e for e in events if e[1] in ("write", "bulk", "search")
                and settled <= e[0] < fault_to - 1]
        slowest = max((e[3] for e in late), default=0.0)
        verdict = "PASS" if late and slowest < FAST_SECS else "FAIL"
        print(f"RESULT {verdict} requests started after the peer was counted lost answered within "
              f"{FAST_SECS:.0f}s ({len(late)} requests, slowest {slowest:.2f}s)")
    else:
        print("RESULT FAIL node1 counted the frozen peer lost (never)")

    failed = [e for e in health if e[2] != 200]
    verdict = "PASS" if health and not failed else "FAIL"
    print(f"RESULT {verdict} node1 kept answering health while a peer was frozen "
          f"({len(health) - len(failed)} of {len(health)} polls within 5s)")
    return 0


def edited_text(node):
    """The name of an MCP text to edit: any one that every build has."""
    _, _, body = call("GET", f"{node}/_mcp/texts")
    return body["texts"][0]["name"]


def cmd_missed(index):
    """A drop and an edit made while a node may be away. How they are answered depends on whether
    its loss was noticed yet; `alike`, once it is back, is the verdict on them."""
    node = NODES[0]
    text = f"{node}/_mcp/texts/{edited_text(node)}"
    dropped, _, _ = call("DELETE", f"{node}/api/{index}?delete_schema=true", timeout=90)
    edited, _, body = call("PUT", text, {"text": f"edited while a node was away {index}"}, timeout=90)
    missed = len(body.get("missed", [])) if isinstance(body, dict) else None
    ok = dropped in (200, 503) and edited == 200
    print(f"drop of '{index}' answered {dropped}, edit {edited} with {missed} node(s) missed")
    return 0 if ok else 1


def hang_up(node, method, path, body, after):
    """Send a request whole, and close the connection `after` seconds later without reading."""
    at = urllib.parse.urlsplit(node)
    raw = b"" if body is None else json.dumps(body).encode()
    head = (f"{method} {path} HTTP/1.1\r\nhost: {at.netloc}\r\ncontent-type: application/json\r\n"
            f"content-length: {len(raw)}\r\n\r\n")
    with socket.create_connection((at.hostname, at.port), timeout=OP_TIMEOUT) as conn:
        conn.sendall(head.encode() + raw)
        time.sleep(after)


def cmd_hangups(count):
    """A change to every node whose client goes away while it runs, a little later each time. It
    is made on every node or on none; `alike`, asked next, says whether that held."""
    stamp = int(time.time() * 1000) % 10**9
    text = edited_text(NODES[0])
    jobs = []
    for k in range(count):
        node = NODES[k % len(NODES)]
        for index in (f"hangup{k}x{stamp}", f"gone{k}x{stamp}"):
            docs = [{"id": f"d{i}", "doc": {"title": "kept", "n": i}} for i in range(20)]
            status, _, _ = call("POST", f"{node}/api/{index}/_bulk", docs)
            if status != 200:
                print(f"'{index}' was not written through {node}: {status}")
                return 1
        jobs.append((node, k))
    for node, k in jobs:
        after = k * 0.0005
        _, _, config = call("GET", f"{node}/api/hangup{k}x{stamp}/_config")
        change = {"description": "changed", "fields": config["fields"]}
        hang_up(node, "PUT", f"/api/hangup{k}x{stamp}/_config", change, after)
        hang_up(node, "PUT", f"/_mcp/texts/{text}", {"text": f"edit {k} of {stamp}"}, after / 4)
        hang_up(node, "DELETE", f"/api/gone{k}x{stamp}?delete_schema=true", None, after)
    print(f"{count} schema changes, {count} edits and {count} drops left by their clients")
    return 0


def held_by(node):
    """What one node holds that every node has to hold alike, or None if it does not answer."""
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        texts, shapes, listing, health = pool.map(
            lambda path: call("GET", node + path)[2],
            ("/_mcp/texts", "/_mcp/shapes", "/_indexes", "/_cluster/health"))
        if not all(isinstance(body, dict) for body in (texts, shapes, listing, health)):
            return None
        names = [entry["name"] for entry in listing["indexes"]]
        configs = pool.map(lambda name: call("GET", f"{node}/api/{name}/_config")[2] or {}, names)
        schemas = {name: (config.get("version"), config.get("thumbprint"))
                   for name, config in zip(names, configs)}
    return {"schemas": schemas, "texts": texts["texts"], "shapes": shapes.get("shapes"),
            "cluster_id": health.get("cluster_id")}


def cmd_alike(seconds):
    """Nothing in the product compares two nodes that are in sync, so what an event failed to
    pass on stays different, and only a comparison from outside finds it.

    An index some nodes do not hold is no difference: a node takes one with its first share of it,
    or the first lookup. One named gone* every node held, and its drop is made on all or on none.

    What fails is a look begun after `seconds`. With thousands of schemas to read, one look takes
    longer than that, and begins with a listing from before the last changes were through."""
    started = time.time()
    while True:
        begun = time.time() - started
        whole, ring = ring_view()
        nodes = {node: held_by(node) for node in NODES}
        unlike = [] if whole else ["the ring: " + "; ".join(ring)]
        unlike += [f"{node} did not answer" for node, held in nodes.items() if held is None]
        held = {node: view for node, view in nodes.items() if view is not None}
        for what in ("texts", "shapes"):
            if len({json.dumps(view[what], sort_keys=True) for view in held.values()}) > 1:
                unlike.append(f"the edited {what}")
        ids = {node: view["cluster_id"] for node, view in held.items()}
        if len(set(ids.values())) > 1 or None in ids.values():
            unlike.append(f"the cluster's ID: {ids}")
        names = sorted({name for view in held.values() for name in view["schemas"]})
        for name in names:
            schemas = {view["schemas"][name] for view in held.values() if name in view["schemas"]}
            holders = [node for node, view in held.items() if name in view["schemas"]]
            if name.startswith("gone") and len(holders) < len(NODES):
                unlike.append(f"'{name}' is dropped, and still held by {', '.join(holders)}")
            elif len(schemas) > 1:
                unlike.append(f"the schema of '{name}': {sorted(map(str, schemas))}")
        took = time.time() - started
        if not unlike:
            print(f"the ring, the cluster's ID, {len(names)} schemas and the edits are the same on every node "
                  f"({took:.1f}s)")
            return 0
        if begun >= seconds:
            for line in unlike[:10]:
                print(f"  {line}")
            print(f"{len(unlike)} differences {begun:.0f}s after the changes")
            return 1
        time.sleep(0.5)


def cmd_owner(tenant, index):
    """An index's owner across the cluster (R7): set through one node, reported by every node at
    the one schema version the change was stored at."""
    ok = True
    status, _, _ = call("PUT", f"{NODES[0]}/api/{index}/document", {"id": "1", "doc": {"t": "x"}})
    if status not in (200, 201):
        print(f"writing '{index}' through {NODES[0]}: {status}   <-- expected 200")
        return 1

    def reported(step, want):
        nonlocal ok
        versions = set()
        for node in NODES:
            _, _, listing = call("GET", f"{node}/_indexes")
            entry = next((i for i in (listing or {}).get("indexes", []) if i.get("name") == index), {})
            _, _, config = call("GET", f"{node}/api/{index}/_config")
            versions.add((config or {}).get("version"))
            good = entry.get("tenant") == want
            ok &= good
            print(f"  {step}: {node} reports owner {entry.get('tenant')}" +
                  ("" if good else f"   <-- expected {want}"))
        if len(versions) != 1:
            print(f"  {step}: the nodes hold different versions: {sorted(map(str, versions))}")
            ok = False

    reported("written", None)
    for step, node, method, want in (("adopted", NODES[1 % len(NODES)], "PUT", tenant),
                                     ("released", NODES[-1], "DELETE", None)):
        status, _, body = call(method, f"{node}/_tenants/{tenant}/indexes/{index}")
        stored = body.get("nodes") if isinstance(body, dict) else None
        if status != 200 or stored != len(NODES):
            print(f"  {step} through {node}: {status}, stored on {stored} nodes   <-- expected 200 on all")
            ok = False
        reported(step, want)
    print("every node reports the owner it was given" if ok else "a node disagrees about the owner")
    return 0 if ok else 1


def main():
    if not NODES:
        sys.exit("CLUSTER_NODES is not set")
    cmd, args = sys.argv[1], sys.argv[2:]
    if cmd == "converge":
        return cmd_converge(int(args[0]))
    if cmd == "nodes":
        return cmd_nodes(int(args[0]))
    if cmd == "storm":
        return cmd_storm(*(int(a) for a in args[:3]))
    if cmd == "probe":
        return cmd_probe(int(args[0]))
    if cmd == "seed":
        return cmd_seed(args[0], int(args[1]))
    if cmd == "count":
        return cmd_count(args[0], int(args[1]))
    if cmd == "stats":
        return cmd_stats()
    if cmd == "pings-clean":
        return cmd_pings_clean()
    if cmd == "warm":
        return cmd_warm(args[0])
    if cmd == "mints":
        return cmd_mints(int(args[0]), int(args[1]))
    if cmd == "bulks":
        return cmd_bulks(int(args[0]), int(args[1]), args[2])
    if cmd == "writes":
        return cmd_writes(int(args[0]), int(args[1]), args[2])
    if cmd == "searches":
        return cmd_searches(int(args[0]), int(args[1]), args[2])
    if cmd == "bulkmints":
        return cmd_bulkmints(int(args[0]), int(args[1]))
    if cmd == "samemint":
        return cmd_samemint(int(args[0]), int(args[1]))
    if cmd == "metrics":
        return cmd_metrics(args[0], int(args[1]))
    if cmd == "rewrite":
        return cmd_rewrite(args[0], int(args[1]))
    if cmd == "missing":
        return cmd_missing()
    if cmd == "fault":
        return cmd_fault(int(args[0]), int(args[1]), int(args[2]), args[3])
    if cmd == "arrays":
        return cmd_arrays(args[0], int(args[1]), int(args[2]))
    if cmd == "ghosts":
        return cmd_ghosts(args[0])
    if cmd == "merges":
        return cmd_merges(args[0], int(args[1]))
    if cmd == "declare":
        return cmd_declare(args[0])
    if cmd == "missed":
        return cmd_missed(args[0])
    if cmd == "hangups":
        return cmd_hangups(int(args[0]))
    if cmd == "alike":
        return cmd_alike(int(args[0]))
    if cmd == "owner":
        return cmd_owner(args[0], args[1])
    sys.exit(f"unknown subcommand: {cmd}")


if __name__ == "__main__":
    sys.exit(main())
