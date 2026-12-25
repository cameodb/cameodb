#!/usr/bin/env bash
# Cluster validation: three nodes in Docker, and the properties only a real cluster has.
#
#   peer down   two of three nodes, the third never started, hold each other's shards within
#               seconds: a node that is down does not hold the exchange up (OB26)
#   newcomer    node1 and node2 configured and holding documents, node3 started empty is
#               refused: it stops with the reason, started again too, and the two keep their
#               ring and every document (V1, AA17)
#   formation   nodes started together find each other and agree on one ring, one of them held
#               up for seconds in the middle of it too (AA16, AA17); a node started before its
#               seeds joins once they are up
#   storm       new-index writes and index deletes on every node at once leave every node
#               answering — the load that once deadlocked orchestrator and coordinator mailboxes
#               across nodes (OB19)
#   cross-node  requests through every node at once, as behind a load balancer: new indexes
#               minted on every node by single and by bulk writes, one index minted by every
#               node at the same moment (exactly one mints, the rest adopt), and bulk writes
#               whose shares cross between every pair of nodes; no request fails or stalls, and every node answers afterwards;
#               an index none holds is a 404 through every node, one just written is found;
#               a hit's arrays are capped through every node, wherever the document lives
#               an index's owner, adopted through one node and released through another, is
#               reported by every node at one schema version (R7);
#               a change whose client hangs up is made on every node all the same (AA18)
#   restart     two of three nodes restarted together rejoin, converge and serve, and no
#               committed document is lost; min and max over documents on every node are
#               merged through every node (K2)
#   frozen peer node3 paused: node1 keeps answering, and after it resumes the ring converges,
#               every node serves, no document is lost, and node3 has what it was not told
#   moved disks node3's data directory started under another hostname comes back as node3:
#               its identity, shards and documents, three nodes counted, found again by a
#               member restarted after the move (V13)
#   alike       at the end, after all of it, every node holds the same ring, schemas and edits:
#               nothing in the product compares nodes on a clock, so this does (AA18)
#   logs        no panic; plus the connection and peer-loss counts the cluster work moves
#
# Checks are PASS/FAIL. Lines starting METRIC are measurements, not verdicts: latency and
# timeouts under the storm, time to converge, and connection churn. Compare them across builds.
#
# Not part of the default `all.sh` run — it needs Docker and takes several minutes:
#   scripts/validate/all.sh cluster
#   CLUSTER_IMAGE=cameodb:pre scripts/validate/cluster.sh     # an image already built

set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$SCRIPT_DIR/lib.sh"

ROOT="$(repo_root)"
PROBE="$SCRIPT_DIR/cluster_probe.py"
PORT_BASE="${CLUSTER_PORT_BASE:-19481}"
PORTS=("$PORT_BASE" "$((PORT_BASE + 1))" "$((PORT_BASE + 2))")
FORM_SECS="${CLUSTER_FORM_SECS:-60}"
FORM_ROUNDS="${CLUSTER_FORM_ROUNDS:-3}"
LATE_SEED_SECS=10
PEER_DOWN_SECS="${CLUSTER_PEER_DOWN_SECS:-8}"
# Where in the start of three nodes node3 is held up, in seconds after they are started: around
# the moment they meet and trade maps, some 0.15 s in.
FORM_FREEZE_AT="${CLUSTER_FORM_FREEZE_AT:-0.12 0.15 0.18}"
FORM_FREEZE_SECS=7
STORM_SECS="${CLUSTER_STORM_SECS:-60}"
STORM_WRITERS="${CLUSTER_STORM_WRITERS:-2}"
STORM_DELETERS="${CLUSTER_STORM_DELETERS:-1}"
IDLE_SECS="${CLUSTER_IDLE_SECS:-60}"
ROUNDS="${CLUSTER_RESTART_ROUNDS:-3}"
FREEZE_SECS="${CLUSTER_FREEZE_SECS:-60}"
CROSS_SECS="${CLUSTER_CROSS_SECS:-20}"
CROSS_WRITERS="${CLUSTER_CROSS_WRITERS:-2}"
SAMEMINT_ROUNDS="${CLUSTER_SAMEMINT_ROUNDS:-20}"
SURVIVORS=30
PROJECT="cameodb-validate"
WORK=""

