#!/usr/bin/env bash
# The packages of this build installed over those of an earlier release, under systemd.
#
# provisioning-linux.sh reinstalls the same package. This suite starts from what users have: it
# installs the older DEB or RPM, writes documents to the node, installs the newer package over the
# old one, and checks what an upgrade has to keep. Three times for each format, on a node of its own:
#
#   as shipped   the configuration nobody touched becomes the new package's
#   edited       the configuration of an operator who turned keys on stays as it was, and the
#                node goes on asking for them
#   stopped      the way DEPLOYMENT recommends: a stopped node stays stopped, `check-config` and
#                `migrate` run on what it left, and then it is started
#
# and each time that the service runs the new binary, is still enabled, is given the time it needs
# to stop, and answers with every document it had, after one more restart too.
#
# Needs Docker, and both packages of a format, for one architecture. On Apple Silicon amd64 runs
# emulated.
#
#   OLD_DIR=dist/0.3.11/linux NEW_DIR=dist/0.4.0/linux scripts/validate/package-upgrade.sh
#   … scripts/validate/package-upgrade.sh rpm      # one format
#
# Not part of the default `all.sh` run: it needs Docker, privileged containers and two releases.
#
# Environment:
#   OLD_DIR    folder with the packages to start from
#   NEW_DIR    folder with the packages under test
#   PORT_BASE  first of the three host ports a format uses (default 19700; rpm takes the next three)

set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$SCRIPT_DIR/lib.sh"

for tool in docker curl python3; do
    command -v "$tool" > /dev/null 2>&1 || { skip "$tool not available; this suite needs docker, curl and python3"; summary; exit 0; }
done
if [ -z "${OLD_DIR:-}" ] || [ -z "${NEW_DIR:-}" ]; then
    printf 'package-upgrade.sh: set OLD_DIR and NEW_DIR to the folders of the two releases\n' >&2
    exit 2
fi
OLD_DIR="$(cd "$OLD_DIR" && pwd)" || exit 2
NEW_DIR="$(cd "$NEW_DIR" && pwd)" || exit 2
FORMATS=("${@:-}")
[ -z "${FORMATS[0]:-}" ] && FORMATS=(deb rpm)

PROJECT="cameodb-pkgup-$$"
WORK="$(mktemp -d)"
cleanup() {
    docker ps -aq --filter "name=$PROJECT" | while read -r c; do docker rm -fv "$c" > /dev/null 2>&1; done
    discard_work "$WORK"
}
trap cleanup EXIT

# one_of <dir> <extension>: the only package of that kind there.
one_of() {
    local found=()
    while IFS= read -r f; do found+=("$f"); done < <(find "$1" -maxdepth 1 -name "cameodb*.$2" | sort)
    [ "${#found[@]}" -eq 1 ] || { printf '%s holds %s .%s packages, not one\n' "$1" "${#found[@]}" "$2" >&2; return 1; }
    printf '%s' "${found[0]}"
}

