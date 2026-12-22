#!/usr/bin/env bash
# Keys, tenants and groups provisioned through the node, live.
#
# The store, the loader and the gate are unit-tested against files and rings. This suite runs
# what a provisioning service does against a real node: keys minted through the bundled client
# and `/_keys` for users and agents with no tenant, a hand-written users file reloaded by the
# watcher, a company tenant beside individuals, a partner provisioner held to its tenants, a
# group of indexes with no common prefix named by a key as @group, an index loaded before its
# tenant adopted by it and released, a tenant's maintainer declaring, changing and dropping its
# indexes, a company administering its own keys, a tenant reading a shared index, keys suspended
# and expiring and a tenant suspended, rates per key and per tenant with a load that waits out
# its limit, and all of it surviving a restart — with no minted key in the log or on disk.

set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib.sh
source "$SCRIPT_DIR/lib.sh"

BIN="$(require_bin)"
WORK="$(mktemp -d)"
PORT="${PROVISIONING_PORT:-19493}"
BASE="http://127.0.0.1:$PORT"
SERVER_PID=""

cleanup() {
    stop_server "$SERVER_PID"
    discard_work "$WORK"
}
trap cleanup EXIT

require_free_port "$PORT"
mkdir -p "$WORK/keys" "$WORK/keys.d" "$WORK/data"

# The operator's keys: written as files the node reads and cannot change.
"$BIN" keygen --role admin --label ops --hash-out "$WORK/keys/ops" --key-out "$WORK/ops.key" 2>/dev/null
"$BIN" keygen --role provisioner --label portal \
    --hash-out "$WORK/keys/portal" --key-out "$WORK/portal.key" 2>/dev/null
"$BIN" keygen --role provisioner --label partner \
    --hash-out "$WORK/keys/partner" --key-out "$WORK/partner.key" 2>/dev/null
"$BIN" keygen --role provisioner --label product \
    --hash-out "$WORK/keys/product" --key-out "$WORK/product.key" 2>/dev/null
ADMIN_KEY="$(cat "$WORK/ops.key")"
PORTAL_KEY="$(cat "$WORK/portal.key")"
PARTNER_KEY="$(cat "$WORK/partner.key")"
PRODUCT_KEY="$(cat "$WORK/product.key")"

# A users file written by hand, as a deployment without the API would keep one.
HAND_KEY="$("$BIN" keygen --role reader --label hand@company.com 2>"$WORK/hand.stanza")"
HAND_HASH="$(grep -o 'sha256:[0-9a-f]\{64\}' "$WORK/hand.stanza" | head -1)"
cat > "$WORK/keys.d/users.toml" <<EOF
[[security.api_keys]]
key_hash = "$HAND_HASH"
role = "reader"
label = "hand@company.com"
allowed_indexes = ["docs-*"]
EOF

cat > "$WORK/node.toml" <<EOF
include = ["keys.d/*.toml"]

[node]
label = "provisioning-probe"
profile = "local"

[network.http]
bind_address = "127.0.0.1"
port = $PORT
request_timeout_secs = 10

[storage]
data_paths = ["$WORK/data"]
num_shards_init = 1
max_shards_per_node = 2

[security]
enabled = true

[security.managed_files]
dir = "keys.d"
keys = "keys.toml"
tenant = "{tenant}.toml"
groups = "groups.toml"

[[security.api_keys]]
key_hash_file = "$WORK/keys/ops"
role = "admin"
label = "ops"

[[security.api_keys]]
key_hash_file = "$WORK/keys/portal"
role = "provisioner"
label = "portal"

[[security.api_keys]]
key_hash_file = "$WORK/keys/partner"
role = "provisioner"
label = "partner"
allowed_tenants = ["partner-x-*"]

[[security.api_keys]]
key_hash_file = "$WORK/keys/product"
role = "provisioner"
label = "product"
allowed_indexes = ["docs-*"]
EOF

start_node() {
    RUST_LOG="${RUST_LOG:-info}" "$BIN" --config "$WORK/node.toml" >> "$WORK/server.log" 2>&1 &
    SERVER_PID=$!
    wait_for_http "$BASE/_cluster/health" 40
}

section "startup"
if "$BIN" check-config -c "$WORK/node.toml" >/dev/null 2>&1; then
    pass "check-config accepts include and managed_files"
else
    fail "check-config accepts include and managed_files" "$("$BIN" check-config -c "$WORK/node.toml" 2>&1 | tail -5)"
fi
if start_node; then
    pass "server is serving"
else
    fail "server is serving" "$(tail -20 "$WORK/server.log")"
    summary; exit 1
fi