export CLUSTER_NODES="http://127.0.0.1:${PORTS[0]},http://127.0.0.1:${PORTS[1]},http://127.0.0.1:${PORTS[2]}"

for tool in docker python3 curl; do
    if ! command -v "$tool" > /dev/null 2>&1; then
        skip "$tool not available; the cluster suite needs docker, python3 and curl"
        summary
        exit $?
    fi
done

# run_bounded <seconds> <command...> — a Docker call that never returns would otherwise hang
# the suite with no verdict. This has happened: a wedged VM left `docker restart` blocked for
# minutes while every node was unreachable.
run_bounded() {
    local secs="$1"; shift
    "$@" &
    local pid=$!
    # Its output goes nowhere: a watchdog holding this function's stdout open would keep every
    # `$(...)` capture and pipe of it waiting for the full timeout.
    ( sleep "$secs"; kill "$pid" 2> /dev/null ) > /dev/null 2>&1 &
    local watchdog=$!
    wait "$pid"
    local rc=$?
    kill "$watchdog" 2> /dev/null
    wait "$watchdog" 2> /dev/null
    return "$rc"
}

compose() { run_bounded 120 docker compose -p "$PROJECT" -f "$WORK/compose.yml" "$@"; }

probe() { python3 "$PROBE" "$@" | tee "$WORK/last-probe.out"; }
# The index prefix a `samemint` probe printed on its last line.
probe_last_prefix() { sed -n 's/.*index prefix \([a-z0-9]*\)$/\1/p' "$WORK/last-probe.out" | tail -1; }

# check_cmd <description> <command...> — PASS or FAIL on the exit code, with the command's
# last line as the evidence, and every line it printed shown above the verdict.
check_cmd() {
    local desc="$1"; shift
    local out rc
    out="$("$@" 2>&1)"
    rc=$?
    printf '%s\n' "$out" | sed '$d' | sed '/^$/d'
    if [ "$rc" -eq 0 ]; then
        pass "$desc: $(printf '%s\n' "$out" | tail -1 | sed 's/^ *//')"
    else
        fail "$desc" "$(printf '%s\n' "$out" | tail -1 | sed 's/^ *//')"
    fi
    return "$rc"
}

collect_logs() {
    local tag="$1" n
    mkdir -p "$WORK/logs"
    for n in 1 2 3 3b; do
        run_bounded 10 docker inspect "$PROJECT-node$n" > /dev/null 2>&1 || continue
        run_bounded 30 docker logs "$PROJECT-node$n" 2>&1 \
            | sed $'s/\x1b\\[[0-9;]*m//g' > "$WORK/logs/$tag-node$n.log"
    done
}

cleanup() {
    [ -n "$WORK" ] && [ -f "$WORK/compose.yml" ] && compose down -t 5 > /dev/null 2>&1
    if [ -n "${CLUSTER_KEEP:-}" ] && [ -n "$WORK" ]; then
        printf '\nKept for inspection (CLUSTER_KEEP): %s\n' "$WORK" >&2
        return
    fi
    discard_work "$WORK"
}
trap cleanup EXIT

# A Mac that sleeps mid-run suspends the probes and the VM together, and the run then measures
# the sleep. Hold the machine awake for as long as this script lives.
if command -v caffeinate > /dev/null 2>&1; then
    caffeinate -i -s -w $$ &
fi

for p in "${PORTS[@]}"; do require_free_port "$p"; done
WORK="$(mktemp -d)"
# A throwaway key per run; the "internal" profile refuses a clustered node without one.
PSK="$(python3 -c 'import secrets; print(secrets.token_hex(32))')"
# The image's own config, with a tenant the owner checks give indexes to (R7). Read-only and
# written once, so no bind mount goes stale under it.
# Its per-caller rates are lifted: the storms below come from this one address, and measure the
# cluster under load, not the meter a caller is held to (R12; tests/rate_limits.rs covers that).
sed -E 's/^(tool_calls_per_minute|write_documents_per_minute) = [0-9]+/\1 = 0/' \
    "$ROOT/docker/cameodb-docker.toml" > "$WORK/cameodb.toml"