systemd_image() { # <format> <platform>: the name of an image with systemd as PID 1
    if [ "$1" = rpm ]; then
        printf 'rockylinux/rockylinux:9-ubi-init'
        return
    fi
    local image="cameodb-systemd-suite:${2#linux/}"
    if ! docker image inspect "$image" > /dev/null 2>&1; then
        mkdir -p "$WORK/image"
        cat > "$WORK/image/Dockerfile" <<'EOF'
FROM debian:bookworm-slim
ENV container=docker DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        systemd systemd-sysv dbus curl python3 ca-certificates procps \
    && rm -rf /var/lib/apt/lists/*
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
EOF
        docker build -q --platform "$2" -t "$image" "$WORK/image" > "$WORK/image.log" 2>&1 || return 1
    fi
    printf '%s' "$image"
}

dx() { docker exec "$CTR" "$@" < /dev/null; }
wait_serving() { wait_for_http "$BASE/_cluster/health" 60; }
api() { # <method> <path> [body file]
    curl -s -m 60 -X "$1" ${KEY:+-H "Authorization: Bearer $KEY"} -H 'content-type: application/json' \
        ${3:+--data-binary "@$3"} "$BASE$2"
}
code() { curl -s -o /dev/null -w '%{http_code}' -m 20 "$@"; }
# Every document of an index, as one digest and a count.
documents() {
    printf '{"query":"*","limit":5000,"sort":{"field":"n","order":"asc"}}' > "$WORK/all.json"
    api POST "/api/$1/search" "$WORK/all.json" | python3 -I -c '
import hashlib, json, sys
r = json.load(sys.stdin)
rows = sorted((h["id"], json.dumps(h.get("doc") or h.get("document"), sort_keys=True)) for h in r["hits"])
print(len(rows), r["total_hits"], hashlib.sha256(repr(rows).encode()).hexdigest()[:12])' 2>&1
}
main_pid() { dx systemctl show -p MainPID --value cameodb | tr -d '\r'; }
config_sha() { dx sha256sum /etc/cameodb/cameodb.toml | cut -c1-64; }

install_old() {
    if [ "$FORMAT" = deb ]; then dx dpkg -i "/old/$(basename "$OLD")"; else
        # The unit is not enabled by the distribution's preset, so an administrator does it.
        dx rpm -i "/old/$(basename "$OLD")" && dx systemctl enable --now cameodb
    fi
}
# An unattended upgrade. dpkg asks about a changed configuration, and its answer that keeps the
# administrator's is the one package tools are told to give; rpm asks nothing.
install_new() {
    if [ "$FORMAT" = deb ]; then dx dpkg --force-confdef --force-confold -i "/new/$(basename "$NEW")"; else
        dx rpm -U "/new/$(basename "$NEW")"
    fi
}

upgrade() { # <format> <as shipped|edited|stopped> <host port>
    FORMAT="$1"; local how="$2" port="$3" kept
    section "$FORMAT, $how"
    OLD="$(one_of "$OLD_DIR" "$FORMAT")" && NEW="$(one_of "$NEW_DIR" "$FORMAT")" || { fail "both packages are there"; return; }
    local arch platform image
    case "$(basename "$NEW")" in *amd64*|*x86_64*) arch=amd64 ;; *) arch=arm64 ;; esac
    platform="linux/$arch"; CTR="$PROJECT-$FORMAT-$port"; BASE="http://127.0.0.1:$port"; KEY=""
    image="$(systemd_image "$FORMAT" "$platform")" || { fail "the systemd image builds" "$(tail -3 "$WORK/image.log" | tr '\n' ' ')"; return; }
    docker run -d --name "$CTR" --platform "$platform" --privileged --cgroupns=host --tmpfs /run --tmpfs /run/lock \
        -v /sys/fs/cgroup:/sys/fs/cgroup:rw -v "$OLD_DIR":/old:ro -v "$NEW_DIR":/new:ro -p "127.0.0.1:$port:9480" \
        "$image" /sbin/init > /dev/null || { fail "the container starts"; return; }
    local state=""
    for _ in $(seq 1 60); do
        state="$(dx systemctl is-system-running 2> /dev/null)"
        case "$state" in running|degraded) break ;; esac
        sleep 1
    done

    # ---------- before
    if install_old > "$WORK/$FORMAT-$port-old.log" 2>&1 && wait_serving; then
        pass "$(basename "$OLD") installed and serving"
    else
        fail "$(basename "$OLD") installed and serving" "$(tail -5 "$WORK/$FORMAT-$port-old.log" | tr '\n' ' ')"; return
    fi
    local before_version; before_version="$(dx cameodb --version | tr -d '\r')"
    if [ "$how" = edited ]; then
        dx install -d -m 700 /root/k
        dx cameodb keygen --role admin --label ops --hash-out /etc/cameodb/keys/ops --key-out /root/k/ops > /dev/null 2>&1
        dx chown root:cameodb /etc/cameodb/keys/ops; dx chmod 640 /etc/cameodb/keys/ops
        dx sed -i -e '/^\[security\]/,/^\[/ s/^enabled = false/enabled = true/' /etc/cameodb/cameodb.toml
        dx sh -c 'printf "\n# ours\n[[security.api_keys]]\nkey_hash_file = \"/etc/cameodb/keys/ops\"\nrole = \"admin\"\nlabel = \"ops\"\n" >> /etc/cameodb/cameodb.toml'
        KEY="$(dx cat /root/k/ops | tr -d '\r\n')"
        dx systemctl restart cameodb; wait_serving
        check_eq "before: a search without a key is refused" 401 "$(code -X POST "$BASE/api/books/search" -H 'content-type: application/json' -d '{"query":"*"}')"
    fi
    python3 -I - "$WORK" <<'EOF'
import json, sys
w = sys.argv[1]
json.dump([{"id": f"b{i}", "doc": {"n": i, "title": f"book {i}", "kind": "abc"[i % 3], "price": i / 4}} for i in range(3000)], open(f"{w}/books.json", "w"))
json.dump([{"id": f"l{i}", "doc": {"n": i, "text": f"line {i}", "tags": ["x", str(i % 7)]}} for i in range(1200)], open(f"{w}/lines.json", "w"))
json.dump([f"b{i}" for i in range(0, 3000, 10)], open(f"{w}/gone.json", "w"))
EOF
    api POST /api/books/_bulk "$WORK/books.json" > /dev/null; api POST /api/lines/_bulk "$WORK/lines.json" > /dev/null
    api POST /api/books/_bulk/delete "$WORK/gone.json" > /dev/null
    sleep 4
    local books lines config pid; pid="$(main_pid)"; books="$(documents books)"; lines="$(documents lines)"; config="$(config_sha)"
    case "$books/$lines" in "2700 2700 "*"/1200 1200 "*) pass "before: 2,700 and 1,200 documents" ;; *) fail "before: 2,700 and 1,200 documents" "$books / $lines"; return ;; esac

    # ---------- the upgrade, of a running service or of a stopped one
    [ "$how" = stopped ] && dx systemctl stop cameodb
    if install_new > "$WORK/$FORMAT-$port-new.log" 2>&1; then pass "$(basename "$NEW") installs over it"; else fail "$(basename "$NEW") installs over it" "$(tail -5 "$WORK/$FORMAT-$port-new.log" | tr '\n' ' ')"; fi
    sleep 1
    if [ "$how" = stopped ]; then
        check_eq "a stopped node stays stopped" inactive "$(dx systemctl is-active cameodb | tr -d '\r')"
        local step
        for step in check-config migrate; do
            local allow=""; [ "$step" = check-config ] && allow=--allow-unauthenticated
            if dx runuser -u cameodb -- cameodb "$step" -c /etc/cameodb/cameodb.toml $allow > "$WORK/$FORMAT-$port-$step.log" 2>&1; then pass "cameodb $step succeeds"; else fail "cameodb $step succeeds" "$(tail -5 "$WORK/$FORMAT-$port-$step.log" | tr '\n' ' ')"; fi
        done
        dx systemctl start cameodb
    fi
    if wait_serving; then pass "the service answers"; else fail "the service answers" "$(dx journalctl -u cameodb -n 15 --no-pager 2>&1 | tail -8)"; return; fi

    # ---------- after
    local after_version; after_version="$(dx cameodb --version | tr -d '\r')"
    if [ "$after_version" != "$before_version" ]; then pass "the version is another ($before_version, $after_version)"; else fail "the version is another" "both report $after_version"; fi
    if [ "$(main_pid)" != "$pid" ] && [ "$(main_pid)" != 0 ]; then pass "the service was restarted into it"; else fail "the service was restarted into it" "still process $pid"; fi
    check_eq "the service is still enabled" enabled "$(dx systemctl is-enabled cameodb | tr -d '\r')"
    # Longer than the 120 s the node gives itself, or it is killed with its files open (AA65).
    check_eq "systemd waits 150 s for the node to stop" "2min 30s" "$(dx systemctl show -p TimeoutStopUSec --value cameodb | tr -d '\r')"
    check_eq "the configuration is not the service's to write" "root:cameodb 640" "$(dx stat -c '%U:%G %a' /etc/cameodb/cameodb.toml | tr -d '\r')"
    check_eq "the keys folders keep their owners" "root:cameodb 750 cameodb:cameodb 750" "$(dx stat -c '%U:%G %a' /etc/cameodb/keys /etc/cameodb/keys.d | tr '\r\n' '  ' | sed 's/  */ /g; s/ $//')"
    if [ "$how" = edited ]; then
        check_eq "the operator's configuration is as it was" "$config" "$(config_sha)"
        kept=/etc/cameodb/cameodb.toml.dpkg-dist; [ "$FORMAT" = rpm ] && kept=/etc/cameodb/cameodb.toml.rpmnew
        check_eq "the new defaults lie beside it" "$kept" "$(dx sh -c 'ls /etc/cameodb/cameodb.toml.*' 2> /dev/null | tr -d '\r')"
        check_eq "a search without a key is still refused" 401 "$(code -X POST "$BASE/api/books/search" -H 'content-type: application/json' -d '{"query":"*"}')"
    else
        if [ "$config" != "$(config_sha)" ]; then pass "the configuration is the new package's"; else fail "the configuration is the new package's" "it is the old one"; fi
    fi
    check_eq "books are as they were" "$books" "$(documents books)"
    check_eq "lines are as they were" "$lines" "$(documents lines)"
    check_eq "each index has a file of its own in every shard" "yes" "$(dx sh -c 'cd /var/lib/cameodb && ok=yes; for s in $(find . -maxdepth 3 -type d -name "shard-*"); do [ -f $s/books/store.redb ] && [ -f $s/lines/store.redb ] && [ ! -e $s/store.redb ] || ok="no: $s"; done; echo $ok' | tr -d '\r')"
    check_eq "Studio and the Console are served" "200 200" "$(code "$BASE/studio/") $(code "$BASE/console/")"
    dx systemctl restart cameodb; sleep 1; wait_serving
    check_eq "after one more restart too" "$books / $lines" "$(documents books) / $(documents lines)"
    check_eq "no error and no panic in the journal" 0 "$(dx journalctl -u cameodb --no-pager 2> /dev/null | grep -c -E 'panicked| ERROR ')"
    docker rm -fv "$CTR" > /dev/null 2>&1
}

port="${PORT_BASE:-19700}"
for format in "${FORMATS[@]}"; do
    case "$format" in deb) offset=0 ;; rpm) offset=3 ;; *) printf 'package-upgrade.sh: %s is not deb or rpm\n' "$format" >&2; exit 2 ;; esac
    upgrade "$format" "as shipped" "$((port + offset))"
    upgrade "$format" edited "$((port + offset + 1))"
    upgrade "$format" stopped "$((port + offset + 2))"
done
summary
