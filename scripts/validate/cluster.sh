#!/usr/bin/env bash
# Cluster validation: nodes in Docker, and the properties only a real cluster has. Three of them;
# CLUSTER_SIZE says how many, two or more. The text below is for three: with another size node3
# stands for the last node, and what two nodes cannot show is skipped.
#
#   peer down   two of three nodes, the third never started, hold each other's shards within
#               seconds: a node that is down does not hold the exchange up (OB26)
#   newcomer    node1 and node2 configured and holding documents, node3 started empty is
#               refused: it stops with the reason, started again too, and the two keep their
#               ring and every document, and work on as if it had never been (V1, AA17, AA22)
#               and the same with one document in the cluster, on one member: the others, which
#               hold no index and so no ground to refuse, leave it out as well (AA23)
#   formation   nodes started together find each other and agree on one ring, one of them held
#               up for seconds in the middle of it too (AA16, AA17); a node started before its
#               seeds joins once they are up; and each time the cluster has one ID (AA27)
#   moved seeds every node but the last goes away and comes back at another address: the last,
#               alone meanwhile, looks their names up again and finds them (AA15), and learns
#               from them where a node that is no seed is now (AA25). Three times over, since who
#               is back first decides who has to find whom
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
#   alike       at the end, after all of it, every node holds the same ring, cluster ID, schemas and
#               edits: nothing in the product compares nodes on a clock, so this does (AA18)
#   logs        no panic; plus the connection and peer-loss counts the cluster work moves
#
# Checks are PASS/FAIL. Lines starting METRIC are measurements, not verdicts: latency and
# timeouts under the storm, time to converge, and connection churn. Compare them across builds.
#
# Not part of the default `all.sh` run — it needs Docker and takes several minutes:
#   scripts/validate/all.sh cluster
#   CLUSTER_IMAGE=cameodb:pre scripts/validate/cluster.sh     # an image already built
#   CLUSTER_SIZE=2 scripts/validate/cluster.sh                # two nodes, or four

set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$SCRIPT_DIR/lib.sh"

ROOT="$(repo_root)"
PROBE="$SCRIPT_DIR/cluster_probe.py"
PORT_BASE="${CLUSTER_PORT_BASE:-19481}"
SIZE="${CLUSTER_SIZE:-3}"
case "$SIZE" in
    [2-9]) ;;
    *) echo "cluster.sh: CLUSTER_SIZE is '$SIZE'; it takes 2 to 9 nodes" >&2; exit 2 ;;
esac
# The node that is taken away, held up, frozen and moved, and the others.
LAST="node$SIZE"
PORTS=()
OTHERS=()
for n in $(seq 1 "$SIZE"); do
    PORTS+=("$((PORT_BASE + n - 1))")
    [ "$n" -lt "$SIZE" ] && OTHERS+=("node$n")
done
LAST_PORT="${PORTS[$((SIZE - 1))]}"
OTHER_PORTS=("${PORTS[@]:0:$((SIZE - 1))}")
FORM_SECS="${CLUSTER_FORM_SECS:-60}"
FORM_ROUNDS="${CLUSTER_FORM_ROUNDS:-3}"
LATE_SEED_SECS=10
PEER_DOWN_SECS="${CLUSTER_PEER_DOWN_SECS:-8}"
# Where in the start of the nodes the last one is held up, in seconds after they are started: around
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
# Its own name for another size, so that two sizes can run beside each other, each with a
# CLUSTER_PORT_BASE of its own.
[ "$SIZE" -eq 3 ] || PROJECT="cameodb-validate-$SIZE"
WORK=""

# urls <port...> — the nodes a probe asks, as it takes them.
urls() { printf 'http://127.0.0.1:%s\n' "$@" | paste -sd, -; }
# members <node...> — a cluster_nodes list.
members() { printf '%s:9580\n' "$@" | paste -sd, -; }
CLUSTER_NODES="$(urls "${PORTS[@]}")"
export CLUSTER_NODES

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
    for n in $(seq 1 "$SIZE") "${SIZE}b"; do
        run_bounded 10 docker inspect "$PROJECT-node$n" > /dev/null 2>&1 || continue
        run_bounded 30 docker logs "$PROJECT-node$n" 2>&1 \
            | sed $'s/\x1b\\[[0-9;]*m//g' > "$WORK/logs/$tag-node$n.log"
    done
}