json='content-type: application/json'
# code <key> <curl args…> — the status code of a request made with <key>.
code() {
    local key="$1"; shift
    curl -s -o /dev/null -w '%{http_code}' -m 20 -H "Authorization: Bearer $key" "$@"
}
# body <key> <curl args…> — the body.
body() {
    local key="$1"; shift
    curl -s -m 20 -H "Authorization: Bearer $key" "$@"
}
# client <key file> <args…> — the bundled client, with nothing inherited from the shell.
client() {
    local key_file="$1"; shift
    env -u CAMEODB_API_KEY -u CAMEODB_API_KEY_FILE NO_COLOR=1 \
        "$BIN" client -c "$BASE" --api-key-file "$key_file" "$@"
}
write_doc() { code "$1" -X PUT "$BASE/api/$2/document" -H "$json" -d "{\"id\":\"$3\",\"doc\":{\"t\":\"$4\"}}"; }
search() { code "$1" -X POST "$BASE/api/$2/search" -H "$json" -d '{"query":"*"}'; }
field() { python3 -I -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }

section "keys without tenants, minted through the client"
client "$WORK/portal.key" keys create --role writer --label jane@company.com \
    --indexes 'docs-*' > "$WORK/jane.key" 2> "$WORK/jane.about"
JANE_KEY="$(cat "$WORK/jane.key")"
case "$JANE_KEY" in
    cameo_v1_*) pass "keys create puts the key alone on stdout" ;;
    *) fail "keys create puts the key alone on stdout" "$(cat "$WORK/jane.about")" ;;
esac
JANE_ID="$(grep -o '"key_id": "[0-9a-f]*"' "$WORK/jane.about" | grep -o '[0-9a-f]\{8\}')"
client "$WORK/portal.key" keys create --role reader --label agent:search \
    --indexes 'docs-public' --key-out "$WORK/agent.key" 2>/dev/null
AGENT_KEY="$(cat "$WORK/agent.key" 2>/dev/null)"
# GNU stat first: BSD `stat -f` means "filesystem status" to GNU and prints a paragraph.
check_eq "--key-out writes the key owner-only" "600" "$(stat -c '%a' "$WORK/agent.key" 2>/dev/null || stat -f '%OLp' "$WORK/agent.key")"

check_eq "jane writes under docs-*"      "200" "$(write_doc "$JANE_KEY" docs-public 1 hello)"
check_eq "jane is refused outside it"    "403" "$(write_doc "$JANE_KEY" wiki 1 x)"
check_eq "the agent reads its index"     "200" "$(search "$AGENT_KEY" docs-public)"
check_eq "the agent writes nothing"      "403" "$(write_doc "$AGENT_KEY" docs-public 2 y)"
check_eq "the agent reads nothing else"  "403" "$(search "$AGENT_KEY" docs-private)"
check_eq "/_keys lists both, revision 2" "2" "$(body "$PORTAL_KEY" "$BASE/_keys" | field revision)"
check_eq "a stale If-Match is refused"   "412" "$(code "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -H 'If-Match: 1' -d '{"role":"reader"}')"
check_eq "an admin key is not minted"    "403" "$(code "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"admin"}')"
check_eq "a bad pattern is refused"      "400" "$(code "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"reader","allowed_indexes":["*"]}')"
check_eq "an override no index can match is refused" "400" "$(code "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"writer","allowed_indexes":["docs-*"],"index_overrides":{"docs public":"reader"}}')"
check_eq "and nothing is written"        "2" "$(body "$PORTAL_KEY" "$BASE/_keys" | field revision)"
check_eq "the provisioner reads no data" "403" "$(search "$PORTAL_KEY" docs-public)"
check_eq "a data key manages no keys"    "403" "$(code "$JANE_KEY" "$BASE/_keys")"

section "a hand-written users file, and the watcher"
check_eq "the hand-written key reads docs-*" "200" "$(search "$HAND_KEY" docs-public)"
check_eq "and is not the API's to list" "False" \
    "$(body "$PORTAL_KEY" "$BASE/_keys" | python3 -I -c 'import json,sys; print(any(k["label"]=="hand@company.com" for k in json.load(sys.stdin)["keys"]))')"
LATE_KEY="$("$BIN" keygen --role reader --label late 2>"$WORK/late.stanza")"
LATE_HASH="$(grep -o 'sha256:[0-9a-f]\{64\}' "$WORK/late.stanza" | head -1)"
printf '[[security.api_keys]]\nkey_hash = "%s"\nrole = "reader"\nallowed_indexes = ["wiki"]\n' \
    "$LATE_HASH" > "$WORK/keys.d/.late.toml.tmp"
mv "$WORK/keys.d/.late.toml.tmp" "$WORK/keys.d/late.toml"
late=000
for _ in 1 2 3 4 5 6 7 8 9 10; do
    late="$(search "$LATE_KEY" wiki)"
    [ "$late" = 200 ] || [ "$late" = 404 ] && break
    sleep 0.5
done
case "$late" in
    200|404) pass "a file dropped into keys.d is loaded without a reload ($late)" ;;
    *) fail "a file dropped into keys.d is loaded without a reload" "status $late" ;;
esac

section "a company tenant beside individuals"
check_eq "tenant acme is created" "200" \
    "$(code "$PORTAL_KEY" -X PUT "$BASE/_tenants/acme" -H "$json" -d '{"max_indexes":3,"allowed_indexes":["acme-docs","acme-shared"]}')"