grep -qE '^tool_calls_per_minute = 0' "$WORK/cameodb.toml" \
    && grep -qE '^write_documents_per_minute = 0' "$WORK/cameodb.toml" \
    || { echo "cluster.sh: could not lift the image config's rates" >&2; exit 1; }
printf '\n[security.tenants.publisher]\nallowed_indexes = ["owned-*"]\n' >> "$WORK/cameodb.toml"
chmod 644 "$WORK/cameodb.toml"

section "image"
IMAGE="${CLUSTER_IMAGE:-}"
if [ -z "$IMAGE" ]; then
    IMAGE="cameodb:validate"
    # The same CA handling as scripts/build/docker-push.sh: behind a TLS-inspecting proxy the
    # build's `cargo fetch` fails on every crates.io request without it.
    ca="${CAMEODB_CA_CERT:-/usr/local/share/ca-certificates/corporate-ca.crt}"
    # shellcheck source=../toolchain.sh
    source "$ROOT/scripts/toolchain.sh"
    build_args=(--build-arg "RUST_VERSION=$(rust_version)")
    [ -s "$ca" ] && build_args+=(--secret "id=corporate-ca,src=$ca" --build-arg "CORPORATE_CA_ID=$ca")
    printf '  building %s from %s (log: %s)\n' "$IMAGE" "$ROOT/Dockerfile" "$WORK/build.log"
    if ! run_bounded 1800 docker build ${build_args[@]+"${build_args[@]}"} -t "$IMAGE" -f "$ROOT/Dockerfile" "$ROOT" \
        > "$WORK/build.log" 2>&1; then
        fail "image builds" "$(tail -3 "$WORK/build.log" | tr '\n' ' ')"
        summary
        exit 1
    fi
fi
version="$(run_bounded 60 docker run --rm "$IMAGE" --version 2>&1 | tail -1)"
case "$version" in
    *+fault-injection*) fail "image is a clean build" "$IMAGE reports $version"; summary; exit 1 ;;
    cameodb*) pass "image $IMAGE runs ($version)" ;;
    *) fail "image $IMAGE runs" "--version printed: $version"; summary; exit 1 ;;
esac

# One compose file per run, written here rather than shipped: the ports, image and data paths
# are all per-run, and a fresh data directory per start sidesteps a Docker Desktop / OrbStack
# bind mount that goes stale when a path is deleted and recreated under it.
write_compose() {
    local data="$1" n
    CURRENT_DATA="$data"
    mkdir -p "$data/node1" "$data/node2" "$data/node3"
    local members="${CLUSTER_MEMBERS:-node1:9580,node2:9580,node3:9580}"
    chmod -R 777 "$data"
    {
        echo "services:"
        for n in 1 2 3; do
            cat <<EOF
  node$n:
    image: $IMAGE
    container_name: $PROJECT-node$n
    user: "65532:65532"
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    environment:
      - RUST_LOG=info
      - CAMEODB_NODE_LABEL=validate-node-$n
      - CAMEODB_CLUSTER_NAME=cameodb-validate
      - CAMEODB_CLUSTER_ENABLED=true
      - CAMEODB_HTTP_BIND_ADDRESS=node$n
      - CAMEODB_HTTP_PORT=9480
      - CAMEODB_CLUSTER_BIND_ADDRESS=node$n
      - CAMEODB_CLUSTER_PORT=9580
      - CAMEODB_SEED_NODES=node1:9580,node2:9580
      - CAMEODB_CLUSTER_NODES=$members
      - CAMEODB_CLUSTER_PSK=$PSK
$(for kv in ${CLUSTER_NODE_ENV:-}; do printf '      - %s\n' "$kv"; done)
    ports:
      - "127.0.0.1:${PORTS[$((n - 1))]}:9480"
    volumes:
      - $data/node$n:/data/cameodb
      - $WORK/cameodb.toml:/etc/cameodb/cameodb.toml:ro
    networks: [validate]
EOF
        done
        echo "networks:"
        echo "  validate:"
        echo "    driver: bridge"
    } > "$WORK/compose.yml"
}

wait_nodes() {
    local p
    for p in "$@"; do
        wait_for_http "http://127.0.0.1:$p/_cluster/health" 60 || return 1
    done
}