# Containers that hold an address in the moved-seeds phase; compose knows nothing of them.
holders=()
cleanup() {
    [ "${#holders[@]}" -eq 0 ] || run_bounded 60 docker rm -fv "${holders[@]}" > /dev/null 2>&1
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
    for n in $(seq 1 "$SIZE"); do mkdir -p "$data/node$n"; done
    local members="${CLUSTER_MEMBERS:-$(members "${OTHERS[@]}" "$LAST")}"
    chmod -R 777 "$data"
    {
        echo "services:"
        for n in $(seq 1 "$SIZE"); do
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

section "a peer down from the start ($LAST never started)"
# All but one of the configured nodes, fresh. They trade shard maps the moment they connect, a node
# down or not. Until 0.3.10 they waited for every configured node first and learned each other's
# shards only from a 10 s pull, 12.7 and 14.8 s in (OB26).
if [ "$SIZE" -gt 2 ]; then
    write_compose "$WORK/data-peer-down"
    compose up -d "${OTHERS[@]}" > /dev/null 2>&1
    wait_nodes "${OTHER_PORTS[@]}"
    if ! CLUSTER_NODES="$(urls "${OTHER_PORTS[@]}")" \
        check_cmd "the other nodes hold each other's shards with $LAST down" \
        probe converge "$PEER_DOWN_SECS"; then
        collect_logs peer-down
    fi
    compose down -t 5 > /dev/null 2>&1
else
    skip "with one of two nodes down there is nobody to exchange with"
fi

# refused_twice <log tag> — the last node, started, stops with the refusal. Started again on the
# directory it now has, as a service that restarts a failed node does, it is refused again: told
# once per member, it used to join on its second start.
refused_twice() {
    local tag="$1" start state stopped refusals
    compose up -d "$LAST" > /dev/null 2>&1
    for start in 1 2; do
        [ "$start" -eq 1 ] || run_bounded 30 docker start "$PROJECT-$LAST" > /dev/null 2>&1
        stopped=""
        for _ in $(seq 1 30); do
            state="$(run_bounded 10 docker inspect -f '{{.State.Running}} {{.State.ExitCode}}' "$PROJECT-$LAST" 2>/dev/null)"
            if [ "${state%% *}" = "false" ]; then stopped="$state"; break; fi
            sleep 1
        done
        refusals="$(run_bounded 10 docker logs "$PROJECT-$LAST" 2>&1 | grep -c "refused by the cluster")"
        if [ -n "$stopped" ] && [ "${stopped##* }" != "0" ] && [ "$refusals" -ge "$start" ]; then
            pass "$LAST stopped with the refusal, start $start (exit ${stopped##* })"
        else
            fail "$LAST stopped with the refusal, start $start" "state '${stopped:-running}' after 30s"
            collect_logs "$tag"
        fi
    done
}

section "a newcomer while the cluster holds data ($LAST started empty after writes)"
# The other nodes are the configured members; the last, not in their list, is started empty once
# they hold documents. It brings shards they never knew. Taken in, their tokens would own key
# ranges whose documents stay where they are: a later write of an existing id lands on it
# and the old copy stays behind (V1). The members leave its shards out and tell it; holding no
# documents, it stops with the reason, and the members answer as before. On a build without the
# refusal this phase reproduces V1: it joins and the ring takes it in.
MEMBERS="$(urls "${OTHER_PORTS[@]}")"
CLUSTER_MEMBERS="$(members "${OTHERS[@]}")" write_compose "$WORK/data-newcomer"
compose up -d "${OTHERS[@]}" > /dev/null 2>&1
wait_nodes "${OTHER_PORTS[@]}"
CLUSTER_NODES="$MEMBERS" check_cmd "the $((SIZE - 1)) configured member(s) form" probe converge "$FORM_SECS"
CLUSTER_NODES="$MEMBERS" check_cmd "documents written to the cluster without $LAST" \
    probe seed newcomer "$SURVIVORS"
refused_twice newcomer
CLUSTER_NODES="$MEMBERS" check_cmd "the members' ring is their own shards alone" probe converge 10
CLUSTER_NODES="$MEMBERS" check_cmd "every document still found through every member" \
    probe count newcomer "$SURVIVORS"
# The damage V1 is about: a write of an existing id that the ring now places on the newcomer lands
# there, and the old version stays where it was, still found by what it used to say.
CLUSTER_NODES="$MEMBERS" check_cmd "every document rewritten: the new version found, never the old" \
    probe rewrite newcomer "$SURVIVORS"
# A new index asks every member first. The refused node, gone, was asked as well, and no index was
# created again until every member was restarted (AA22).
CLUSTER_NODES="$MEMBERS" check_cmd "every member creates and deletes an index after it" probe probe 30
compose down -t 5 > /dev/null 2>&1

section "a newcomer while the cluster holds one document ($LAST started empty)"
# An index made by one write is on the member that stored the document alone. The others had no
# ground to refuse a node, and one that they took in where that member refused it stayed on their
# ring, red in the end and after a restart too. The one that refuses tells the others (AA23).
if [ "$SIZE" -gt 2 ]; then
    CLUSTER_MEMBERS="$(members "${OTHERS[@]}")" write_compose "$WORK/data-one-document"
    compose up -d "${OTHERS[@]}" > /dev/null 2>&1
    wait_nodes "${OTHER_PORTS[@]}"
    CLUSTER_NODES="$MEMBERS" check_cmd "the $((SIZE - 1)) configured members form" probe converge "$FORM_SECS"
    CLUSTER_NODES="$MEMBERS" check_cmd "one document written to the cluster without $LAST" probe seed single 1
    refused_twice one-document
    CLUSTER_NODES="$MEMBERS" check_cmd "every member's ring is the members' shards alone" probe converge 10 \
        || collect_logs one-document
    CLUSTER_NODES="$MEMBERS" check_cmd "the document still found through every member" probe count single 1
    CLUSTER_NODES="$MEMBERS" check_cmd "every member creates and deletes an index after it" probe probe 30
    compose down -t 5 > /dev/null 2>&1
else
    skip "one member beside the newcomer has nobody to disagree with"
fi

# has_its_id <when> <logs> — the cluster has one ID, and holds no index. Without one its members took
# themselves for new nodes, and stopped when a node of another cluster refused them (AA27).
has_its_id() {
    check_cmd "$1: one cluster ID on every node, with no index made" probe alike 5 || collect_logs "$2"
}

section "formation ($FORM_ROUNDS rounds, all $SIZE nodes started together)"
# Several rounds, because what goes wrong here is a race: on a fresh start the nodes exchange
# shard maps in one burst of a few tens of milliseconds, and a node that misses one peer's map
# in that burst has been seen to keep a partial ring for good. One round passing proves little.
formed=0
for r in $(seq 1 "$FORM_ROUNDS"); do
    [ "$r" -gt 1 ] && compose down -t 5 > /dev/null 2>&1
    write_compose "$WORK/data-together-$r"
    compose up -d > /dev/null 2>&1
    wait_nodes "${PORTS[@]}" || fail "round $r: every node starts" "a node never answered /_cluster/health"
    if check_cmd "round $r: every node sees every node and the same ring" probe converge "$FORM_SECS"; then
        formed=1
    else
        formed=0
        collect_logs "formation-$r"
    fi
    has_its_id "round $r" "formation-$r"
done

section "formation with $LAST held up for ${FORM_FREEZE_SECS}s"
# An exchange whose peer stalls in the middle of it used to be given up, and the ring stayed
# partial until a timer asked again: every write to a new index then answered 503. The bound is
# far under what any such timer had.
for at in $FORM_FREEZE_AT; do
    compose down -t 5 > /dev/null 2>&1
    write_compose "$WORK/data-held-up-$at"
    compose create > /dev/null 2>&1
    run_bounded 60 docker start $(printf "$PROJECT-%s " "${OTHERS[@]}" "$LAST") > /dev/null &
    starting=$!
    sleep "$at"
    run_bounded 60 docker pause "$PROJECT-$LAST" > /dev/null 2>&1 && held=1 || held=0
    wait "$starting"
    sleep "$FORM_FREEZE_SECS"
    [ "$held" -eq 1 ] && run_bounded 60 docker unpause "$PROJECT-$LAST" > /dev/null 2>&1
    wait_nodes "${PORTS[@]}" || fail "held up at ${at}s: every node starts" "a node never answered /_cluster/health"
    check_cmd "held up at ${at}s (paused: $held): every node has the whole ring once it is back" \
        probe converge 5 || collect_logs "held-up-$at"
    has_its_id "held up at ${at}s" "held-up-$at"
done

section "late seeds ($LAST started ${LATE_SEED_SECS}s before the others)"
# Every dial it makes at startup is refused. Nothing dials a node that is not a seed, so it
# joins only if it keeps redialing the seeds itself. Deterministic, unlike the rounds above.
compose down -t 5 > /dev/null 2>&1
write_compose "$WORK/data-late-seeds"
compose up -d "$LAST" > /dev/null 2>&1
wait_nodes "$LAST_PORT"
sleep "$LATE_SEED_SECS"
compose up -d "${OTHERS[@]}" > /dev/null 2>&1
wait_nodes "${OTHER_PORTS[@]}"
if check_cmd "$LAST started first joins once the seeds are up" probe converge "$FORM_SECS"; then
    formed=1
else
    formed=0
    collect_logs late-seeds
fi
has_its_id "$LAST started first" late-seeds

if [ "$formed" -eq 0 ]; then
    # The rest of the suite still has something to say about a cluster that formed. Start one
    # the way the shipped compose file does — seeds first — and carry on, so one failure here
    # does not hide the others.
    compose down -t 5 > /dev/null 2>&1
    write_compose "$WORK/data-staggered"
    for n in $(seq 1 "$SIZE"); do
        compose up -d "node$n" > /dev/null 2>&1; wait_nodes "${PORTS[$((n - 1))]}"
    done
    if ! check_cmd "started seeds first, every node sees every node and the same ring" \
        probe converge "$FORM_SECS"; then
        collect_logs formation-staggered
        summary
        exit 1
    fi
fi

section "moved seeds (every node but $LAST back at another address)"
# The nodes $LAST knows are gone, and their names lead elsewhere when they return: what it
# looked up before is no use. Something else holds each address they had, so none comes back to it.
MOVES=3
address_of() {
    run_bounded 10 docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$1" 2> /dev/null
}
moved=0
move_the_others() {
    local before node
    before="$(for node in "${OTHERS[@]}" "$LAST"; do address_of "$PROJECT-$node"; done)"
    compose rm -s -f "${OTHERS[@]}" > /dev/null 2>&1
    for node in "${OTHERS[@]}"; do
        holders+=("$PROJECT-holder-$1-$node")
        run_bounded 60 docker run -d --rm --name "$PROJECT-holder-$1-$node" --network "${PROJECT}_validate" \
            -e CAMEODB_CLUSTER_ENABLED=false "$IMAGE" > /dev/null 2>&1
    done
    compose up -d "${OTHERS[@]}" > /dev/null 2>&1
    wait_nodes "${OTHER_PORTS[@]}"
    for node in "${OTHERS[@]}"; do
        printf '%s\n' "$before" | grep -qx "$(address_of "$PROJECT-$node")" || moved=$((moved + 1))
    done
}
for move in $(seq 1 "$MOVES"); do
    move_the_others "$move"
    check_cmd "$LAST finds them where they are now, move $move of $MOVES" probe converge "$FORM_SECS" \
        || { collect_logs moved-seeds; break; }
done
check_eq "every node but $LAST had an address no node had, each time" "$((MOVES * (SIZE - 1)))" "$moved"
run_bounded 60 docker rm -fv "${holders[@]}" > /dev/null 2>&1
holders=()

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
    minted="$(for n in $(seq 1 "$SIZE"); do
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

# The last two, but never node1, whose log is read against a known number of departures.
RESTARTED=("$LAST")
RESTARTED_PORTS=("$LAST_PORT")
if [ "$SIZE" -gt 2 ]; then
    RESTARTED=("node$((SIZE - 1))" "$LAST")
    RESTARTED_PORTS=("${PORTS[$((SIZE - 2))]}" "$LAST_PORT")
fi
section "restart (${RESTARTED[*]}, at once, $ROUNDS rounds)"
check_cmd "seed documents written" probe seed survivor "$SURVIVORS"
# Past the idle commit (3s by default), so every one of them is durable before a restart.
sleep 6
check_cmd "seed documents visible from every node" probe count survivor "$SURVIVORS"
check_cmd "min and max merged across the nodes, through every node" probe metrics survivor "$SURVIVORS"
for r in $(seq 1 "$ROUNDS"); do
    if ! run_bounded 120 docker restart -t 5 $(printf "$PROJECT-%s " "${RESTARTED[@]}") > /dev/null; then
        fail "round $r: docker restart returned" "docker did not restart the nodes"
        continue
    fi
    wait_nodes "${RESTARTED_PORTS[@]}" || fail "round $r: restarted nodes answer" "no /_cluster/health"
    t0=$(date +%s)
    if check_cmd "round $r: rejoined and converged" probe converge "$FORM_SECS"; then
        printf 'METRIC restart round %s converged %ss after HTTP answered\n' "$r" "$(( $(date +%s) - t0 ))"
    fi
    check_cmd "round $r: every node writes and deletes" probe probe 30
done
check_cmd "no committed document lost across $ROUNDS restarts" probe count survivor "$SURVIVORS"

section "frozen peer ($LAST paused ${FREEZE_SECS}s)"
# A process that stops without closing its connections — hung, swapped out, paused — is the
# failure a node cannot see from a closed socket. The kernel keeps its TCP up, so what the
# others notice, and how long each request waits on it, is up to the cluster layer.
check_cmd "writes to a fresh index before the freeze" probe seed frozen 3
# Settle first: a node back from the restart rounds canvasses its peers for this index's
# schema on its first write, and a freeze landing inside that canvass measures the timing.
check_cmd "the fresh index answers fast through every node before the freeze" probe warm frozen
check_cmd "an index to be dropped during the freeze, on every node" probe declare gone-frozen
check_cmd "documents in it" probe seed gone-frozen 6
fault_from=5
fault_to=$((fault_from + FREEZE_SECS))
probe fault $((fault_to + 20)) "$fault_from" "$fault_to" frozen > "$WORK/fault.txt" 2>&1 &
fault_pid=$!
sleep "$fault_from"
run_bounded 60 docker pause "$PROJECT-$LAST" > /dev/null || fail "docker paused $LAST" "docker pause failed"
# Late enough for its loss to be known. A build that does not notice it answers after the thaw.
before_miss=$((FREEZE_SECS * 4 / 5))
sleep "$before_miss"
probe missed gone-frozen > "$WORK/missed.txt" 2>&1 &
missed_pid=$!
sleep "$((FREEZE_SECS - before_miss))"
run_bounded 60 docker unpause "$PROJECT-$LAST" > /dev/null || fail "docker resumed $LAST" "docker unpause failed"
wait "$fault_pid"
wait "$missed_pid" && pass "a drop and an edit made without $LAST: $(tail -1 "$WORK/missed.txt")" \
    || fail "a drop and an edit made without $LAST" "$(tail -1 "$WORK/missed.txt")"
grep '^METRIC' "$WORK/fault.txt"
while IFS= read -r line; do
    case "$line" in
        "RESULT PASS "*) pass "${line#RESULT PASS }" ;;
        "RESULT FAIL "*) fail "${line#RESULT FAIL }" ;;
    esac