ANA_KEY="$(body "$PORTAL_KEY" -X POST "$BASE/_tenants/acme/keys" -H "$json" -d '{"role":"writer","label":"ana@acme.com"}' | field key)"
EVE_KEY="$(body "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"reader","label":"eve@mail.com","allowed_indexes":["eve-notes","acme-shared"]}' | field key)"
check_eq "ana writes acme-docs"           "200" "$(write_doc "$ANA_KEY" acme-docs 1 plan)"
check_eq "ana writes acme-shared"         "200" "$(write_doc "$ANA_KEY" acme-shared 1 note)"
check_eq "ana is refused on docs-public"  "403" "$(write_doc "$ANA_KEY" docs-public 9 x)"
check_eq "eve reads the shared index"     "200" "$(search "$EVE_KEY" acme-shared)"
check_eq "eve is refused on acme-docs"    "403" "$(search "$EVE_KEY" acme-docs)"
check_eq "jane is refused on acme-docs"   "403" "$(search "$JANE_KEY" acme-docs)"
check_eq "the listing names the owner" "acme" \
    "$(body "$ADMIN_KEY" "$BASE/_indexes" | python3 -I -c 'import json,sys; print([i.get("tenant") for i in json.load(sys.stdin)["indexes"] if i["name"]=="acme-docs"][0])')"
check_eq "a tenant owning indexes is not deleted" "409" "$(code "$PORTAL_KEY" -X DELETE "$BASE/_tenants/acme")"
check_eq "a tenant cannot take the keys file's name" "409" \
    "$(code "$PORTAL_KEY" -X PUT "$BASE/_tenants/keys" -H "$json" -d '{}')"

section "a partner provisioner is held to its tenants"
check_eq "partner creates partner-x-co"       "200" "$(code "$PARTNER_KEY" -X PUT "$BASE/_tenants/partner-x-co" -H "$json" -d '{}')"
check_eq "partner is refused on acme"         "403" "$(code "$PARTNER_KEY" "$BASE/_tenants/acme")"
check_eq "partner scopes only to its names"   "403" "$(code "$PARTNER_KEY" -X PUT "$BASE/_tenants/partner-x-co" -H "$json" -d '{"allowed_indexes":["acme-*"]}')"
check_eq "partner mints no tenant-less keys"  "403" "$(code "$PARTNER_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"reader"}')"
check_eq "partner lists only its own" "['partner-x-co']" \
    "$(body "$PARTNER_KEY" "$BASE/_tenants" | python3 -I -c 'import json,sys; print([t["tenant"] for t in json.load(sys.stdin)["tenants"]])')"

section "a subscription change keeps the key"
check_eq "PATCH narrows jane to wiki"         "200" "$(code "$PORTAL_KEY" -X PATCH "$BASE/_keys/$JANE_ID" -H "$json" -d '{"allowed_indexes":["wiki"]}')"
check_eq "the same key is refused on docs-*"  "403" "$(search "$JANE_KEY" docs-public)"
client "$WORK/portal.key" keys set-indexes "$JANE_ID" --indexes 'docs-*' >/dev/null 2>&1
check_eq "set-indexes gives docs-* back"      "200" "$(search "$JANE_KEY" docs-public)"
check_eq "a stale If-Match is refused"        "412" "$(code "$PORTAL_KEY" -X PATCH "$BASE/_keys/$JANE_ID" -H "$json" -H 'If-Match: 1' -d '{"allowed_indexes":["wiki"]}')"
check_eq "an empty list is refused"           "400" "$(code "$PORTAL_KEY" -X PATCH "$BASE/_keys/$JANE_ID" -H "$json" -d '{"allowed_indexes":[]}')"
check_eq "an unknown key is not found"        "404" "$(code "$PORTAL_KEY" -X PATCH "$BASE/_keys/00000000" -H "$json" -d '{"allowed_indexes":["wiki"]}')"
check_eq "a data key changes no key"          "403" "$(code "$JANE_KEY" -X PATCH "$BASE/_keys/$JANE_ID" -H "$json" -d '{"allowed_indexes":["wiki"]}')"
check_eq "a partner changes no tenant-less key" "403" "$(code "$PARTNER_KEY" -X PATCH "$BASE/_keys/$JANE_ID" -H "$json" -d '{"allowed_indexes":["wiki"]}')"