section "a peer down from the start (node3 never started)"
# Two of three configured nodes, fresh. They trade shard maps the moment they connect, a node
# down or not. Until 0.3.10 they waited for every configured node first and learned each other's
# shards only from the 10 s pull, 12.7 and 14.8 s in (OB26). The bound is under the first pull,
# which fires 10–15 s after start, so only the exchange on connecting can meet it.
write_compose "$WORK/data-peer-down"
compose up -d node1 node2 > /dev/null 2>&1
wait_nodes "${PORTS[0]}" "${PORTS[1]}"
if ! CLUSTER_NODES="http://127.0.0.1:${PORTS[0]},http://127.0.0.1:${PORTS[1]}" \
    check_cmd "node1 and node2 hold each other's shards with node3 down, before any pull" \
    probe converge "$PEER_DOWN_SECS"; then
    collect_logs peer-down
fi
compose down -t 5 > /dev/null 2>&1

section "a newcomer while the cluster holds data (node3 started empty after writes)"
# node1 and node2 are the configured members; node3, not in their list, is started empty once
# they hold documents. It brings shards they never knew. Taken in, their tokens would own key
# ranges whose documents stay where they are: a later write of an existing id lands on node3
# and the old copy stays behind (V1). The members leave node3's shards out and tell it; node3,
# holding no documents, stops with the reason, and the two members answer as before. On a
# build without the refusal this phase reproduces V1: node3 joins and the ring takes it in.
TWO="http://127.0.0.1:${PORTS[0]},http://127.0.0.1:${PORTS[1]}"
CLUSTER_MEMBERS="node1:9580,node2:9580" write_compose "$WORK/data-newcomer"
compose up -d node1 node2 > /dev/null 2>&1
wait_nodes "${PORTS[0]}" "${PORTS[1]}"
CLUSTER_NODES="$TWO" check_cmd "the two configured members form" probe converge "$FORM_SECS"
CLUSTER_NODES="$TWO" check_cmd "documents written to the two-node cluster" \
    probe seed newcomer "$SURVIVORS"
compose up -d node3 > /dev/null 2>&1
# Started again on the directory it now has, as a service that restarts a failed node does, it is
# refused again: told once per member, it used to join on its second start.
for start in 1 2; do
    [ "$start" -eq 1 ] || run_bounded 30 docker start "$PROJECT-node3" > /dev/null 2>&1
    stopped=""
    for _ in $(seq 1 30); do
        state="$(run_bounded 10 docker inspect -f '{{.State.Running}} {{.State.ExitCode}}' "$PROJECT-node3" 2>/dev/null)"
        if [ "${state%% *}" = "false" ]; then stopped="$state"; break; fi
        sleep 1
    done
    refusals="$(run_bounded 10 docker logs "$PROJECT-node3" 2>&1 | grep -c "refused by the cluster")"
    if [ -n "$stopped" ] && [ "${stopped##* }" != "0" ] && [ "$refusals" -ge "$start" ]; then
        pass "node3 stopped with the refusal, start $start (exit ${stopped##* })"
    else
        fail "node3 stopped with the refusal, start $start" "state '${stopped:-running}' after 30s"
        collect_logs newcomer
    fi
done
CLUSTER_NODES="$TWO" check_cmd "the members' ring is their own shards alone" probe converge 10
CLUSTER_NODES="$TWO" check_cmd "every document still found through both members" \
    probe count newcomer "$SURVIVORS"
# The damage V1 is about: a write of an existing id that the ring now places on node3 lands
# there, and the old version stays where it was, still found by what it used to say.
CLUSTER_NODES="$TWO" check_cmd "every document rewritten: the new version found, never the old" \
    probe rewrite newcomer "$SURVIVORS"
compose down -t 5 > /dev/null 2>&1

section "formation ($FORM_ROUNDS rounds, all three nodes started together)"
# Several rounds, because what goes wrong here is a race: on a fresh start the nodes exchange
# shard maps in one burst of a few tens of milliseconds, and a node that misses one peer's map
# in that burst has been seen to keep a partial ring for good. One round passing proves little.
formed=0
for r in $(seq 1 "$FORM_ROUNDS"); do
    [ "$r" -gt 1 ] && compose down -t 5 > /dev/null 2>&1
    write_compose "$WORK/data-together-$r"
    compose up -d > /dev/null 2>&1
    wait_nodes "${PORTS[@]}" || fail "round $r: all three nodes start" "a node never answered /_cluster/health"
    if check_cmd "round $r: every node sees every node and the same ring" probe converge "$FORM_SECS"; then
        formed=1
    else
        formed=0
        collect_logs "formation-$r"
    fi