done < <(grep '^RESULT' "$WORK/fault.txt")
grep -q '^RESULT' "$WORK/fault.txt" || fail "the fault probe reported" "$(tail -3 "$WORK/fault.txt" | tr '\n' ' ')"
check_cmd "$LAST resumed: every node sees every node and the same ring" probe converge "$FORM_SECS"
check_cmd "$LAST resumed: it has the drop and the edit it was not told of" probe alike 10
check_cmd "$LAST resumed: every node writes and deletes" probe probe 30
check_cmd "no committed document lost across the freeze" probe count survivor "$SURVIVORS"

section "moved disks ($LAST's data directory started on another host)"
# A machine fails and its disks go into another, with another address: the recovery a
# partitioned cluster relies on when its HA is in the hardware (V13). The last node is stopped and its
# data directory started as node3b — another hostname, so another address — while every other
# node's configuration still names it as it was. It must come back as itself: the same identity and
# shards, every committed document found, writes and deletes through every node, no node
# counted twice, and a member restarted afterwards finds it at its new address.
node_id_on() {
    curl -s --max-time 5 "http://127.0.0.1:$1/_cluster/health" \
        | python3 -c 'import json, sys; print(json.load(sys.stdin).get("node_id", ""))' 2>/dev/null
}
before_id="$(node_id_on "$LAST_PORT")"
compose stop -t 10 "$LAST" > /dev/null 2>&1
cat >> "$WORK/compose.yml" <<YAML
  ${LAST}b:
    image: $IMAGE
    container_name: $PROJECT-${LAST}b
    hostname: ${LAST}b
    user: "65532:65532"
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    environment:
      - RUST_LOG=info
      - CAMEODB_NODE_LABEL=validate-node-$SIZE
      - CAMEODB_CLUSTER_NAME=cameodb-validate
      - CAMEODB_CLUSTER_ENABLED=true
      - CAMEODB_HTTP_BIND_ADDRESS=${LAST}b
      - CAMEODB_HTTP_PORT=9480
      - CAMEODB_CLUSTER_BIND_ADDRESS=${LAST}b
      - CAMEODB_CLUSTER_PORT=9580
      - CAMEODB_SEED_NODES=node1:9580,node2:9580
      - CAMEODB_CLUSTER_NODES=$(members "${OTHERS[@]}" "$LAST")
      - CAMEODB_CLUSTER_PSK=$PSK
    ports:
      - "127.0.0.1:$LAST_PORT:9480"
    volumes:
      - $CURRENT_DATA/$LAST:/data/cameodb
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
compose up -d "${LAST}b" > /dev/null 2>&1
if ! wait_nodes "$LAST_PORT"; then
    fail "${LAST}b starts on $LAST's data directory" "it never answered /_cluster/health"
    collect_logs moved