section "a provisioner with allowed_indexes grants only within them"
PRODUCT_MINT="$(body "$PRODUCT_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"reader","label":"ann@company.com","allowed_indexes":["docs-public"]}')"
ANN_KEY="$(printf '%s' "$PRODUCT_MINT" | field key)"
ANN_ID="$(printf '%s' "$PRODUCT_MINT" | field key_id)"
check_eq "a key within docs-* is minted"      "200" "$(search "$ANN_KEY" docs-public)"
check_eq "a key reaching wiki is refused"     "403" "$(code "$PRODUCT_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"reader","allowed_indexes":["docs-public","wiki"]}')"
check_eq "a key with no list is refused"      "403" "$(code "$PRODUCT_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"reader"}')"
check_eq "PATCH within docs-* is taken"       "200" "$(code "$PRODUCT_KEY" -X PATCH "$BASE/_keys/$ANN_ID" -H "$json" -d '{"allowed_indexes":["docs-*"]}')"
check_eq "PATCH out to wiki is refused"       "403" "$(code "$PRODUCT_KEY" -X PATCH "$BASE/_keys/$ANN_ID" -H "$json" -d '{"allowed_indexes":["wiki"]}')"
check_eq "a tenant outside docs-* is refused" "403" "$(code "$PRODUCT_KEY" -X PUT "$BASE/_tenants/beta" -H "$json" -d '{}')"
check_eq "a tenant within docs-* is created"  "200" "$(code "$PRODUCT_KEY" -X PUT "$BASE/_tenants/beta" -H "$json" -d '{"allowed_indexes":["docs-beta-*"]}')"
check_eq "its key, scoped by the tenant, is minted" "201" "$(code "$PRODUCT_KEY" -X POST "$BASE/_tenants/beta/keys" -H "$json" -d '{"role":"reader"}')"
check_eq "a key in acme, beyond docs-*, is refused" "403" "$(code "$PRODUCT_KEY" -X POST "$BASE/_tenants/acme/keys" -H "$json" -d '{"role":"reader"}')"

section "groups of indexes"
# Two indexes with no common prefix, as data loaded before any naming convention would be.
write_doc "$ADMIN_KEY" bulletin_hr 1 hr >/dev/null
write_doc "$ADMIN_KEY" bulletin_it 1 it >/dev/null
check_eq "a group is created at revision 1" "1" \
    "$(body "$PORTAL_KEY" -X PUT "$BASE/_groups/bulletin" -H "$json" -H 'If-Match: 0' -d '{"indexes":["bulletin_hr"]}' | field revision)"
client "$WORK/portal.key" keys create --role reader --label iva@company.com \
    --indexes '@bulletin' --key-out "$WORK/iva.key" 2>/dev/null
IVA_KEY="$(cat "$WORK/iva.key" 2>/dev/null)"
check_eq "a key scoped @bulletin reads its index" "200" "$(search "$IVA_KEY" bulletin_hr)"
check_eq "and no index outside the group"      "403" "$(search "$IVA_KEY" bulletin_it)"
check_eq "the key's scope is listed as written" "@bulletin" \
    "$(body "$PORTAL_KEY" "$BASE/_keys" | python3 -I -c 'import json,sys; print([k["indexes"] for k in json.load(sys.stdin)["keys"] if k["label"]=="iva@company.com"][0])')"
client "$WORK/portal.key" groups put bulletin --indexes 'bulletin_hr,bulletin_it' >/dev/null 2>&1
check_eq "an index added to the group is reached at once" "200" "$(search "$IVA_KEY" bulletin_it)"
check_eq "the group reaches both" "['bulletin_hr', 'bulletin_it']" \
    "$(body "$PORTAL_KEY" "$BASE/_groups/bulletin" | field reaches)"
check_eq "a search names an index, never a group" "403" "$(search "$IVA_KEY" @bulletin)"
check_eq "a stale If-Match is refused"         "412" "$(code "$PORTAL_KEY" -X PUT "$BASE/_groups/bulletin" -H "$json" -H 'If-Match: 1' -d '{"indexes":["x"]}')"
check_eq "a group naming itself is refused"    "400" "$(code "$PORTAL_KEY" -X PUT "$BASE/_groups/bulletin" -H "$json" -d '{"indexes":["@bulletin"]}')"
check_eq "and the group is as it was"          "200" "$(search "$IVA_KEY" bulletin_it)"
check_eq "a group still named is not deleted"  "409" "$(code "$PORTAL_KEY" -X DELETE "$BASE/_groups/bulletin")"
check_eq "a tenant cannot take the groups file's name" "409" \
    "$(code "$PORTAL_KEY" -X PUT "$BASE/_tenants/groups" -H "$json" -d '{}')"
check_eq "a partner reaches no group"          "403" "$(code "$PARTNER_KEY" "$BASE/_groups")"
check_eq "a data key reaches no group route"   "403" "$(code "$EVE_KEY" "$BASE/_groups")"
check_eq "product lists no group past docs-*"  "[]" \
    "$(body "$PRODUCT_KEY" "$BASE/_groups" | field groups)"
check_eq "product grows no group past docs-*"  "403" "$(code "$PRODUCT_KEY" -X PUT "$BASE/_groups/bulletin" -H "$json" -d '{"indexes":["docs-a"]}')"
check_eq "product makes no group past docs-*"  "403" "$(code "$PRODUCT_KEY" -X PUT "$BASE/_groups/mine" -H "$json" -d '{"indexes":["docs-a","wiki"]}')"
check_eq "product makes one within docs-*"     "200" "$(code "$PRODUCT_KEY" -X PUT "$BASE/_groups/mine" -H "$json" -d '{"indexes":["docs-a","docs-b-*"]}')"
check_eq "and deletes it"                      "200" "$(code "$PRODUCT_KEY" -X DELETE "$BASE/_groups/mine")"