done

section "formation with node3 held up for ${FORM_FREEZE_SECS}s"
# An exchange whose peer stalls in the middle of it used to be given up, and the ring stayed
# partial until a timer asked again: every write to a new index then answered 503. The bound is
# far under what any such timer had.
for at in $FORM_FREEZE_AT; do
    compose down -t 5 > /dev/null 2>&1
    write_compose "$WORK/data-held-up-$at"
    compose create > /dev/null 2>&1
    run_bounded 60 docker start "$PROJECT-node1" "$PROJECT-node2" "$PROJECT-node3" > /dev/null &
    starting=$!
    sleep "$at"
    run_bounded 60 docker pause "$PROJECT-node3" > /dev/null 2>&1 && held=1 || held=0
    wait "$starting"
    sleep "$FORM_FREEZE_SECS"
    [ "$held" -eq 1 ] && run_bounded 60 docker unpause "$PROJECT-node3" > /dev/null 2>&1
    wait_nodes "${PORTS[@]}" || fail "held up at ${at}s: all three nodes start" "a node never answered /_cluster/health"
    check_cmd "held up at ${at}s (paused: $held): every node has the whole ring once it is back" \
        probe converge 5 || collect_logs "held-up-$at"
done

section "late seeds (node3 started ${LATE_SEED_SECS}s before the seeds)"
# Every dial node3 makes at startup is refused. Nothing dials a node that is not a seed, so it
# joins only if it keeps redialing the seeds itself. Deterministic, unlike the rounds above.
compose down -t 5 > /dev/null 2>&1
write_compose "$WORK/data-late-seeds"
compose up -d node3 > /dev/null 2>&1
wait_nodes "${PORTS[2]}"
sleep "$LATE_SEED_SECS"
compose up -d node1 node2 > /dev/null 2>&1
wait_nodes "${PORTS[0]}" "${PORTS[1]}"
if check_cmd "node3 started first joins once the seeds are up" probe converge "$FORM_SECS"; then
    formed=1
else
    formed=0
    collect_logs late-seeds
fi

if [ "$formed" -eq 0 ]; then
    # The rest of the suite still has something to say about a cluster that formed. Start one
    # the way the shipped compose file does — seeds first — and carry on, so one failure here
    # does not hide the others.
    compose down -t 5 > /dev/null 2>&1
    write_compose "$WORK/data-staggered"
    compose up -d node1 > /dev/null 2>&1; wait_nodes "${PORTS[0]}"
    compose up -d node2 > /dev/null 2>&1; wait_nodes "${PORTS[1]}"
    compose up -d node3 > /dev/null 2>&1; wait_nodes "${PORTS[2]}"
    if ! check_cmd "started seeds first, every node sees every node and the same ring" \
        probe converge "$FORM_SECS"; then
        collect_logs formation-staggered
        summary
        exit 1
    fi
fi

section "storm (${STORM_SECS}s: $STORM_WRITERS new-index writers and $STORM_DELETERS create+delete loop per node)"
probe storm "$STORM_SECS" "$STORM_WRITERS" "$STORM_DELETERS"
check_cmd "every node writes and deletes right after the storm" probe probe 30
sleep "$IDLE_SECS"
check_cmd "every node writes and deletes after ${IDLE_SECS}s idle" probe probe 30
check_cmd "the ring is still converged after the storm" probe converge 10
check_cmd "no node was declared lost for answering pings late under the storm" probe pings-clean

section "cross-node (${CROSS_SECS}s each, $CROSS_WRITERS writers per node, every node at once)"
# The storm mints every index on one node (its writes all carry id "a"), and the frozen-peer
# phase writes through node1 alone, so neither makes two nodes wait on each other. These do.
check_cmd "new indexes minted on every node at once: none refused or stalled" \
    probe mints "$CROSS_SECS" "$CROSS_WRITERS"