fi
after_id="$(node_id_on "$LAST_PORT")"
check_eq "${LAST}b is $LAST: the same node id" "$before_id" "$after_id"
check_cmd "moved: every node sees every node and the same ring" probe converge "$FORM_SECS"
check_cmd "moved: $SIZE nodes counted, not the old address as one more" probe nodes "$SIZE"
check_cmd "moved: no committed document lost" probe count survivor "$SURVIVORS"
check_cmd "moved: every node writes and deletes" probe probe 30
compose restart -t 10 node1 > /dev/null 2>&1
wait_nodes "${PORTS[0]}"
check_cmd "moved, node1 restarted: it finds ${LAST}b at its new address" probe converge "$FORM_SECS"
check_cmd "moved, node1 restarted: no committed document lost" probe count survivor "$SURVIVORS"

section "alike"
check_cmd "after all of it, every node holds the same" probe alike 10

section "logs"
collect_logs final
panics=$(cat "$WORK"/logs/*.log | grep -c 'panicked' || true)
check_eq "no panic in any node log" 0 "$panics"
# Node1 is never restarted, so what it logged is an exact count against a known truth: the
# real peer departures of each round.
n1="$WORK/logs/final-node1.log"
printf 'METRIC node1 peer-lost %s for %s real peer restarts and 1 freeze, connections closed %s\n' \
    "$(grep -c 'ClusterCoordinator: peer lost' "$n1")" "$((${#RESTARTED[@]} * ROUNDS))" \
    "$(grep -c 'Connection closed with' "$n1")"
# Anything past one connection per peer is a duplicate dial.
for n in $(seq 1 "$SIZE"); do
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