section "an index adopted by a tenant"
# The owner /_indexes reports for an index, or None.
owner_of() {
    body "$ADMIN_KEY" "$BASE/_indexes" \
        | python3 -I -c 'import json,sys; print([i.get("tenant") for i in json.load(sys.stdin)["indexes"] if i["name"]==sys.argv[1]][0])' "$1"
}
check_eq "the operator's index belongs to nobody" "None" "$(owner_of bulletin_hr)"
check_eq "a tenant scoped by a group is created" "200" \
    "$(code "$PORTAL_KEY" -X PUT "$BASE/_tenants/publisher" -H "$json" -d '{"max_indexes":2,"allowed_indexes":["@bulletin"]}')"
check_eq "the client adopts an index into it" "publisher" \
    "$(client "$WORK/portal.key" tenants adopt publisher bulletin_hr 2>/dev/null | field tenant)"
check_eq "/_indexes names the new owner"   "publisher" "$(owner_of bulletin_hr)"
check_eq "the tenant lists it" "['bulletin_hr']" \
    "$(body "$PORTAL_KEY" "$BASE/_tenants/publisher" | field indexes)"
check_eq "adopted again, nothing changes"  "True" \
    "$(body "$PORTAL_KEY" -X PUT "$BASE/_tenants/publisher/indexes/bulletin_hr" | field unchanged)"
check_eq "an index outside its scope is refused" "400" \
    "$(code "$PORTAL_KEY" -X PUT "$BASE/_tenants/publisher/indexes/docs-public")"
check_eq "an index acme owns is refused"   "400" \
    "$(code "$PORTAL_KEY" -X PUT "$BASE/_tenants/publisher/indexes/acme-docs")"
check_eq "a partner adopts into no tenant of another" "403" \
    "$(code "$PARTNER_KEY" -X PUT "$BASE/_tenants/publisher/indexes/bulletin_it")"
check_eq "product adopts nothing past docs-*" "403" \
    "$(code "$PRODUCT_KEY" -X PUT "$BASE/_tenants/publisher/indexes/bulletin_it")"
check_eq "a data key adopts nothing"       "403" \
    "$(code "$IVA_KEY" -X PUT "$BASE/_tenants/publisher/indexes/bulletin_it")"
check_eq "a second index is adopted"       "200" \
    "$(code "$PORTAL_KEY" -X PUT "$BASE/_tenants/publisher/indexes/bulletin_it")"
check_eq "the client releases the first" "None" \
    "$(client "$WORK/portal.key" tenants release publisher bulletin_hr 2>/dev/null | field tenant)"
check_eq "it belongs to nobody again"      "None" "$(owner_of bulletin_hr)"
check_eq "and its key still reads it"      "200" "$(search "$IVA_KEY" bulletin_hr)"
check_eq "a tenant owning an index is not deleted" "409" "$(code "$PORTAL_KEY" -X DELETE "$BASE/_tenants/publisher")"

section "a maintainer administers its tenant's indexes"
client "$WORK/portal.key" tenants create-key acme --role maintainer --label ops@acme.com \
    --key-out "$WORK/keeper.key" 2>/dev/null
KEEPER_KEY="$(cat "$WORK/keeper.key" 2>/dev/null)"
schema='{"fields":{"t":{"name":"t","field_type":"text","indexed":true}}}'
check_eq "the maintainer drops an index of acme's" "200" \
    "$(code "$KEEPER_KEY" -X DELETE "$BASE/api/acme-shared?delete_schema=true")"
check_eq "and declares it again"            "200" "$(code "$KEEPER_KEY" -X PUT "$BASE/api/acme-shared/_config" -H "$json" -d "$schema")"
check_eq "owned by acme"                    "acme" "$(owner_of acme-shared)"
check_eq "and changes its schema"           "200" \
    "$(code "$KEEPER_KEY" -X PATCH "$BASE/api/acme-shared/_schema" -H "$json" -d '{"field_updates":{"t":false}}')"
check_eq "it writes there"                  "200" "$(write_doc "$KEEPER_KEY" acme-shared 1 again)"
check_eq "it declares nothing outside acme" "403" "$(code "$KEEPER_KEY" -X PUT "$BASE/api/docs-new/_config" -H "$json" -d "$schema")"
check_eq "it drops nothing outside acme"    "403" "$(code "$KEEPER_KEY" -X DELETE "$BASE/api/docs-public")"
check_eq "it runs no node route"            "403" "$(code "$KEEPER_KEY" -X POST "$BASE/_admin/index/acme-docs/commit")"
check_eq "it manages no keys"               "403" "$(code "$KEEPER_KEY" "$BASE/_keys")"
check_eq "a maintainer reaching every index is not minted" "403" \
    "$(code "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"maintainer"}')"
check_eq "one with a list is"               "201" \
    "$(code "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"maintainer","allowed_indexes":["docs-*"],"label":"docs-ops"}')"