check_cmd "bulk index written through one node" probe seed crossbulk 3
check_cmd "bulk index answers fast through every node" probe warm crossbulk
check_cmd "bulk writes through every node at once: none refused or stalled" \
    probe bulks "$CROSS_SECS" "$CROSS_WRITERS" crossbulk
check_cmd "searches through every node at once: none refused or stalled" \
    probe searches "$CROSS_SECS" "$CROSS_WRITERS" crossbulk
check_cmd "single writes through every node at once: none refused or stalled" \
    probe writes "$CROSS_SECS" "$CROSS_WRITERS" crossbulk
check_cmd "new indexes minted by bulk writes through every node at once: none refused or stalled" \
    probe bulkmints "$CROSS_SECS" "$CROSS_WRITERS"
# Several nodes minting the *same* index at once: one of them must mint, the rest adopt its
# schema. The writes all succeeding is half of it; the other half is in the logs, where a node
# that minted says so — two for one index would be two schemas, built once and never merged.
if check_cmd "one new index written through every node at the same moment ($SAMEMINT_ROUNDS rounds): none refused or stalled" \
    probe samemint "$SAMEMINT_ROUNDS" "$CROSS_WRITERS"; then :; fi
samemint_prefix="$(probe_last_prefix)"
if [ -n "$samemint_prefix" ]; then
    minted="$(for n in 1 2 3; do
        run_bounded 30 docker logs "$PROJECT-node$n" 2>&1 | sed $'s/\x1b\\[[0-9;]*m//g' \
            | grep -o "Minting the index's schema from this batch index=${samemint_prefix}[0-9]*x" | sort -u
    done | sort | uniq -c)"
    indexes="$(printf '%s\n' "$minted" | grep -c . || true)"
    twice="$(printf '%s\n' "$minted" | awk '$1 > 1' | grep -c . || true)"
    if [ "$indexes" -eq "$SAMEMINT_ROUNDS" ] && [ "$twice" -eq 0 ]; then
        pass "each of those indexes was minted by exactly one node: $indexes of $SAMEMINT_ROUNDS"
    else
        fail "each of those indexes was minted by exactly one node" \
            "$indexes of $SAMEMINT_ROUNDS minted, $twice by more than one node"
    fi
fi
check_cmd "a missing index is a 404 through every node, a new one is found through every node" \
    probe missing
# One document's array of 300k addresses is megabytes; capped on the shard that holds it, it
# never crosses to the node answering the caller whole.
check_cmd "each hit's arrays are capped through every node, wherever the document lives" \
    probe arrays crossarrays 6 300000
check_cmd "ghost fields declared through one node are held and fed alike through every node" \
    probe ghosts crossghosts
# The searches 0.3.11 merges across nodes: values summed and cut once, grep verified on every
# node holding a share, a json path sorted kind by kind, a term regex run everywhere.
check_cmd "values, grep, a json path sort and a term regex merged across the nodes, through every node" \
    probe merges crossmerges 40
check_cmd "an index's owner, adopted through one node and released through another, is reported by every node" \
    probe owner publisher owned-cross
check_cmd "clients hang up in the middle of changes to every node" probe hangups 30
check_cmd "each of those changes was made on every node or on none" probe alike 10
check_cmd "every node writes and deletes right after the cross-node load" probe probe 30
check_cmd "the ring is still converged after the cross-node load" probe converge 10

section "restart (node2 and node3 together, $ROUNDS rounds)"
check_cmd "seed documents written" probe seed survivor "$SURVIVORS"
# Past the idle commit (3s by default), so every one of them is durable before a restart.
sleep 6
check_cmd "seed documents visible from every node" probe count survivor "$SURVIVORS"
check_cmd "min and max merged across the nodes, through every node" probe metrics survivor "$SURVIVORS"
for r in $(seq 1 "$ROUNDS"); do
    if ! run_bounded 120 docker restart -t 5 "$PROJECT-node2" "$PROJECT-node3" > /dev/null; then
        fail "round $r: docker restart returned" "docker did not restart the nodes"
        continue
    fi
    wait_nodes "${PORTS[1]}" "${PORTS[2]}" || fail "round $r: restarted nodes answer" "no /_cluster/health"
    t0=$(date +%s)
    if check_cmd "round $r: rejoined and converged" probe converge "$FORM_SECS"; then
        printf 'METRIC restart round %s converged %ss after HTTP answered\n' "$r" "$(( $(date +%s) - t0 ))"
    fi
    check_cmd "round $r: every node writes and deletes" probe probe 30