section "a company administers its own keys"
client "$WORK/portal.key" tenants create-key acme --role provisioner --label it@acme.com \
    --key-out "$WORK/acme-admin.key" 2>/dev/null
ACME_ADMIN_KEY="$(cat "$WORK/acme-admin.key" 2>/dev/null)"
check_eq "the administrator reads its tenant's usage" "2" \
    "$(client "$WORK/acme-admin.key" tenants show acme 2>/dev/null | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["usage"]["indexes"])')"
client "$WORK/acme-admin.key" tenants create-key acme --role reader --label bo@acme.com \
    --indexes acme-docs --key-out "$WORK/bo.key" 2>"$WORK/bo.about"
BO_KEY="$(cat "$WORK/bo.key" 2>/dev/null)"
BO_ID="$(grep -o '"key_id": "[0-9a-f]*"' "$WORK/bo.about" | grep -o '[0-9a-f]\{8\}')"
check_eq "it mints a reader for its people"  "200" "$(search "$BO_KEY" acme-docs)"
client "$WORK/acme-admin.key" tenants set-key-indexes acme "$BO_ID" --indexes acme-shared >/dev/null 2>&1
check_eq "and re-scopes it in place"         "403" "$(search "$BO_KEY" acme-docs)"
check_eq "within the tenant only"            "403" \
    "$(code "$ACME_ADMIN_KEY" -X PATCH "$BASE/_tenants/acme/keys/$BO_ID" -H "$json" -d '{"allowed_indexes":["docs-public"]}')"
client "$WORK/acme-admin.key" tenants revoke-key acme "$BO_ID" >/dev/null 2>&1
check_eq "and revokes it"                    "401" "$(search "$BO_KEY" acme-shared)"
check_eq "it changes no tenant setting"      "403" "$(code "$ACME_ADMIN_KEY" -X PUT "$BASE/_tenants/acme" -H "$json" -d '{"max_indexes":9}')"
check_eq "it adopts nothing"                 "403" "$(code "$ACME_ADMIN_KEY" -X PUT "$BASE/_tenants/acme/indexes/acme-docs")"
check_eq "it reaches no other tenant"        "403" "$(code "$ACME_ADMIN_KEY" "$BASE/_tenants/beta")"
check_eq "nor the keys with no tenant"       "403" "$(code "$ACME_ADMIN_KEY" "$BASE/_keys")"
check_eq "nor the groups"                    "403" "$(code "$ACME_ADMIN_KEY" "$BASE/_groups")"
check_eq "nor any data"                      "403" "$(search "$ACME_ADMIN_KEY" acme-docs)"
check_eq "a provisioner with no tenant is not minted" "403" \
    "$(code "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"provisioner"}')"
check_eq "max_keys is set by the service"    "200" "$(code "$PORTAL_KEY" -X PUT "$BASE/_tenants/acme" -H "$json" -d '{"max_keys":3}')"
check_eq "and refuses the next mint"         "403" \
    "$(code "$ACME_ADMIN_KEY" -X POST "$BASE/_tenants/acme/keys" -H "$json" -d '{"role":"reader"}')"

section "a tenant reads a shared index"
check_eq "the service shares docs-public with acme" "['docs-public']" \
    "$(client "$WORK/portal.key" tenants put acme --read-shares docs-public 2>/dev/null | field read_shares)"
check_eq "acme's maintainer reads it"         "200" "$(search "$KEEPER_KEY" docs-public)"
check_eq "and writes nothing there"           "403" "$(write_doc "$KEEPER_KEY" docs-public 9 x)"
check_eq "nor drops it"                       "403" "$(code "$KEEPER_KEY" -X DELETE "$BASE/api/docs-public")"
check_eq "acme's own indexes keep its role"   "200" "$(write_doc "$KEEPER_KEY" acme-shared 2 y)"
check_eq "acme's listing shows the share" "True" \
    "$(body "$KEEPER_KEY" "$BASE/_indexes" | python3 -I -c 'import json,sys; print(any(i["name"]=="docs-public" for i in json.load(sys.stdin)["indexes"]))')"
check_eq "a second tenant shares it too"      "200" "$(code "$PRODUCT_KEY" -X PUT "$BASE/_tenants/beta" -H "$json" -d '{"read_shares":["docs-public"]}')"
check_eq "a share past the caller's scope is refused" "403" \
    "$(code "$PRODUCT_KEY" -X PUT "$BASE/_tenants/beta" -H "$json" -d '{"read_shares":["wiki"]}')"
check_eq "the administrator sets no share"    "403" \
    "$(code "$ACME_ADMIN_KEY" -X PUT "$BASE/_tenants/acme" -H "$json" -d '{"read_shares":["docs-public"]}')"
client "$WORK/portal.key" tenants put acme --read-shares '' >/dev/null 2>&1
check_eq "an empty list removes the share"    "403" "$(search "$KEEPER_KEY" docs-public)"