done
check_cmd "no committed document lost across $ROUNDS restarts" probe count survivor "$SURVIVORS"

section "frozen peer (node3 paused ${FREEZE_SECS}s)"
# A process that stops without closing its connections — hung, swapped out, paused — is the
# failure a node cannot see from a closed socket. The kernel keeps its TCP up, so what the
# others notice, and how long each request waits on it, is up to the cluster layer.
check_cmd "writes to a fresh index before the freeze" probe seed frozen 3
# Settle first: a node back from the restart rounds canvasses its peers for this index's
# schema on its first write, and a freeze landing inside that canvass measures the timing.
check_cmd "the fresh index answers fast through every node before the freeze" probe warm frozen
check_cmd "an index to be dropped during the freeze" probe seed gone-frozen 6
fault_from=5
fault_to=$((fault_from + FREEZE_SECS))
probe fault $((fault_to + 20)) "$fault_from" "$fault_to" frozen > "$WORK/fault.txt" 2>&1 &
fault_pid=$!
sleep "$fault_from"
run_bounded 60 docker pause "$PROJECT-node3" > /dev/null || fail "docker paused node3" "docker pause failed"
# Late enough for node3 to be known lost. A build that does not notice it answers after the thaw.
before_miss=$((FREEZE_SECS * 4 / 5))
sleep "$before_miss"
probe missed gone-frozen > "$WORK/missed.txt" 2>&1 &
missed_pid=$!
sleep "$((FREEZE_SECS - before_miss))"
run_bounded 60 docker unpause "$PROJECT-node3" > /dev/null || fail "docker resumed node3" "docker unpause failed"
wait "$fault_pid"
wait "$missed_pid" && pass "a drop and an edit made without node3: $(tail -1 "$WORK/missed.txt")" \
    || fail "a drop and an edit made without node3" "$(tail -1 "$WORK/missed.txt")"
grep '^METRIC' "$WORK/fault.txt"
while IFS= read -r line; do
    case "$line" in
        "RESULT PASS "*) pass "${line#RESULT PASS }" ;;
        "RESULT FAIL "*) fail "${line#RESULT FAIL }" ;;
    esac
done < <(grep '^RESULT' "$WORK/fault.txt")
grep -q '^RESULT' "$WORK/fault.txt" || fail "the fault probe reported" "$(tail -3 "$WORK/fault.txt" | tr '\n' ' ')"
check_cmd "node3 resumed: every node sees every node and the same ring" probe converge "$FORM_SECS"
check_cmd "node3 resumed: it has the drop and the edit it was not told of" probe alike 10
check_cmd "node3 resumed: every node writes and deletes" probe probe 30
check_cmd "no committed document lost across the freeze" probe count survivor "$SURVIVORS"

section "moved disks (node3's data directory started on another host)"
# A machine fails and its disks go into another, with another address: the recovery a
# partitioned cluster relies on when its HA is in the hardware (V13). node3 is stopped and its
# data directory started as node3b — another hostname, so another address — while every other
# node's configuration still names node3. It must come back as itself: the same identity and
# shards, every committed document found, writes and deletes through every node, three nodes
# counted rather than four, and a member restarted afterwards finds it at its new address.
node_id_on() {
    curl -s --max-time 5 "http://127.0.0.1:$1/_cluster/health" \
        | python3 -c 'import json, sys; print(json.load(sys.stdin).get("node_id", ""))' 2>/dev/null
}
before_id="$(node_id_on "${PORTS[2]}")"
compose stop -t 10 node3 > /dev/null 2>&1
cat >> "$WORK/compose.yml" <<YAML
  node3b:
    image: $IMAGE
    container_name: $PROJECT-node3b
    hostname: node3b
    user: "65532:65532"
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    environment:
      - RUST_LOG=info
      - CAMEODB_NODE_LABEL=validate-node-3
      - CAMEODB_CLUSTER_NAME=cameodb-validate
      - CAMEODB_CLUSTER_ENABLED=true
      - CAMEODB_HTTP_BIND_ADDRESS=node3b
      - CAMEODB_HTTP_PORT=9480
      - CAMEODB_CLUSTER_BIND_ADDRESS=node3b
      - CAMEODB_CLUSTER_PORT=9580
      - CAMEODB_SEED_NODES=node1:9580,node2:9580
      - CAMEODB_CLUSTER_NODES=node1:9580,node2:9580,node3:9580
      - CAMEODB_CLUSTER_PSK=$PSK
    ports:
      - "127.0.0.1:${PORTS[2]}:9480"
    volumes:
      - $CURRENT_DATA/node3:/data/cameodb
    networks: [validate]