section "a key suspended, a key that expires, a tenant suspended"
# key_of <key> <tenant> <label> <field> — a field of one key in the tenant's listing.
key_of() {
    body "$1" "$BASE/_tenants/$2" | python3 -I -c 'import json,sys
keys = [k for k in json.load(sys.stdin)["keys"] if k["label"] == sys.argv[1]]
print(keys[0].get(sys.argv[2]) if keys else None)' "$3" "$4"
}
# in_seconds <n> — an RFC 3339 instant n seconds from now.
in_seconds() { python3 -I -c 'import datetime as d,sys; print((d.datetime.now(d.timezone.utc)+d.timedelta(seconds=int(sys.argv[1]))).strftime("%Y-%m-%dT%H:%M:%SZ"))' "$1"; }
ANA_ID="$(key_of "$ACME_ADMIN_KEY" acme ana@acme.com key_id)"
ACME_ADMIN_ID="$(key_of "$ACME_ADMIN_KEY" acme it@acme.com key_id)"
client "$WORK/acme-admin.key" tenants update-key acme "$ANA_ID" --suspend >/dev/null 2>&1
check_eq "the administrator suspends ana's key" "403" "$(search "$ANA_KEY" acme-docs)"
check_eq "the listing says so"               "True" "$(key_of "$ACME_ADMIN_KEY" acme ana@acme.com disabled)"
client "$WORK/acme-admin.key" tenants update-key acme "$ANA_ID" --resume >/dev/null 2>&1
check_eq "and resumes it, the same key"      "200" "$(search "$ANA_KEY" acme-docs)"
check_eq "it never suspends itself"          "403" \
    "$(code "$ACME_ADMIN_KEY" -X PATCH "$BASE/_tenants/acme/keys/$ACME_ADMIN_ID" -H "$json" -d '{"disabled":true}')"
client "$WORK/portal.key" keys create --role reader --label temp@contractor.com --indexes docs-public \
    --expires-at "$(in_seconds 3600)" --key-out "$WORK/temp.key" 2>"$WORK/temp.about"
TEMP_KEY="$(cat "$WORK/temp.key" 2>/dev/null)"
TEMP_ID="$(grep -o '"key_id": "[0-9a-f]*"' "$WORK/temp.about" | grep -o '[0-9a-f]\{8\}')"
check_eq "a contractor's key works until its expiry" "200" "$(search "$TEMP_KEY" docs-public)"
# Brought forward once it has been seen to work: minted seconds from its end, a slow machine
# could reach the search after it.
client "$WORK/portal.key" keys update "$TEMP_ID" --expires-at "$(in_seconds 2)" >/dev/null 2>&1
status=""
for _ in $(seq 1 60); do
    status="$(search "$TEMP_KEY" docs-public)"
    [ "$status" = "401" ] && break
    sleep 0.25
done
check_eq "and is refused from then on"       "401" "$status"
client "$WORK/portal.key" keys update "$TEMP_ID" --no-expiry >/dev/null 2>&1
check_eq "its expiry removed, it works again" "200" "$(search "$TEMP_KEY" docs-public)"
client "$WORK/portal.key" keys update "$TEMP_ID" --suspend >/dev/null 2>&1
check_eq "a key with no tenant is suspended too" "403" "$(search "$TEMP_KEY" docs-public)"
check_eq "a key minted expired is refused"   "400" \
    "$(code "$PORTAL_KEY" -X POST "$BASE/_keys" -H "$json" -d '{"role":"reader","expires_at":"2020-01-01T00:00:00Z"}')"
client "$WORK/portal.key" tenants put acme --suspend >/dev/null 2>&1
check_eq "a suspended tenant's keys are refused" "403" "$(search "$ANA_KEY" acme-docs)"
check_eq "its administrator's too"           "403" "$(code "$ACME_ADMIN_KEY" "$BASE/_tenants/acme")"
check_eq "a key with no tenant keeps working" "200" "$(search "$EVE_KEY" acme-shared)"
client "$WORK/portal.key" tenants put acme --resume >/dev/null 2>&1
check_eq "resumed, its keys work again"      "200" "$(search "$ANA_KEY" acme-docs)"

section "rate limits per key and per tenant"
# limit_of <key> <path> <label or ''> — the write rate in a listing's limits, of one key or the tenant.
limit_of() {
    body "$1" "$BASE$2" | python3 -I -c 'import json,sys
view = json.load(sys.stdin)
if sys.argv[1]:
    view = next(k for k in view["keys"] if k["label"] == sys.argv[1])
print((view.get("limits") or {}).get("write_documents_per_minute"))' "$3"
}
python3 -I -c 'print("id,t"); [print(f"r{i},row {i}") for i in range(1000)]' > "$WORK/rows.csv"
client "$WORK/portal.key" keys create --role maintainer --label loader@company.com --indexes docs-rated \
    --write-documents-per-minute 24000 --write-burst 400 --key-out "$WORK/loader.key" 2>/dev/null
LOADER_KEY="$(cat "$WORK/loader.key" 2>/dev/null)"
check_eq "a key is minted with its own rate"  "24000" "$(limit_of "$PORTAL_KEY" /_keys loader@company.com)"
# 1,000 rows in one request, past a burst of 400: refused part-way, resumed after each wait.
if client "$WORK/loader.key" data load docs-rated "$WORK/rows.csv" --batch-size 1000 >"$WORK/load.out" 2>&1; then
    pass "a load past its key's burst waits and finishes"