YAML
# The networks block was written last; move it back to the end so the file stays valid.
python3 - "$WORK/compose.yml" <<'PY'
import sys
path = sys.argv[1]
text = open(path).read()
block = "networks:\n  validate:\n    driver: bridge\n"
open(path, "w").write(text.replace(block, "", 1).rstrip("\n") + "\n" + block)
PY
compose up -d node3b > /dev/null 2>&1
if ! wait_nodes "${PORTS[2]}"; then
    fail "node3b starts on node3's data directory" "it never answered /_cluster/health"
    collect_logs moved
fi
after_id="$(node_id_on "${PORTS[2]}")"
check_eq "node3b is node3: the same node id" "$before_id" "$after_id"
check_cmd "moved: every node sees every node and the same ring" probe converge "$FORM_SECS"
check_cmd "moved: three nodes counted, not the old address as a fourth" probe nodes 3
check_cmd "moved: no committed document lost" probe count survivor "$SURVIVORS"
check_cmd "moved: every node writes and deletes" probe probe 30
compose restart -t 10 node1 > /dev/null 2>&1
wait_nodes "${PORTS[0]}"
check_cmd "moved, node1 restarted: it finds node3b at its new address" probe converge "$FORM_SECS"
check_cmd "moved, node1 restarted: no committed document lost" probe count survivor "$SURVIVORS"

section "alike"
check_cmd "after all of it, every node holds the same" probe alike 10

section "logs"
collect_logs final
panics=$(cat "$WORK"/logs/*.log | grep -c 'panicked' || true)
check_eq "no panic in any node log" 0 "$panics"
# Node1 is never restarted, so what it logged is an exact count against a known truth: two
# real peer departures per round.
n1="$WORK/logs/final-node1.log"
printf 'METRIC node1 peer-lost %s for %s real peer restarts and 1 freeze, connections closed %s\n' \
    "$(grep -c 'ClusterCoordinator: peer lost' "$n1")" "$((2 * ROUNDS))" \
    "$(grep -c 'Connection closed with' "$n1")"
# Two peers each, so anything past two connections per node is a duplicate dial.
for n in 1 2 3; do
    f="$WORK/logs/final-node$n.log"
    printf 'METRIC node%s connections established %s, ERROR %s, WARN %s\n' "$n" \
        "$(grep -c 'Connection established with' "$f")" \
        "$(grep -c ' ERROR ' "$f")" \
        "$(grep ' WARN ' "$f" | grep -vc 'posture:')"
done
probe stats
# The most frequent WARN/ERROR messages across all nodes, with ids, indexes and times folded so
# that repeats group. The counts above say how much; this says what.
printf '  most frequent WARN/ERROR lines, all nodes:\n'
grep -hE ' (WARN|ERROR) ' "$WORK"/logs/final-node*.log | grep -v 'posture:' \
    | sed -E 's/^[0-9T:.Z-]+ +//; s/actor\.handle_message\{[^}]*\}: //;
              s/[0-9a-f]{8}-[0-9a-f-]{27}/<uuid>/g; s/12D3KooW[A-Za-z0-9]+/<peer>/g;
              s/ConnectionId\([0-9]+\)/ConnectionId(<n>)/g; s/[a-z]+[0-9]+n[0-9]+x[0-9]+/<index>/g' \
    | cut -c1-160 | sort | uniq -c | sort -rn | head -8 | sed 's/^/    /'

summary