else
    fail "a load past its key's burst waits and finishes" "$(tail -5 "$WORK/load.out")"
fi
rows=""
for _ in $(seq 1 40); do
    rows="$(body "$LOADER_KEY" -X POST "$BASE/api/docs-rated/search" -H "$json" -d '{"query":"*"}' | field total_hits 2>/dev/null)"
    [ "$rows" = "1000" ] && break
    sleep 0.25
done
check_eq "every row is in the index, once"   "1000" "$rows"
client "$WORK/portal.key" tenants put acme --write-documents-per-minute 6000 --write-burst 1000 >/dev/null 2>&1
check_eq "a tenant's shared allowance is set" "6000" "$(limit_of "$PORTAL_KEY" /_tenants/acme '')"
check_eq "its administrator divides it"      "200" \
    "$(code "$ACME_ADMIN_KEY" -X PATCH "$BASE/_tenants/acme/keys/$ANA_ID" -H "$json" -d '{"limits":{"write_documents_per_minute":600}}')"
check_eq "and gives no key more"             "403" \
    "$(code "$ACME_ADMIN_KEY" -X PATCH "$BASE/_tenants/acme/keys/$ANA_ID" -H "$json" -d '{"limits":{"write_documents_per_minute":60000}}')"
check_eq "nor raises the tenant's"           "403" \
    "$(code "$ACME_ADMIN_KEY" -X PUT "$BASE/_tenants/acme" -H "$json" -d '{"limits":{"write_documents_per_minute":60000}}')"
check_eq "a key within it still writes"      "200" "$(write_doc "$ANA_KEY" acme-docs 7 z)"
client "$WORK/acme-admin.key" tenants update-key acme "$ANA_ID" --no-limits >/dev/null 2>&1
check_eq "a key returns to the defaults"     "None" "$(limit_of "$PORTAL_KEY" /_tenants/acme ana@acme.com)"
client "$WORK/portal.key" tenants put acme --no-limits >/dev/null 2>&1
check_eq "and the shared allowance is removed" "None" "$(limit_of "$PORTAL_KEY" /_tenants/acme '')"

section "revocation"
client "$WORK/portal.key" keys revoke "$JANE_ID" >/dev/null 2>&1
check_eq "a revoked key is refused at once" "401" "$(search "$JANE_KEY" docs-public)"
check_eq "the other keys keep working"      "200" "$(search "$EVE_KEY" acme-shared)"

section "restart"
stop_server "$SERVER_PID"
if start_node; then pass "the node restarts on the files it wrote"; else fail "the node restarts on the files it wrote" "$(tail -20 "$WORK/server.log")"; fi
check_eq "ana's tenant key survives"    "200" "$(search "$ANA_KEY" acme-docs)"
check_eq "eve's key survives"           "200" "$(search "$EVE_KEY" acme-shared)"
check_eq "the hand-written key survives" "200" "$(search "$HAND_KEY" docs-public)"
check_eq "the group survives"           "200" "$(search "$IVA_KEY" bulletin_it)"
check_eq "the adopted owner survives"   "publisher" "$(owner_of bulletin_it)"
check_eq "the tenant's administrator survives" "200" "$(code "$ACME_ADMIN_KEY" "$BASE/_tenants/acme")"
check_eq "released, its last index"    "200" "$(code "$PORTAL_KEY" -X DELETE "$BASE/_tenants/publisher/indexes/bulletin_it")"
check_eq "the tenant is deleted"        "204" "$(code "$PORTAL_KEY" -X DELETE "$BASE/_tenants/publisher")"
check_eq "and the index stays"          "200" "$(search "$IVA_KEY" bulletin_it)"
check_eq "jane stays revoked"           "401" "$(search "$JANE_KEY" docs-public)"
# Minted for docs-public, changed to docs-*: an index it could not reach before is now absent
# (404), not refused (403).
check_eq "ann's changed scope survives"  "404" "$(search "$ANN_KEY" docs-later)"
check_eq "a suspended key stays suspended" "403" "$(search "$TEMP_KEY" docs-public)"
check_eq "a key's own rate survives"     "24000" "$(limit_of "$PORTAL_KEY" /_keys loader@company.com)"

section "no minted key is written down"
leaked=""
for key in "$JANE_KEY" "$AGENT_KEY" "$ANA_KEY" "$EVE_KEY" "$IVA_KEY" "$KEEPER_KEY" "$ACME_ADMIN_KEY" "$BO_KEY" "$TEMP_KEY" "$LOADER_KEY"; do
    if grep -rqF "$key" "$WORK/server.log" "$WORK/keys.d" "$WORK/node.toml"; then leaked="yes"; fi
done
if [ -z "$leaked" ]; then
    pass "no minted key in the log, the managed files or the config"
else
    fail "no minted key in the log, the managed files or the config"
fi

summary
