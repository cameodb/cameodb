//! Authorization at the HTTP ingress: who may call which route.
//!
//! The split from [`crate::auth`] is deliberate. That module answers *who you are* — key
//! format, digests, roles, the key ring. This one answers *what you may do*, and it is the
//! only place that answer is computed: one table, one middleware, in front of the router.
//!
//! **Deny by default.** [`classify`] maps a (method, path) pair to a requirement, and a path
//! it does not recognise requires a key like everything else. A handler cannot forget to
//! check, because no handler checks — a request that reaches one has already been cleared.
//!
//! Two consequences of running before routing, both accepted on purpose:
//!
//! - An unknown path answers **401 without a key and 404 with one**. Path-existence probing
//!   therefore tells an anonymous caller nothing, which is worth more than the tidiness of a
//!   404 for everyone.
//! - A rejected request is refused before its body is read, so hyper drops the connection
//!   rather than reusing it. The alternative is buffering the body of requests that were
//!   never going to be served, which is the thing an unauthenticated flood wants.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tracing::{debug, warn};

use cameodb_mcp::{McpAuthz, McpAuthzRef, McpCapability};

use crate::audit::{AuditRecord, AuditSink};
use crate::auth::{Capability, KeyEntry, KeyReloader, KeyRing, KeyStanding};
use crate::http_server::validate_index_name;
use crate::ratelimit::Caller;

/// What the gate needs: the keys it checks against, and the trail it writes to.
///
/// One struct rather than two pieces of middleware state because both are read on the same
/// request and neither is useful without the other — the trail's whole content is what the
/// key ring decided.
#[derive(Clone)]
pub struct GateState {
    /// The keys requests are decided against, behind a handle that
    /// `POST /_admin/keys/reload` and SIGHUP can swap — so what is read here is the ring as
    /// of *this* request, not the ring as of boot.
    pub keyring: Arc<KeyReloader>,
    pub audit: Arc<AuditSink>,
    /// The node's OAuth server, when `[security.oauth]` is on: what verifies a `cameo_at1_`
    /// bearer on `/mcp`, and what the `401` there points a client to.
    pub oauth: Option<Arc<crate::oauth::OAuth>>,
}

/// What a route requires of its caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Answerable without a key. Presenting one is still honored — `/_cluster/health`
    /// returns more to a caller it can identify.
    Public,
    /// Needs this capability. The pattern's `{index}` segment, if it has one, is checked
    /// against the caller's index scope.
    Needs(Capability),
    /// The MCP endpoint: `Read` at the door, and per-tool checks inside it.
    ///
    /// A single JSON-RPC path cannot be classified per operation from the outside, so the
    /// capability a tool needs and the index it names are decided in the dispatcher, from
    /// the identity this middleware attaches. Everything below the door is
    /// [`cameodb_mcp::tool_capability`] and [`McpAuthz`].
    Mcp,
}

/// One row of the route table.
struct RouteRule {
    method: &'static str,
    /// Path pattern. `{index}` matches exactly one segment and marks the route as
    /// index-scoped — there is no separate flag to fall out of step with the pattern.
    pattern: &'static str,
    access: Access,
}

const fn rule(method: &'static str, pattern: &'static str, access: Access) -> RouteRule {
    RouteRule {
        method,
        pattern,
        access,
    }
}

/// Every route this server serves, and what it requires.
///
/// Transcribed from `create_router` and guarded by `every_mounted_route_is_classified`
/// below, which reads the router's own source. A hand-maintained matrix cannot promise that
/// a new route arrives classified; a test that fails the build can.
#[rustfmt::skip]
const ROUTES: &[RouteRule] = &[
    // Liveness. Public so a load balancer needs no credential, but the body it gets back is
    // the minimal one — see `health_handler`.
    rule("GET",    "/_cluster/health",                  Access::Public),

    // Panic seam for the panic-isolation smoke test. Mounted only under the `fault-injection`
    // feature, absent from every shipped binary; classified here either way so the route table
    // stays complete and `every_mounted_route_is_classified` sees a row for it.
    rule("GET",    "/__fault/panic",                    Access::Public),

    // Read
    rule("POST",   "/api/{index}/search",               Access::Needs(Capability::Read)),
    rule("POST",   "/api/{index}/search/stream",        Access::Needs(Capability::Read)),
    rule("GET",    "/api/{index}/_config",              Access::Needs(Capability::Read)),
    rule("GET",    "/_indexes",                         Access::Needs(Capability::Read)),
    rule("GET",    "/_cluster/_indexes",                Access::Needs(Capability::Read)),

    // Write
    rule("PUT",    "/api/{index}/document",             Access::Needs(Capability::Write)),
    // Deleting a document needs `Write`, not a capability of its own: a key that can write can
    // already overwrite any document with anything, so withholding removal protects nothing.
    rule("DELETE", "/api/{index}/document",             Access::Needs(Capability::Write)),
    rule("POST",   "/api/{index}/document/stream",      Access::Needs(Capability::Write)),
    rule("POST",   "/api/{index}/_bulk",                Access::Needs(Capability::Write)),
    rule("POST",   "/api/{index}/_bulk/delete",         Access::Needs(Capability::Write)),
    rule("POST",   "/api/{index}/delete",               Access::Needs(Capability::Write)),

    // Index administration
    rule("PUT",    "/api/{index}/_config",              Access::Needs(Capability::IndexAdmin)),
    rule("PATCH",  "/api/{index}/_schema",              Access::Needs(Capability::IndexAdmin)),
    rule("DELETE", "/api/{index}",                      Access::Needs(Capability::IndexAdmin)),

    // Node administration. Mounted only when `admin_enabled`; classified either way, so
    // turning the API back on cannot turn it on unguarded.
    rule("GET",    "/_admin/memory",                    Access::Needs(Capability::NodeAdmin)),
    rule("POST",   "/_admin/memory/purge",              Access::Needs(Capability::NodeAdmin)),
    rule("GET",    "/_admin/workers",                   Access::Needs(Capability::NodeAdmin)),
    // Reading the audit trail is itself an audited, node-admin action: the log of who read
    // what is exactly the thing a compromised key would want to read, and then edit.
    rule("GET",    "/_admin/audit",                     Access::Needs(Capability::NodeAdmin)),
    // The key ring this table is enforced by, swapped from disk. Node-admin not because it
    // changes keys — it cannot, the config file stays the source of truth — but because it
    // decides when revocation takes effect.
    rule("POST",   "/_admin/keys/reload",               Access::Needs(Capability::NodeAdmin)),
    rule("POST",   "/_admin/index/{index}/commit",      Access::Needs(Capability::NodeAdmin)),
    rule("POST",   "/_admin/index/{index}/merge",       Access::Needs(Capability::NodeAdmin)),
    rule("POST",   "/_admin/index/{index}/evict-writer",Access::Needs(Capability::NodeAdmin)),

    // What an MCP client is told: the node's guidance, whatever index a caller may read.
    rule("GET",    "/_mcp/texts",                       Access::Needs(Capability::NodeAdmin)),
    rule("GET",    "/_mcp/texts/{name}",                Access::Needs(Capability::NodeAdmin)),
    rule("PUT",    "/_mcp/texts/{name}",                Access::Needs(Capability::NodeAdmin)),
    rule("DELETE", "/_mcp/texts/{name}",                Access::Needs(Capability::NodeAdmin)),
    // And what it is answered with when its call does not say, for all indexes or one.
    rule("GET",    "/_mcp/shapes",                      Access::Needs(Capability::NodeAdmin)),
    rule("GET",    "/_mcp/shapes/{name}",               Access::Needs(Capability::NodeAdmin)),
    rule("PUT",    "/_mcp/shapes/{name}",               Access::Needs(Capability::NodeAdmin)),
    rule("DELETE", "/_mcp/shapes/{name}",               Access::Needs(Capability::NodeAdmin)),

    // Keys, with no tenant or in one. Outside `/_admin`, which the `external` profile
    // unmounts: a provisioning service manages keys on exactly the nodes that face the
    // internet. Which tenants a key may manage is `allowed_tenants`, checked by the handler.
    rule("GET",    "/_keys",                            Access::Needs(Capability::KeyManage)),
    rule("POST",   "/_keys",                            Access::Needs(Capability::KeyManage)),
    rule("PATCH",  "/_keys/{key_id}",                   Access::Needs(Capability::KeyManage)),
    rule("DELETE", "/_keys/{key_id}",                   Access::Needs(Capability::KeyManage)),
    rule("GET",    "/_tenants",                         Access::Needs(Capability::KeyManage)),
    rule("GET",    "/_tenants/{tenant}",                Access::Needs(Capability::KeyManage)),
    rule("PUT",    "/_tenants/{tenant}",                Access::Needs(Capability::KeyManage)),
    rule("DELETE", "/_tenants/{tenant}",                Access::Needs(Capability::KeyManage)),
    rule("POST",   "/_tenants/{tenant}/keys",           Access::Needs(Capability::KeyManage)),
    rule("PATCH",  "/_tenants/{tenant}/keys/{key_id}",  Access::Needs(Capability::KeyManage)),
    rule("DELETE", "/_tenants/{tenant}/keys/{key_id}",  Access::Needs(Capability::KeyManage)),
    rule("PUT",    "/_tenants/{tenant}/indexes/{index}", Access::Needs(Capability::KeyManage)),
    rule("DELETE", "/_tenants/{tenant}/indexes/{index}", Access::Needs(Capability::KeyManage)),
    rule("GET",    "/_groups",                          Access::Needs(Capability::KeyManage)),
    rule("GET",    "/_groups/{group}",                  Access::Needs(Capability::KeyManage)),
    rule("PUT",    "/_groups/{group}",                  Access::Needs(Capability::KeyManage)),
    rule("DELETE", "/_groups/{group}",                  Access::Needs(Capability::KeyManage)),

    // MCP. Streamable HTTP uses one path for all three verbs; the GET (SSE stream) and
    // DELETE (end session) are gated too, not only the POST that carries the payload.
    rule("POST",   "/mcp",                              Access::Mcp),
    rule("GET",    "/mcp",                              Access::Mcp),
    rule("DELETE", "/mcp",                              Access::Mcp),
    rule("GET",    "/mcp/sse",                          Access::Mcp),
    rule("POST",   "/mcp/sse",                          Access::Mcp),
    rule("POST",   "/mcp/messages",                     Access::Mcp),

    // Studio's files, the same on every node. Mounted only when Studio is on. Public because a
    // browser opens a page before anyone can give it a key; everything the page then asks for is
    // asked of the routes above, with the key its user pastes.
    rule("GET",    "/",                                 Access::Public),
    rule("GET",    "/studio",                           Access::Public),
    rule("GET",    "/studio/",                          Access::Public),
    rule("GET",    "/studio/{file}",                    Access::Public),
    rule("GET",    "/studio-builtin",                   Access::Public),
    rule("GET",    "/studio-builtin/",                  Access::Public),
    rule("GET",    "/studio-builtin/{file}",            Access::Public),
    // Changing them is a node-admin's: a script put there runs in the browser of everyone who
    // opens Studio, with the key they paste.
    rule("GET",    "/_studio/files",                    Access::Needs(Capability::NodeAdmin)),
    rule("PUT",    "/_studio/files",                    Access::Needs(Capability::NodeAdmin)),
    rule("DELETE", "/_studio/files",                    Access::Needs(Capability::NodeAdmin)),

    // OAuth for MCP clients (T1). Mounted only when `[security.oauth]` is on. Public because a
    // client reaches them before it holds anything: discovery and registration hand out
    // nothing a caller could use, the approval page checks the key it is given, and the token
    // endpoint takes only what this node's secret signed.
    rule("GET",    "/.well-known/oauth-protected-resource",     Access::Public),
    rule("GET",    "/.well-known/oauth-protected-resource/mcp", Access::Public),
    rule("GET",    "/.well-known/oauth-authorization-server",   Access::Public),
    rule("POST",   "/oauth/register",                   Access::Public),
    rule("GET",    "/oauth/authorize",                  Access::Public),
    rule("POST",   "/oauth/authorize",                  Access::Public),
    rule("POST",   "/oauth/token",                      Access::Public),
];

/// A classified request: what it needs, and which index it names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classified<'a> {
    pub access: Access,
    /// The `{index}` segment, when the matched pattern has one.
    pub index: Option<&'a str>,
}

/// Trailing slashes are stripped before matching, so `/mcp/` and `/mcp` classify alike.
/// Normalising can only make a path match a rule it otherwise would not, never the reverse,
/// so it cannot open a hole — an unroutable variant simply gets its 404 after authenticating
/// rather than before.
fn normalize(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

/// Match a request against the route table.
///
/// `None` means no route claims it, which is a deny, not a pass.
///
/// A `HEAD` is classified as the `GET` it is: axum serves it with the route's `GET` handler and
/// drops only the body, so the status and the headers still answer what that handler did.
pub fn classify<'a>(method: &str, path: &'a str) -> Option<Classified<'a>> {
    let method = if method == "HEAD" { "GET" } else { method };
    let path = normalize(path);
    for rule in ROUTES {
        if rule.method != method {
            continue;
        }
        if let Some(index) = match_pattern(rule.pattern, path) {
            return Some(Classified {
                access: rule.access,
                index,
            });
        }
    }
    None
}

/// `Some(index)` when `path` matches `pattern`; the inner `Option` is the `{index}` segment.
/// Any other `{…}` segment matches one non-empty path segment and is not an index.
fn match_pattern<'a>(pattern: &str, path: &'a str) -> Option<Option<&'a str>> {
    let mut pattern_segments = pattern.split('/');
    let mut path_segments = path.split('/');
    let mut index = None;

    loop {
        match (pattern_segments.next(), path_segments.next()) {
            (None, None) => return Some(index),
            (Some(expected), Some(actual)) => {
                if expected == "{index}" {
                    if actual.is_empty() {
                        return None;
                    }
                    index = Some(actual);
                } else if expected.starts_with('{') {
                    if actual.is_empty() {
                        return None;
                    }
                } else if expected != actual {
                    return None;
                }
            }
            _ => return None,
        }
    }
}

/// Who the caller is, as decided by the middleware and read by handlers.
///
/// Carried as a request extension rather than looked up again, so there is exactly one
/// place a request's identity is established.
#[derive(Debug, Clone)]
pub enum Authz {
    /// `[security] enabled = false`. No identity exists and nothing was checked.
    Disabled,
    /// Reached a public route without presenting a key.
    Anonymous,
    /// Authenticated as this key.
    Key(Arc<KeyEntry>),
}

impl Authz {
    /// True when the caller is either identified or on a node that does not identify anyone.
    ///
    /// The question handlers actually ask: "may this response say more than the minimum?"
    pub fn is_identified(&self) -> bool {
        !matches!(self, Authz::Anonymous)
    }

    /// The `key_id` to attribute an action to, if there is one.
    pub fn key_id(&self) -> Option<String> {
        match self {
            Authz::Key(entry) => Some(entry.key_id()),
            _ => None,
        }
    }

    /// The tenant whose budget this caller spends, if their key names one.
    ///
    /// `None` for an anonymous caller, for a node with authentication off, and for any key
    /// whose stanza has no `tenant` — all of which spend against no budget.
    pub fn tenant(&self) -> Option<&str> {
        match self {
            Authz::Key(entry) => entry.tenant(),
            _ => None,
        }
    }

    /// Everything about the caller the audit trail is allowed to keep.
    ///
    /// Empty for `Disabled` and `Anonymous`, which is the honest answer: on a node that
    /// identifies nobody, a record claiming an identity would be a fiction.
    fn identity(&self) -> Identity {
        match self {
            Authz::Key(entry) => Identity::of(entry),
            _ => Identity::default(),
        }
    }
}

/// The same identity, in the vocabulary the mcp crate understands.
///
/// `/mcp` is one path, so the middleware can only check `Read` at the door; which tool and
/// which index are visible solely to the dispatcher. This is the one place the two
/// capability vocabularies meet, which is why the mapping is exhaustive rather than a
/// catch-all — a capability added to either side has to be mapped here to compile.
impl McpAuthz for Authz {
    fn key_id(&self) -> Option<String> {
        Authz::key_id(self)
    }

    fn allows_index(&self, index: &str) -> bool {
        match self {
            Authz::Disabled => true,
            // The MCP door requires `Read`, so an anonymous caller never gets here. Denying
            // anyway costs nothing and means the guarantee does not depend on that argument
            // staying true.
            Authz::Anonymous => false,
            Authz::Key(entry) => entry.allows_index(index),
        }
    }

    fn label(&self) -> Option<String> {
        match self {
            Authz::Key(entry) => Some(entry.label().to_string()),
            _ => None,
        }
    }

    fn role(&self) -> Option<String> {
        match self {
            Authz::Key(entry) => Some(entry.role().to_string()),
            _ => None,
        }
    }

    fn has(&self, capability: McpCapability) -> bool {
        let capability = translate(capability);
        match self {
            // Auth off: nothing to enforce.
            Authz::Disabled => true,
            Authz::Anonymous => false,
            Authz::Key(entry) => entry.has(capability),
        }
    }

    /// The per-index answer, which is the one every index-naming tool asks.
    ///
    /// Without this the trait's default would answer from [`McpAuthz::has`], and a key
    /// restricted to read-only on one index would still write to it through `/mcp` — the HTTP
    /// gate enforcing a subtraction the tool dispatcher could not see.
    fn has_on(&self, capability: McpCapability, index: &str) -> bool {
        let capability = translate(capability);
        match self {
            Authz::Disabled => true,
            Authz::Anonymous => false,
            Authz::Key(entry) => entry.has_on(capability, index),
        }
    }
}

/// The one place the two capability vocabularies meet.
///
/// Exhaustive rather than a catch-all so a capability added to either side has to be mapped
/// here to compile.
fn translate(capability: McpCapability) -> Capability {
    match capability {
        McpCapability::Read => Capability::Read,
        McpCapability::Write => Capability::Write,
        McpCapability::IndexAdmin => Capability::IndexAdmin,
        McpCapability::NodeAdmin => Capability::NodeAdmin,
    }
}

/// An MCP caller: who they are, and where they connected from.
///
/// The address is here rather than on [`Authz`] because only one consumer needs it — the rate
/// limiter, deciding which bucket an *unidentified* caller is metered in. `/mcp` is a single
/// JSON-RPC path, so the dispatcher below it sees nothing but the identity handle the gate
/// attached; anything it must know has to travel inside that handle. Every other method
/// delegates, so identity itself has exactly one definition.
struct McpCaller {
    authz: Authz,
    peer: Option<std::net::IpAddr>,
    /// Admitted on an OAuth token, which grants `read` alone whatever the key's role: a tool
    /// that needs more is refused even when the key behind the token holds it.
    read_only: bool,
}

impl McpAuthz for McpCaller {
    fn key_id(&self) -> Option<String> {
        McpAuthz::key_id(&self.authz)
    }

    fn allows_index(&self, index: &str) -> bool {
        McpAuthz::allows_index(&self.authz, index)
    }

    fn label(&self) -> Option<String> {
        McpAuthz::label(&self.authz)
    }

    fn role(&self) -> Option<String> {
        McpAuthz::role(&self.authz)
    }

    fn has(&self, capability: McpCapability) -> bool {
        (!self.read_only || capability == McpCapability::Read)
            && McpAuthz::has(&self.authz, capability)
    }

    fn has_on(&self, capability: McpCapability, index: &str) -> bool {
        (!self.read_only || capability == McpCapability::Read)
            && McpAuthz::has_on(&self.authz, capability, index)
    }

    fn peer_addr(&self) -> Option<std::net::IpAddr> {
        self.peer
    }
}

/// Remove indexes the caller may not see from a listing response, in place.
///
/// Named access is refused by [`decide`] before a handler runs; this is the other half —
/// enumeration. Without it a key scoped to one index still learns every index name, and the
/// names alone (`payroll`, `incidents-2026`) are worth having.
///
/// The two listing shapes differ: `/_indexes` names an entry `name`, the MCP catalog names
/// it `index`. Both are accepted, and an entry with **neither** is dropped — a listing whose
/// shape has changed underneath this function must lose entries, not leak them.
pub fn filter_index_listing(value: &mut serde_json::Value, authz: &Authz) {
    match authz {
        // Nothing to enforce: no key means no scope.
        Authz::Disabled => {}
        // Deny, not "unrestricted". No listing route is `Public`, so this is unreachable
        // today — which is exactly why it must not be the permissive branch. The day one is
        // made public, an anonymous caller gets an empty list rather than the catalogue.
        Authz::Anonymous => retain_indexes(value, &|_| false),
        // A key with no scope too: it reaches no system index.
        Authz::Key(entry) => retain_indexes(value, &|index| entry.allows_index(index)),
    }
}

/// The same filtering for an MCP caller.
///
/// Two entry points rather than one because the two sides carry identity in different types:
/// HTTP handlers hold an [`Authz`], the MCP backend holds the trait object the mcp crate
/// gave it. Both narrow to the same predicate over the same response shapes.
pub fn retain_visible_indexes(value: &mut serde_json::Value, authz: &dyn McpAuthz) {
    retain_indexes(value, &|index| authz.allows_index(index));
}

fn retain_indexes(value: &mut serde_json::Value, allowed: &dyn Fn(&str) -> bool) {
    let Some(object) = value.as_object_mut() else {
        return;
    };

    if let Some(indexes) = object.get_mut("indexes").and_then(|v| v.as_array_mut()) {
        indexes.retain(|item| entry_index_name(item).is_some_and(allowed));
        let remaining = indexes.len();
        // The count has to follow the list. A response saying "4 indexes" above a list of
        // one is both wrong and a disclosure of the number withheld.
        if object.contains_key("total_indexes") {
            object.insert("total_indexes".to_string(), remaining.into());
        }
    }

    // The cluster listing repeats the names under each node, with its own count.
    if let Some(nodes) = object.get_mut("nodes").and_then(|v| v.as_array_mut()) {
        for node in nodes.iter_mut() {
            retain_indexes(node, allowed);
        }
    }
}

fn entry_index_name(item: &serde_json::Value) -> Option<&str> {
    item.get("name")
        .or_else(|| item.get("index"))
        .and_then(|value| value.as_str())
}

/// A refusal, rendered the way the rest of the API renders errors.
#[derive(Debug)]
struct Refusal {
    status: StatusCode,
    error: &'static str,
    message: String,
    /// Who was turned away, when that is known.
    ///
    /// A 403 has a valid key behind it, and *that* is the refusal worth attributing — "this
    /// key reached for an index it does not hold" is the shape of both a misconfiguration
    /// and a compromised credential. A 401 has no identity by definition, so this is `None`
    /// and the audit trail counts it rather than naming it.
    identity: Option<Identity>,
    /// A bearer was presented and refused, as against none presented: RFC 6750's
    /// `error="invalid_token"`, which tells an OAuth client to refresh rather than start over.
    invalid_token: bool,
}

/// The attributable part of a caller, copied out of the key entry.
///
/// Owned strings rather than a borrow of the entry: it outlives the decision, travelling
/// into a refusal and then into an audit record.
#[derive(Debug, Clone, Default)]
struct Identity {
    key_id: Option<String>,
    label: Option<String>,
    role: Option<String>,
}

impl Identity {
    fn of(entry: &KeyEntry) -> Self {
        Self {
            key_id: Some(entry.key_id()),
            label: Some(entry.label().to_string()),
            role: Some(entry.role().to_string()),
        }
    }
}

impl Refusal {
    fn unauthorized(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            error: "Unauthorized",
            message: message.into(),
            identity: None,
            invalid_token: false,
        }
    }

    fn invalid_token(message: impl Into<String>) -> Self {
        Self {
            invalid_token: true,
            ..Self::unauthorized(message)
        }
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            error: "Forbidden",
            message: message.into(),
            identity: None,
            invalid_token: false,
        }
    }

    fn by(mut self, entry: &KeyEntry) -> Self {
        self.identity = Some(Identity::of(entry));
        self
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let body = Json(serde_json::json!({
            "error": self.error,
            "message": self.message,
        }));
        if self.status == StatusCode::UNAUTHORIZED {
            // Names the scheme, so a client knows what to send rather than guessing.
            (
                self.status,
                [(
                    header::WWW_AUTHENTICATE,
                    challenge(self.invalid_token, None),
                )],
                body,
            )
                .into_response()
        } else {
            (self.status, body).into_response()
        }
    }
}

/// The `WWW-Authenticate` value of a `401`: the scheme, and on `/mcp` of a node that issues
/// tokens, where a client learns how to get one (RFC 9728 §5.1).
fn challenge(invalid_token: bool, resource_metadata: Option<&str>) -> axum::http::HeaderValue {
    let mut value = String::from("Bearer realm=\"cameodb\"");
    if let Some(url) = resource_metadata {
        value.push_str(&format!(", resource_metadata=\"{url}\""));
    }
    if invalid_token {
        value.push_str(", error=\"invalid_token\"");
    }
    // The URL is the configured issuer, already checked to be a plain origin; a value that
    // still would not make a header falls back to the challenge without it.
    axum::http::HeaderValue::from_str(&value)
        .unwrap_or_else(|_| axum::http::HeaderValue::from_static("Bearer realm=\"cameodb\""))
}

/// Extract the token from `Authorization: Bearer <key>`.
///
/// Header only. A key in a query parameter lands in access logs, browser history, and
/// `Referer` headers on every outbound link, so there is deliberately no way to send one.
fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim())
        .filter(|token| !token.is_empty())
}

/// How many unauthenticated requests have been refused since startup.
///
/// Process-wide rather than threaded through the middleware state: there is one ingress per
/// process, and the thing being bounded is log volume, which is also process-wide.
static UNAUTHENTICATED_REFUSALS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Whether the `n`th refusal gets a line of its own.
///
/// An unauthenticated request is cheap to send and, until now, wrote a `warn!` each time —
/// so anyone who could reach the port could fill the disk with a loop. Logging the first few,
/// then powers of two, then every hundred thousand keeps the signal (something is probing)
/// and drops the volume: a million attempts produce about thirty lines instead of a million.
/// The periodic floor exists because powers of two alone go silent for ever-longer stretches
/// — at a billion the next one is a billion away.
///
/// Only the *unauthenticated* refusals are thinned. A 403 needs a valid key first, so its
/// volume is bounded by someone who already holds credentials — which is precisely the event
/// worth keeping one line per.
fn should_log_refusal(n: u64) -> bool {
    n <= 3 || n.is_power_of_two() || n.is_multiple_of(100_000)
}

/// Count a refusal and report the running total when this one is worth a line.
fn note_unauthenticated_refusal() -> Option<u64> {
    let count = UNAUTHENTICATED_REFUSALS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    should_log_refusal(count).then_some(count)
}

/// What the gate admitted: the caller, and the OAuth client acting for them, if one is.
struct Admitted {
    authz: Authz,
    /// Set when the bearer was an OAuth access token: the client it was issued to, by hash.
    /// Such a caller holds `read` alone, whatever its key's role.
    oauth_client: Option<String>,
}

/// [`decide_with`] for a node that issues no OAuth tokens: what every test of the key path asks.
#[cfg(test)]
fn decide(
    keyring: &KeyRing,
    method: &str,
    path: &str,
    headers: &HeaderMap,
) -> Result<Authz, Refusal> {
    decide_with(keyring, None, method, path, headers).map(|admitted| admitted.authz)
}

/// Decide a single request. Split out from the layer so it is testable without a server.
fn decide_with(
    keyring: &KeyRing,
    oauth: Option<&crate::oauth::OAuth>,
    method: &str,
    path: &str,
    headers: &HeaderMap,
) -> Result<Admitted, Refusal> {
    let admit = |authz: Authz| Admitted {
        authz,
        oauth_client: None,
    };
    if !keyring.enabled() {
        return Ok(admit(Authz::Disabled));
    }

    let classified = classify(method, path);

    let Some(token) = bearer_token(headers) else {
        // Nothing presented. Public routes are answerable; everything else — including
        // paths that do not exist — is refused without revealing which is which.
        return match classified.as_ref().map(|c| c.access) {
            Some(Access::Public) => Ok(admit(Authz::Anonymous)),
            _ => {
                if let Some(total) = note_unauthenticated_refusal() {
                    warn!(
                        %method, %path, refused_so_far = total,
                        "auth: refused a request carrying no API key"
                    );
                }
                Err(Refusal::unauthorized(
                    "this endpoint requires an API key: Authorization: Bearer <key>",
                ))
            }
        };
    };

    // An OAuth access token, on a node that issues them. Only `/mcp` takes one: it is what the
    // token's audience names, and REST callers have keys.
    let (entry, oauth_client) = if let Some(oauth) = oauth
        && token.starts_with(crate::oauth::ACCESS_PREFIX)
    {
        if !matches!(classified.as_ref().map(|c| c.access), Some(Access::Mcp)) {
            return Err(Refusal::invalid_token(
                "an OAuth token is accepted on /mcp only; this endpoint takes an API key",
            ));
        }
        match oauth.verify_access(keyring, token) {
            Ok(grant) => (grant.entry, Some(grant.client)),
            Err(refusal) => {
                if let Some(total) = note_unauthenticated_refusal() {
                    warn!(
                        %method, %path, refused_so_far = total, reason = refusal.message(),
                        "auth: rejected an OAuth token"
                    );
                }
                return Err(Refusal::invalid_token(refusal.message()));
            }
        }
    } else {
        let Some(entry) = keyring.authenticate(token) else {
            if let Some(total) = note_unauthenticated_refusal() {
                warn!(
                    %method, %path, refused_so_far = total,
                    "auth: rejected an unrecognised API key"
                );
            }
            return Err(Refusal::invalid_token(
                "the API key presented is not recognised",
            ));
        };
        (entry, None)
    };
    // Recognised, and now asked whether it may be used at all (R11): a suspended key, or one
    // of a suspended tenant, is known and refused; an expired one is a credential no longer
    // valid. An OAuth token answers for the key it was minted from.
    let standing = entry.standing(chrono::Utc::now());
    if let Some(reason) = standing.refusal() {
        warn!(
            %method, %path, key_id = %entry.key_id(), label = %entry.label(),
            oauth = oauth_client.is_some(), "auth: {reason}"
        );
        // The 403s are attributed to the key; a 401 names no one, as everywhere.
        return Err(match standing {
            KeyStanding::Expired(_) => Refusal::invalid_token(reason),
            _ => Refusal::forbidden(reason).by(&entry),
        });
    }
    let admit = |entry: Arc<KeyEntry>| Admitted {
        authz: Authz::Key(entry),
        oauth_client: oauth_client.clone(),
    };

    // Authenticated. An unclassified path now falls through to the router, which answers
    // 404 — the caller has earned an honest answer about what exists.
    let Some(classified) = classified else {
        return Ok(admit(entry));
    };

    let required = match classified.access {
        Access::Public => return Ok(admit(entry)),
        Access::Needs(capability) => capability,
        Access::Mcp => Capability::Read,
    };

    if !entry.has(required) {
        warn!(
            key_id = %entry.key_id(), label = %entry.label(), role = %entry.role(),
            %method, %path, required = required.as_str(),
            "auth: refused, role does not hold the required capability"
        );
        return Err(Refusal::forbidden(format!(
            "role '{}' does not hold the '{}' capability this endpoint requires",
            entry.role(),
            required.as_str()
        ))
        .by(&entry));
    }

    if let Some(index) = classified.index
        && !entry.allows_index(index)
    {
        // Named access gets an honest answer. Enumeration does not — `/_indexes` filters
        // rather than refusing, so a scoped key cannot map what it is not allowed to read.
        warn!(
            key_id = %entry.key_id(), label = %entry.label(),
            %method, %path, %index,
            "auth: refused, index is outside this key's scope"
        );
        return Err(
            Refusal::forbidden(format!("this key is not permitted on index '{}'", index))
                .by(&entry),
        );
    }

    // Per-index subtraction, checked after scope and separately from the capability check
    // above. The two refusals stay distinguishable on purpose: "your role cannot do this
    // anywhere" and "your role cannot do this *here*" are different answers, and an operator
    // debugging a key needs to know which one they got. Folding them into one check would
    // also mean a key with no overrides — nearly all of them — paying for a lookup it never
    // needs.
    if let Some(index) = classified.index
        && !entry.has_on(required, index)
    {
        if entry.shared_only(index) {
            warn!(
                key_id = %entry.key_id(), label = %entry.label(),
                %method, %path, %index, required = required.as_str(),
                "auth: refused, the index is a read share of this key's tenant"
            );
            return Err(Refusal::forbidden(format!(
                "index '{index}' is a read share of tenant '{}': its keys read it and change \
                 nothing ('{}' refused)",
                entry.tenant().unwrap_or_default(),
                required.as_str()
            ))
            .by(&entry));
        }
        let effective = entry.role_on(index);
        warn!(
            key_id = %entry.key_id(), label = %entry.label(), role = %entry.role(),
            %method, %path, %index, effective_role = effective.as_str(),
            required = required.as_str(),
            "auth: refused, a per-index override withholds the required capability"
        );
        return Err(Refusal::forbidden(format!(
            "this key is restricted to role '{}' on index '{}', which does not hold the \
             '{}' capability",
            effective.as_str(),
            index,
            required.as_str()
        ))
        .by(&entry));
    }

    Ok(admit(entry))
}

/// The authentication and authorization layer.
///
/// Placed inside CORS and outside the timeout, the concurrency guard, and both body limits.
/// Inside CORS so a browser preflight — which never carries `Authorization` — still gets its
/// headers; outside the rest so a flood of unauthenticated requests takes no concurrency
/// permit and has no body buffered on its behalf.
pub async fn authorize(State(gate): State<GateState>, mut req: Request, next: Next) -> Response {
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    // Read off the socket, not off a header. `X-Forwarded-For` is written by the client, so
    // a caller who could set what the audit log says about them could also set it to
    // somebody else — behind a proxy this records the proxy, which is at least true. The same
    // reasoning decides the rate limiter's bucket for a caller with no key: a header-derived
    // address would let one client mint as many buckets as it liked.
    //
    // Read unconditionally now. It used to be gathered only when the audit trail was on, and
    // the limiter needs it whether or not anything is being recorded — it is one extension
    // lookup either way.
    let peer_ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| info.0.ip());
    let peer = gate
        .audit
        .is_enabled()
        .then(|| peer_ip.map(|ip| ip.to_string()));
    match decide_with(
        &gate.keyring.current(),
        gate.oauth.as_deref(),
        &method,
        &path,
        req.headers(),
    ) {
        Ok(Admitted {
            authz,
            oauth_client,
        }) => {
            // Off at the default level, and the first thing worth turning on when an
            // operator asks who called what. The `key_id` is the whole point of minting one:
            // it ties a request to a key without the key appearing anywhere.
            debug!(
                key_id = ?authz.key_id(), oauth_client = ?oauth_client, %method, %path,
                "auth: authorized"
            );
            let classified = classify(&method, &path);
            // Every request that reaches a handler carries its identity, including the
            // anonymous and auth-disabled cases. A handler asking "who is this?" always gets
            // an answer, so none of them has to guess what a missing extension means.
            //
            // MCP needs the same identity behind a trait the mcp crate owns, since it cannot
            // see this one. Allocated only for the routes that can use it.
            if matches!(classified.as_ref().map(|c| c.access), Some(Access::Mcp)) {
                let handle: McpAuthzRef = Arc::new(McpCaller {
                    authz: authz.clone(),
                    peer: peer_ip,
                    read_only: oauth_client.is_some(),
                });
                req.extensions_mut().insert(handle);
            }
            let identity = authz.identity();
            let index = classified
                .as_ref()
                .and_then(|c| c.index)
                .map(str::to_string);
            let access = classified.map(|c| c.access);

            // One shared validator on every path that carries an `{index}` segment.
            // `PUT /_config` always had this check; now so does every write, search, and
            // admin route — a name with a space or a semicolon used to pass the auth layer
            // and reach the engine, which only blocked traversal.
            if let Some(ref name) = index
                && let Err(err) = validate_index_name(name)
            {
                let response = err.into_response();
                if gate.audit.is_enabled() {
                    let identified = identity.key_id.is_some();
                    let record = AuditRecord::http(&method, &path)
                        .with_identity(identity.key_id, identity.label, identity.role)
                        .with_peer(peer.flatten())
                        .with_index(index.clone())
                        .allowed(response.status().as_u16());
                    match rollup_name(access, true, identified) {
                        Some(event) => gate.audit.record_rolled(record.with_event(event)),
                        None => gate.audit.record(record),
                    }
                }
                return response;
            }

            // Who the rate limiter charges, settled in the one place that can see both the
            // key and the socket. A handler asking for it gets a decision rather than two
            // half-answers it would have to combine identically on every route.
            req.extensions_mut()
                .insert(Caller::of(authz.key_id(), peer_ip));
            req.extensions_mut().insert(authz);

            let response = next.run(req).await;

            // *After* the handler, so the record carries what actually happened rather than
            // only what was permitted. A 200 and a 500 on the same authorized route are
            // different facts, and only one of them means the caller got the data.
            if gate.audit.is_enabled() {
                let status = response.status().as_u16();
                let record = AuditRecord::http(&method, &path)
                    .with_identity(identity.key_id, identity.label, identity.role)
                    .with_peer(peer.flatten())
                    .with_index(index)
                    // A handler that knows more than the route does — the query text of a
                    // search — leaves it on the response for exactly this.
                    .with_query(
                        response
                            .extensions()
                            .get::<AuditedQuery>()
                            .map(|q| q.0.clone()),
                    );
                // Still rolled up as its route is: a key spending its write allowance is a
                // flood of 429s, and a rolled bucket is keyed by outcome, so the refusals are
                // counted apart from the writes that landed.
                let record = match response.extensions().get::<AuditedRefusal>() {
                    Some(refusal) => record.denied(status, refusal.0.clone()),
                    None => record.allowed(status),
                };
                match rollup_name(access, true, true) {
                    Some(event) => gate.audit.record_rolled(record.with_event(event)),
                    None => gate.audit.record(record),
                }
            }
            response
        }
        Err(refusal) => {
            // On `/mcp` of a node that issues tokens, the challenge says where to get one. Not
            // elsewhere: a REST caller sent to the OAuth flow would get a token REST refuses.
            let resource_metadata = gate
                .oauth
                .as_ref()
                .filter(|_| {
                    refusal.status == StatusCode::UNAUTHORIZED
                        && matches!(
                            classify(&method, &path).map(|c| c.access),
                            Some(Access::Mcp)
                        )
                })
                .map(|oauth| oauth.resource_metadata_url());
            let invalid_token = refusal.invalid_token;
            if gate.audit.is_enabled() {
                let identity = refusal.identity.clone().unwrap_or_default();
                let identified = identity.key_id.is_some();
                let index = classify(&method, &path)
                    .and_then(|c| c.index)
                    .map(str::to_string);
                let record = AuditRecord::http(&method, &path)
                    .with_identity(identity.key_id, identity.label, identity.role)
                    .with_peer(peer.flatten())
                    .with_index(index)
                    .denied(refusal.status.as_u16(), refusal.message.clone());
                match rollup_name(None, false, identified) {
                    Some(event) => gate.audit.record_rolled(record.with_event(event)),
                    None => gate.audit.record(record),
                }
            }
            let mut response = refusal.into_response();
            if let Some(url) = resource_metadata {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    challenge(invalid_token, Some(&url)),
                );
            }
            response
        }
    }
}

/// A search's query text, left on the response by the handler that parsed it.
///
/// The middleware is the only place a request becomes one audit record, and it cannot read
/// a body — by the time it runs again the handler has consumed it. Rather than add a second
/// emit point (and with it the chance of one request producing two lines, or none), a
/// handler with more to say attaches it here and the single record picks it up.
#[derive(Clone)]
pub struct AuditedQuery(pub String);

/// A handler's refusal of an authenticated request, left on the response for the audit record.
///
/// The key passed this layer, so the record used to say `allowed` for a request the rate
/// limiter (429) or a tenant quota or scope (403) then refused — against [`Outcome`]'s own
/// meaning, whether the action happened. The handler is the only one that knows the request was
/// refused rather than failed, so it says so here, with the reason the caller was given.
///
/// [`Outcome`]: crate::audit::Outcome
#[derive(Clone)]
pub struct AuditedRefusal(pub String);

/// Which events are counted rather than listed, and under what name.
///
/// `None` means "keep this one verbatim". The rule is a volume rule with a security
/// justification, not a preference:
///
/// - **Writes** are the bulk of a knowledge base's traffic by orders of magnitude. One line
///   each buries everything else; a per-key, per-index total answers "how much did this key
///   ingest into that index" without the firehose.
/// - **Public routes** are health checks. A load balancer polling once a second is not an
///   access to anybody's data and should not out-produce the events that are.
/// - **Unauthenticated refusals** are the one class an outsider controls the volume of, so
///   listing them individually hands a stranger the ability to fill the disk. This is the
///   same reasoning that already thins their `warn!` lines in [`should_log_refusal`].
///
/// Everything else — every read, every admin action, and every refusal of a *valid* key —
/// keeps its own line. Those are bounded by the number of credentials in circulation, which
/// is a number the operator chose.
fn rollup_name(access: Option<Access>, allowed: bool, identified: bool) -> Option<&'static str> {
    if !allowed {
        return (!identified).then_some("auth_denied_stats");
    }
    match access {
        Some(Access::Public) => Some("public_stats"),
        Some(Access::Needs(Capability::Write)) => Some("write_stats"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{ApiKey, ApiKeyConfig, Role, SecurityConfig};

    /// One `.route(…)` call: the path it mounts, and every method it answers.
    struct MountedRoute {
        path: String,
        /// Uppercased to match `RouteRule::method`. More than one where the call chains
        /// method routers, as `put(write).delete(remove)` does.
        methods: Vec<String>,
    }

    /// Every route `source` mounts, in the order they are mounted.
    ///
    /// The method is parsed, not just the path. A row in `ROUTES` authorizes a *pair*, and
    /// `classify` denies any pair it does not hold — so a check that only compared paths passed
    /// happily while a second method on an already-classified path went unclassified, and every
    /// request to it was refused authentication. Closed rather than open, but silent, and it is
    /// exactly the shape a new verb on an existing resource takes.
    fn mounted_routes(source: &str) -> Vec<MountedRoute> {
        const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

        let mut found = Vec::new();
        for fragment in source.split(".route(").skip(1) {
            // The call's own arguments, and nothing after it: `.route(` consumed one open
            // paren, so the call ends where the depth returns to zero. Without this bound a
            // fragment runs to the next `.route(` and picks up method names that belong to
            // whatever follows the last route in the chain.
            let mut depth = 1usize;
            let mut end = fragment.len();
            for (offset, ch) in fragment.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = offset;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let call = &fragment[..end];

            let trimmed = call.trim_start();
            // `.route(HEALTH_PATH, …)` names a constant rather than a literal. Resolved here
            // rather than special-cased in the test, so it is checked like any other route.
            let path = if let Some(rest) = trimmed.strip_prefix('"') {
                let Some(quote) = rest.find('"') else {
                    continue;
                };
                rest[..quote].to_string()
            } else if trimmed.starts_with("HEALTH_PATH") {
                crate::http_server::HEALTH_PATH.to_string()
            } else {
                // Left unparsed, which `every_route_call_is_accounted_for` turns into a failure
                // rather than a silent omission.
                continue;
            };

            // `post(handler)` and the chained `.get(handler)` of a method router both count,
            // which is how the MCP transport's three verbs on one path are seen. The boundary
            // check is what keeps a handler named `set_budget(` from reading as a `get`, and the
            // string-literal skip keeps a path like `"/post("` from being read as a `POST`.
            let mentions_method = |method: &str| {
                let needle = format!("{method}(");
                let mut in_string = false;
                for (at, ch) in call.char_indices() {
                    if ch == '"' {
                        in_string = !in_string;
                        continue;
                    }
                    if in_string {
                        continue;
                    }
                    if !call[at..].starts_with(&needle) {
                        continue;
                    }
                    if at == 0 {
                        return true;
                    }
                    let before = call[..at].chars().next_back().unwrap();
                    if !before.is_alphanumeric() && before != '_' {
                        return true;
                    }
                }
                false
            };

            let methods = METHODS
                .iter()
                .filter(|method| mentions_method(method))
                .map(|method| method.to_uppercase())
                .collect();

            found.push(MountedRoute { path, methods });
        }
        found
    }

    fn is_classified(method: &str, pattern: &str) -> bool {
        ROUTES
            .iter()
            .any(|rule| rule.method == method && rule.pattern == pattern)
    }

    #[test]
    fn every_mounted_route_is_classified() {
        // The guarantee the route table cannot make for itself: a route added to the router
        // without a row here fails the build instead of shipping open.
        let router_source = include_str!("http_server/routes.rs");
        let unclassified: Vec<String> = mounted_routes(router_source)
            .into_iter()
            .flat_map(|route| {
                route
                    .methods
                    .into_iter()
                    .map(move |method| (method, route.path.clone()))
                    .collect::<Vec<_>>()
            })
            .filter(|(method, path)| !is_classified(method, path))
            .map(|(method, path)| format!("{method} {path}"))
            .collect();
        assert!(
            unclassified.is_empty(),
            "these routes are mounted but have no row in ROUTES: {:?}",
            unclassified
        );
    }

    /// The check above is only a check while it parses every route the router mounts.
    ///
    /// A call whose path it cannot read, or whose method it cannot find, contributes nothing to
    /// the classification check and would take a whole route out of it. Both are failures here,
    /// so a route mounted in a shape this parser does not know about is reported rather than
    /// quietly skipped.
    #[test]
    fn every_route_call_is_accounted_for() {
        let router_source = include_str!("http_server/routes.rs");
        let mounted = mounted_routes(router_source);

        assert_eq!(
            mounted.len(),
            router_source.matches(".route(").count(),
            "a route is mounted through a path expression this test cannot read"
        );

        let methodless: Vec<&str> = mounted
            .iter()
            .filter(|route| route.methods.is_empty())
            .map(|route| route.path.as_str())
            .collect();
        assert!(
            methodless.is_empty(),
            "no HTTP method could be parsed for these routes: {:?}",
            methodless
        );
    }

    /// The guard above holds a route to a *pair*, not to a path.
    ///
    /// `classify` has always been method-sensitive — `method_is_part_of_the_classification`
    /// covers that — but the guard that proves every mounted route is classified compared paths
    /// alone, so a second verb on an already-classified path satisfied it while `classify`
    /// denied every request to it. This is the property that was missing: a row covers one verb,
    /// several rows can share a path, and a verb with no row of its own is not classified by its
    /// siblings.
    #[test]
    fn a_path_is_not_classified_for_a_method_it_has_no_row_for() {
        // Two verbs on one path, each classified by its own row.
        assert!(is_classified("GET", "/api/{index}/_config"));
        assert!(is_classified("PUT", "/api/{index}/_config"));

        // And a verb with no row, on paths that are otherwise well covered.
        assert!(!is_classified("TRACE", "/api/{index}/_config"));
        assert!(is_classified("PUT", "/api/{index}/document"));
        assert!(!is_classified("TRACE", "/api/{index}/document"));
    }

    /// A path literal or handler name that happens to contain a method-like substring must not
    /// create a phantom HTTP method. The previous boundary check already excluded identifiers, but
    /// strings such as `"/post("` and handler names such as `my_get(...)` could still misread.
    #[test]
    fn parser_does_not_misread_method_names_inside_paths_or_handlers() {
        let source = r#"
            Router::new()
                .route("/get(api", get(handler))
                .route("/post(it", post(my_get(post)))
                .route("/mixed", get(handler_one).post(handler_two))
        "#;
        let mounted = mounted_routes(source);
        let methods_for = |path: &str| -> std::collections::HashSet<&str> {
            mounted
                .iter()
                .find(|route| route.path == path)
                .map(|route| route.methods.iter().map(|m| m.as_str()).collect())
                .unwrap_or_default()
        };

        assert!(
            methods_for("/get(api").contains("GET"),
            "the real GET method on /get(api should be detected"
        );
        assert!(
            !methods_for("/get(api").contains("POST"),
            "'post' inside a path string should not add POST"
        );

        assert!(
            methods_for("/post(it").contains("POST"),
            "the real POST method on /post(it should be detected"
        );
        assert!(
            !methods_for("/post(it").contains("GET"),
            "'my_get' inside a handler name should not add GET"
        );

        assert!(
            methods_for("/mixed").contains("GET") && methods_for("/mixed").contains("POST"),
            "chained method routers should still be detected"
        );
    }

    /// The check above reads one file, so it is only a check while one file mounts everything.
    ///
    /// A route mounted from a handler module would be invisible to it — classified by nothing and
    /// reported by nothing. Keeping every `.route(` call in `routes.rs` is what makes reading that
    /// one file sufficient, so the containment is asserted rather than left as a convention.
    #[test]
    fn no_module_outside_the_router_mounts_a_route() {
        for (module, source) in [
            ("admin", include_str!("http_server/admin.rs")),
            ("catalogue", include_str!("http_server/catalogue.rs")),
            ("error", include_str!("http_server/error.rs")),
            ("health", include_str!("http_server/health.rs")),
            ("mod", include_str!("http_server/mod.rs")),
            ("search", include_str!("http_server/search.rs")),
            ("studio", include_str!("http_server/studio.rs")),
            ("write", include_str!("http_server/write.rs")),
        ] {
            assert!(
                !source.contains(".route("),
                "http_server::{module} mounts a route; `every_mounted_route_is_classified` reads \
                 only routes.rs and would not see it"
            );
        }
    }

    #[test]
    fn every_mcp_route_is_classified_under_its_mount_point() {
        // MCP routes live in another crate and are nested, which is exactly why they are the
        // ones a reviewer forgets. Assert the prefix here rather than assuming it.
        assert!(include_str!("http_server/routes.rs").contains(".nest(\"/mcp\""));
        for (method, path) in mcp_routes_under_their_mount_point() {
            assert!(
                is_classified(&method, &path),
                "MCP route {method} {path} has no row in ROUTES"
            );
        }
    }

    /// The MCP transport's routes as they are reachable on this server: nested under `/mcp`, and
    /// with the three verbs of its Streamable HTTP endpoint separated, since each needs its own
    /// row. Its method routers chain — `post(…).get(…).delete(…)` on one path — which is the
    /// shape a path-only check could never have told apart from a single route.
    fn mcp_routes_under_their_mount_point() -> Vec<(String, String)> {
        mounted_routes(include_str!("../../mcp/src/transport.rs"))
            .into_iter()
            .flat_map(|route| {
                let path = format!("/mcp{}", route.path.trim_end_matches('/'));
                route
                    .methods
                    .into_iter()
                    .map(move |method| (method, path.clone()))
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn no_row_classifies_a_route_that_is_not_mounted() {
        // The reverse direction: a stale row is a rule nothing enforces, and a reader would
        // take it for coverage. Per method as well as per path, so a verb that stops being
        // mounted is reported rather than covered by its siblings on the same path.
        let mut mounted: Vec<(String, String)> =
            mounted_routes(include_str!("http_server/routes.rs"))
                .into_iter()
                .flat_map(|route| {
                    route
                        .methods
                        .into_iter()
                        .map(move |method| (method, route.path.clone()))
                        .collect::<Vec<_>>()
                })
                .collect();
        mounted.extend(mcp_routes_under_their_mount_point());

        for rule in ROUTES {
            assert!(
                mounted
                    .iter()
                    .any(|(method, path)| method == rule.method && path == rule.pattern),
                "ROUTES classifies {} {}, which no router mounts",
                rule.method,
                rule.pattern
            );
        }
    }

    fn ring(entries: Vec<ApiKeyConfig>) -> KeyRing {
        SecurityConfig {
            enabled: true,
            api_keys: entries,
            override_key: None,
            ..Default::default()
        }
        .load_keyring()
        .unwrap()
    }

    fn key_for(role: Role, indexes: Option<Vec<&str>>) -> (ApiKey, ApiKeyConfig) {
        let key = ApiKey::generate().unwrap();
        let config = ApiKeyConfig {
            key_hash: Some(key.digest().to_config_value()),
            role: Some(role),
            label: Some(format!("{role}-key")),
            allowed_indexes: indexes
                .map(|list| list.into_iter().map(str::to_string).collect::<Vec<_>>()),
            key_hash_file: None,
            index_overrides: None,
            tenant: None,
            allowed_tenants: None,
            disabled: false,
            expires_at: None,
            limits: None,
            source: None,
        };
        (key, config)
    }

    /// The same, with a per-index role subtraction applied.
    fn key_with_override(
        role: Role,
        indexes: Option<Vec<&str>>,
        overrides: &[(&str, Role)],
    ) -> (ApiKey, ApiKeyConfig) {
        let (key, mut config) = key_for(role, indexes);
        config.index_overrides = Some(
            overrides
                .iter()
                .map(|(index, role)| (index.to_string(), *role))
                .collect(),
        );
        (key, config)
    }

    fn headers_with(key: Option<&ApiKey>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(key) = key {
            headers.insert(
                header::AUTHORIZATION,
                format!("Bearer {}", key.expose()).parse().unwrap(),
            );
        }
        headers
    }

    fn status_of(result: &Result<Authz, Refusal>) -> Option<StatusCode> {
        result.as_ref().err().map(|r| r.status)
    }

    /// A writer held read-only on one index keeps write everywhere else.
    ///
    /// This is the whole of C1 in one assertion pair: multi-tenant isolation needs a key to be
    /// reducible on a named index without minting a second key or a fourth role. Both halves
    /// matter — a subtraction that also removed write elsewhere would be a scoping mechanism,
    /// which the allow-list already is.
    #[test]
    fn an_override_withholds_write_on_one_index_and_nowhere_else() {
        let (key, config) = key_with_override(Role::Writer, None, &[("audit", Role::Reader)]);
        let ring = ring(vec![config]);
        let headers = headers_with(Some(&key));

        // Write is refused on the overridden index...
        assert_eq!(
            status_of(&decide(&ring, "POST", "/api/audit/_bulk", &headers)),
            Some(StatusCode::FORBIDDEN),
            "the override has to withhold write on the index it names"
        );
        // ...and nowhere else.
        assert!(
            decide(&ring, "POST", "/api/docs/_bulk", &headers).is_ok(),
            "the subtraction is scoped to one index, not to the key"
        );
        // Read survives on the overridden index: reader still holds it.
        assert!(
            decide(&ring, "POST", "/api/audit/search", &headers).is_ok(),
            "a reader override keeps read on the index it names"
        );
    }

    /// A maintainer declares, changes and drops the indexes its scope reaches, and nothing
    /// outside them; `/_admin/*` and the key routes stay closed to it; an override to `writer`
    /// withholds `index-admin` on the index it names (R8).
    #[test]
    fn a_maintainer_administers_indexes_in_its_scope_and_nothing_else() {
        let (key, config) = key_with_override(
            Role::Maintainer,
            Some(vec!["docs-*"]),
            &[("docs-audit", Role::Writer)],
        );
        let ring = ring(vec![config]);
        let headers = headers_with(Some(&key));
        for (method, path) in [
            ("PUT", "/api/docs-hr/_config"),
            ("PATCH", "/api/docs-hr/_schema"),
            ("DELETE", "/api/docs-hr"),
            ("POST", "/api/docs-hr/_bulk"),
            ("POST", "/api/docs-hr/search"),
            ("POST", "/api/docs-audit/_bulk"),
        ] {
            assert!(
                decide(&ring, method, path, &headers).is_ok(),
                "{method} {path}"
            );
        }
        for (method, path) in [
            ("PUT", "/api/wiki/_config"),
            ("DELETE", "/api/wiki"),
            ("PUT", "/api/docs-audit/_config"),
            ("DELETE", "/api/docs-audit"),
            ("GET", "/_admin/memory"),
            ("POST", "/_admin/index/docs-hr/commit"),
            ("POST", "/_admin/keys/reload"),
            ("GET", "/_keys"),
            ("POST", "/_keys"),
            ("POST", "/_tenants/acme/keys"),
            ("PUT", "/_tenants/acme/indexes/docs-hr"),
            ("PUT", "/_groups/docs"),
        ] {
            assert_eq!(
                status_of(&decide(&ring, method, path, &headers)),
                Some(StatusCode::FORBIDDEN),
                "{method} {path}"
            );
        }
    }

    /// The refusal says which of the two reasons it was.
    ///
    /// "Your role cannot do this anywhere" and "your role cannot do this *here*" send an
    /// operator to different places — the key's role, or its overrides — and a single
    /// undifferentiated 403 sends them to both.
    #[test]
    fn an_override_refusal_names_the_effective_role_and_the_index() {
        let (key, config) = key_with_override(Role::Writer, None, &[("audit", Role::Reader)]);
        let ring = ring(vec![config]);
        let refusal = decide(&ring, "POST", "/api/audit/_bulk", &headers_with(Some(&key)))
            .expect_err("write on the overridden index must be refused");
        let body = refusal.message.clone();
        assert!(body.contains("audit"), "must name the index: {body}");
        assert!(
            body.contains("reader"),
            "must name the effective role: {body}"
        );
        assert!(body.contains("write"), "must name the capability: {body}");
    }

    /// An override may only subtract, and a config that reads as if it adds is refused.
    ///
    /// The failure this prevents is the one that matters most for a security mechanism: an
    /// operator writing an override believing it restricts a key, and it quietly granting
    /// instead. Silently clamping would be the other tempting answer and is worse — it honors
    /// a config nobody wrote.
    #[test]
    fn an_override_that_would_widen_a_key_is_refused_at_load() {
        let (_key, config) = key_with_override(Role::Reader, None, &[("docs", Role::Admin)]);
        let err = SecurityConfig {
            enabled: true,
            api_keys: vec![config],
            ..Default::default()
        }
        .load_keyring()
        .expect_err("an escalating override must not load");
        let err = format!("{err:#}");
        assert!(err.contains("docs"), "{err}");
        assert!(
            err.contains("subtract") || err.contains("never add"),
            "the refusal has to say which direction is allowed: {err}"
        );
    }

    /// An override for an index the key cannot reach is dead config, and reads as protection.
    #[test]
    fn an_override_outside_the_allow_list_is_refused_at_load() {
        let (_key, config) =
            key_with_override(Role::Writer, Some(vec!["docs"]), &[("audit", Role::Reader)]);
        let err = SecurityConfig {
            enabled: true,
            api_keys: vec![config],
            ..Default::default()
        }
        .load_keyring()
        .expect_err("an override outside allowed_indexes must not load");
        let err = format!("{err:#}");
        assert!(err.contains("audit"), "{err}");
        assert!(err.contains("allowed_indexes"), "{err}");
    }

    /// The subtraction reaches `/mcp`, not only the REST surface.
    ///
    /// The two enforce through different code: the gate classifies a path and checks there,
    /// while the tool dispatcher asks the identity it was handed, after arguments are decoded.
    /// A subtraction honoured by one and not the other is not isolation — and `/mcp` is the
    /// surface where an agent does the writing, so it is the one that matters most.
    #[test]
    fn an_override_reaches_the_mcp_identity_too() {
        let (key, config) = key_with_override(Role::Writer, None, &[("audit", Role::Reader)]);
        let ring = ring(vec![config]);
        let authz =
            decide(&ring, "POST", "/mcp", &headers_with(Some(&key))).expect("the door needs read");

        assert!(
            McpAuthz::has(&authz, McpCapability::Write),
            "the key holds write in general, which is what the dispatch-time check sees"
        );
        assert!(
            !McpAuthz::has_on(&authz, McpCapability::Write, "audit"),
            "and must not hold it on the overridden index"
        );
        assert!(
            McpAuthz::has_on(&authz, McpCapability::Write, "docs"),
            "the subtraction is scoped to one index"
        );
        assert!(
            McpAuthz::has_on(&authz, McpCapability::Read, "audit"),
            "a reader override keeps read"
        );
    }

    /// Scope and subtraction are different refusals, and stay so.
    #[test]
    fn scope_is_refused_before_a_subtraction_is_consulted() {
        let (key, config) =
            key_with_override(Role::Writer, Some(vec!["docs"]), &[("docs", Role::Reader)]);
        let ring = ring(vec![config]);
        let refusal = decide(
            &ring,
            "POST",
            "/api/elsewhere/_bulk",
            &headers_with(Some(&key)),
        )
        .expect_err("an index outside the allow-list is refused");
        let body = refusal.message.clone();
        assert!(
            body.contains("not permitted on index"),
            "an out-of-scope index must give the scope refusal, not the override one: {body}"
        );
    }

    #[test]
    fn a_disabled_key_ring_authorizes_everything() {
        let ring = SecurityConfig::default().load_keyring().unwrap();
        let decision = decide(&ring, "DELETE", "/api/anything", &HeaderMap::new());
        assert!(matches!(decision, Ok(Authz::Disabled)));
    }

    #[test]
    fn every_classified_route_refuses_a_bare_request() {
        let ring = ring(vec![key_for(Role::Admin, None).1]);
        for rule in ROUTES {
            let path = rule.pattern.replace("{index}", "probe");
            let decision = decide(&ring, rule.method, &path, &HeaderMap::new());
            match rule.access {
                Access::Public => assert!(
                    matches!(decision, Ok(Authz::Anonymous)),
                    "{} {} should be answerable without a key",
                    rule.method,
                    rule.pattern
                ),
                _ => assert_eq!(
                    status_of(&decision),
                    Some(StatusCode::UNAUTHORIZED),
                    "{} {} answered a bare request",
                    rule.method,
                    rule.pattern
                ),
            }
        }
    }

    #[test]
    fn an_unknown_path_is_401_without_a_key_and_falls_through_with_one() {
        let (key, config) = key_for(Role::Reader, None);
        let ring = ring(vec![config]);

        // Anonymous probing learns nothing about what exists...
        assert_eq!(
            status_of(&decide(
                &ring,
                "GET",
                "/api/secret/_internal",
                &HeaderMap::new()
            )),
            Some(StatusCode::UNAUTHORIZED)
        );
        // ...while an authenticated caller is handed to the router, which 404s honestly.
        assert!(matches!(
            decide(
                &ring,
                "GET",
                "/api/secret/_internal",
                &headers_with(Some(&key))
            ),
            Ok(Authz::Key(_))
        ));
    }

    #[test]
    fn an_unrecognised_key_is_401_not_403() {
        let ring = ring(vec![key_for(Role::Admin, None).1]);
        let stranger = ApiKey::generate().unwrap();
        assert_eq!(
            status_of(&decide(
                &ring,
                "GET",
                "/_indexes",
                &headers_with(Some(&stranger))
            )),
            Some(StatusCode::UNAUTHORIZED)
        );
    }

    #[test]
    fn each_role_reaches_exactly_the_capabilities_it_holds() {
        let (reader, reader_config) = key_for(Role::Reader, None);
        let (writer, writer_config) = key_for(Role::Writer, None);
        let (admin, admin_config) = key_for(Role::Admin, None);
        let ring = ring(vec![reader_config, writer_config, admin_config]);

        let allowed = |key: &ApiKey, method: &str, path: &str| {
            decide(&ring, method, path, &headers_with(Some(key))).is_ok()
        };
        let refused = |key: &ApiKey, method: &str, path: &str| {
            status_of(&decide(&ring, method, path, &headers_with(Some(key))))
                == Some(StatusCode::FORBIDDEN)
        };

        // One route per capability class, checked from every side.
        assert!(allowed(&reader, "POST", "/api/docs/search"));
        assert!(refused(&reader, "PUT", "/api/docs/document"));
        assert!(refused(&reader, "DELETE", "/api/docs"));
        assert!(refused(&reader, "GET", "/_admin/memory"));

        assert!(allowed(&writer, "PUT", "/api/docs/document"));
        assert!(allowed(&writer, "POST", "/api/docs/_bulk"));
        assert!(refused(&writer, "PATCH", "/api/docs/_schema"));
        assert!(refused(&writer, "POST", "/_admin/memory/purge"));
        assert!(refused(&writer, "POST", "/_admin/index/docs/merge"));

        assert!(allowed(&admin, "DELETE", "/api/docs"));
        assert!(allowed(&admin, "GET", "/_admin/workers"));
        assert!(allowed(&admin, "POST", "/_admin/index/docs/evict-writer"));
        assert!(allowed(&admin, "POST", "/_admin/index/docs/merge"));
    }

    #[test]
    fn an_index_scope_holds_on_every_route_that_names_an_index() {
        let (key, config) = key_for(Role::Admin, Some(vec!["docs", "wiki"]));
        let ring = ring(vec![config]);

        for rule in ROUTES {
            if !rule.pattern.contains("{index}") {
                continue;
            }
            let permitted = rule.pattern.replace("{index}", "docs");
            let denied = rule.pattern.replace("{index}", "payroll");
            assert!(
                decide(&ring, rule.method, &permitted, &headers_with(Some(&key))).is_ok(),
                "{} {} refused an in-scope index",
                rule.method,
                rule.pattern
            );
            assert_eq!(
                status_of(&decide(
                    &ring,
                    rule.method,
                    &denied,
                    &headers_with(Some(&key))
                )),
                Some(StatusCode::FORBIDDEN),
                "{} {} allowed an out-of-scope index",
                rule.method,
                rule.pattern
            );
        }
    }

    #[test]
    fn an_index_scoped_key_reaches_mcp_and_arrives_carrying_its_scope() {
        // The door only asks for `Read`. The scope is enforced per tool and per index by the
        // dispatcher, from exactly this identity — so what matters here is that a scoped key
        // is let through *and* that what it hands over still knows what it is scoped to.
        let (scoped, scoped_config) = key_for(Role::Reader, Some(vec!["docs"]));
        let (open, open_config) = key_for(Role::Reader, None);
        let ring = ring(vec![scoped_config, open_config]);

        let authz = decide(&ring, "POST", "/mcp", &headers_with(Some(&scoped))).unwrap();
        assert!(McpAuthz::allows_index(&authz, "docs"));
        assert!(!McpAuthz::allows_index(&authz, "payroll"));
        assert!(authz.has(McpCapability::Read));
        assert!(!authz.has(McpCapability::Write));
        assert_eq!(McpAuthz::key_id(&authz), Authz::key_id(&authz));

        let open = decide(&ring, "POST", "/mcp", &headers_with(Some(&open))).unwrap();
        assert!(McpAuthz::allows_index(&open, "payroll"));
    }

    #[test]
    fn the_mcp_session_verbs_are_gated_and_not_only_the_payload_post() {
        let ring = ring(vec![key_for(Role::Admin, None).1]);
        for method in ["POST", "GET", "DELETE"] {
            assert_eq!(
                status_of(&decide(&ring, method, "/mcp", &HeaderMap::new())),
                Some(StatusCode::UNAUTHORIZED),
                "{method} /mcp answered a bare request"
            );
        }
    }

    #[test]
    fn health_is_public_but_identifies_a_caller_that_presents_a_key() {
        let (key, config) = key_for(Role::Reader, None);
        let ring = ring(vec![config]);
        let anonymous = decide(&ring, "GET", "/_cluster/health", &HeaderMap::new()).unwrap();
        assert!(!anonymous.is_identified());

        let identified =
            decide(&ring, "GET", "/_cluster/health", &headers_with(Some(&key))).unwrap();
        assert!(identified.is_identified());
        assert!(identified.key_id().is_some());
    }

    #[test]
    fn the_authorization_header_is_the_only_way_to_present_a_key() {
        let (key, config) = key_for(Role::Reader, None);
        let ring = ring(vec![config]);

        // A key in the query string is not a credential here, however tempting.
        let path = format!("/_indexes?api_key={}", key.expose());
        assert_eq!(
            status_of(&decide(&ring, "GET", &path, &HeaderMap::new())),
            Some(StatusCode::UNAUTHORIZED)
        );

        // Nor is a scheme other than Bearer.
        let mut basic = HeaderMap::new();
        basic.insert(
            header::AUTHORIZATION,
            format!("Basic {}", key.expose()).parse().unwrap(),
        );
        assert_eq!(
            status_of(&decide(&ring, "GET", "/_indexes", &basic)),
            Some(StatusCode::UNAUTHORIZED)
        );

        // Case in the scheme is not the client's problem, though.
        let mut lowercase = HeaderMap::new();
        lowercase.insert(
            header::AUTHORIZATION,
            format!("bearer {}", key.expose()).parse().unwrap(),
        );
        assert!(decide(&ring, "GET", "/_indexes", &lowercase).is_ok());
    }

    #[test]
    fn a_refusal_never_repeats_the_key_back() {
        // An error body and a log line are both places a credential ends up in a ticket.
        let (key, config) = key_for(Role::Reader, None);
        let ring = ring(vec![config]);
        let refusal = decide(&ring, "DELETE", "/api/docs", &headers_with(Some(&key))).unwrap_err();
        assert!(
            !refusal.message.contains(key.expose()),
            "{}",
            refusal.message
        );

        let stranger = ApiKey::generate().unwrap();
        let refusal =
            decide(&ring, "GET", "/_indexes", &headers_with(Some(&stranger))).unwrap_err();
        assert!(
            !refusal.message.contains(stranger.expose()),
            "{}",
            refusal.message
        );
    }

    #[test]
    fn trailing_slashes_do_not_change_what_a_route_requires() {
        assert_eq!(
            classify("POST", "/mcp/").map(|c| c.access),
            Some(Access::Mcp)
        );
        assert_eq!(
            classify("GET", "/_admin/memory/").map(|c| c.access),
            Some(Access::Needs(Capability::NodeAdmin))
        );
    }

    #[test]
    fn a_pattern_segment_never_swallows_more_than_one_path_segment() {
        // `/api/{index}` is index deletion; `/api/a/b` is not, and must not inherit its rule.
        assert!(classify("DELETE", "/api/docs").is_some());
        assert!(classify("DELETE", "/api/docs/extra").is_none());
        assert!(classify("DELETE", "/api/").is_none());
        assert_eq!(
            classify("POST", "/api/docs/search").and_then(|c| c.index),
            Some("docs")
        );
    }

    #[test]
    fn method_is_part_of_the_classification() {
        // The same path can mean read or index administration depending on the verb, and
        // getting that wrong grants schema writes to every reader.
        assert_eq!(
            classify("GET", "/api/docs/_config").map(|c| c.access),
            Some(Access::Needs(Capability::Read))
        );
        assert_eq!(
            classify("PUT", "/api/docs/_config").map(|c| c.access),
            Some(Access::Needs(Capability::IndexAdmin))
        );
        assert!(classify("PATCH", "/api/docs/_config").is_none());
    }

    /// axum serves `HEAD` with the `GET` handler, so a `HEAD` needs what that `GET` needs.
    /// Unclassified, it would pass any valid key to the handler as "a 404 from the router".
    #[test]
    fn a_head_needs_what_its_get_needs() {
        for path in ["/_admin/memory", "/api/docs/_config", "/_indexes", "/mcp"] {
            assert_eq!(classify("HEAD", path), classify("GET", path), "{path}");
        }

        let (key, config) = key_for(Role::Reader, Some(vec!["docs"]));
        let ring = ring(vec![config]);
        let headers = headers_with(Some(&key));
        assert_eq!(
            status_of(&decide(&ring, "HEAD", "/_admin/memory", &headers)),
            Some(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            status_of(&decide(&ring, "HEAD", "/api/other/_config", &headers)),
            Some(StatusCode::FORBIDDEN)
        );
        assert!(decide(&ring, "HEAD", "/api/docs/_config", &headers).is_ok());
    }

    /// The deployment with no tenants at all, configured by files alone: an operator's admin
    /// key in the main file, users and agents in an included one, each scoped by its own
    /// list. Every decision the gate makes rests on the key's list and role.
    #[test]
    fn without_tenants_an_included_users_file_scopes_each_key_by_its_own_list() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("keys.d")).unwrap();
        let (admin, jane, agent, auditor) = (
            ApiKey::generate().unwrap(),
            ApiKey::generate().unwrap(),
            ApiKey::generate().unwrap(),
            ApiKey::generate().unwrap(),
        );
        let hash = |key: &ApiKey| key.digest().to_config_value();
        std::fs::write(
            dir.path().join("cameodb.toml"),
            format!(
                "include = [\"keys.d/*.toml\"]\n[node]\nprofile = \"local\"\n\
                 [security]\nenabled = true\n\
                 [[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"admin\"\nlabel = \"ops\"\n",
                hash(&admin)
            ),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("keys.d/users.toml"),
            format!(
                "[[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"writer\"\n\
                 label = \"jane@company.com\"\nallowed_indexes = [\"docs-*\"]\n\
                 index_overrides = {{ \"docs-legal\" = \"reader\" }}\n\
                 [[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"reader\"\n\
                 label = \"agent:search\"\nallowed_indexes = [\"docs-public\", \"wiki\"]\n\
                 [[security.api_keys]]\nkey_hash = \"{}\"\nrole = \"reader\"\n\
                 label = \"auditor@company.com\"\n",
                hash(&jane),
                hash(&agent),
                hash(&auditor)
            ),
        )
        .unwrap();
        let config = crate::config::CameoDbConfig::load_with_cli(
            &crate::config::CliOverrides::parse([
                "--config".to_string(),
                dir.path()
                    .join("cameodb.toml")
                    .to_string_lossy()
                    .to_string(),
            ])
            .unwrap(),
        )
        .unwrap();
        assert!(config.security.tenants.is_empty());
        let ring = config.security.load_keyring().unwrap();
        assert!(ring.entries().iter().all(|entry| entry.tenant().is_none()));

        let status = |key: &ApiKey, method: &str, path: &str| {
            status_of(&decide(&ring, method, path, &headers_with(Some(key))))
        };
        // Jane: writes under docs-*, reads only on docs-legal, nothing elsewhere.
        assert_eq!(status(&jane, "PUT", "/api/docs-2026/document"), None);
        assert_eq!(status(&jane, "POST", "/api/docs-legal/search"), None);
        assert_eq!(
            status(&jane, "PUT", "/api/docs-legal/document"),
            Some(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            status(&jane, "POST", "/api/wiki/search"),
            Some(StatusCode::FORBIDDEN)
        );
        // The agent: reads its two indexes, writes nowhere.
        assert_eq!(status(&agent, "POST", "/api/wiki/search"), None);
        assert_eq!(
            status(&agent, "PUT", "/api/wiki/document"),
            Some(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            status(&agent, "POST", "/api/docs-private/search"),
            Some(StatusCode::FORBIDDEN)
        );
        // A reader with no list reads everything and changes nothing.
        assert_eq!(status(&auditor, "POST", "/api/docs-private/search"), None);
        assert_eq!(
            status(&auditor, "PUT", "/api/docs-private/document"),
            Some(StatusCode::FORBIDDEN)
        );
        // None of them manages keys or the node; the operator's admin key does both.
        for key in [&jane, &agent, &auditor] {
            assert_eq!(status(key, "POST", "/_keys"), Some(StatusCode::FORBIDDEN));
            assert_eq!(
                status(key, "GET", "/_admin/memory"),
                Some(StatusCode::FORBIDDEN)
            );
        }
        assert_eq!(status(&admin, "POST", "/_keys"), None);

        // A listing shows each key what it may reach.
        let listing = || {
            serde_json::json!({
                "indexes": [{"name": "docs-2026"}, {"name": "docs-public"}, {"name": "wiki"},
                            {"name": "payroll"}],
                "total_indexes": 4,
            })
        };
        let names = |key: &ApiKey| {
            let mut value = listing();
            let authz = Authz::Key(ring.authenticate(key.expose()).unwrap());
            filter_index_listing(&mut value, &authz);
            value["indexes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|index| index["name"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&jane), ["docs-2026", "docs-public"]);
        assert_eq!(names(&agent), ["docs-public", "wiki"]);
        assert_eq!(names(&auditor).len(), 4);
    }

    /// `/_keys` is key-manage's, like `/_tenants`; no data role reaches it.
    #[test]
    fn the_keys_routes_need_key_manage() {
        for role in [Role::Admin, Role::Writer, Role::Reader, Role::Provisioner] {
            let (key, config) = key_for(role, None);
            let ring = ring(vec![config]);
            let headers = headers_with(Some(&key));
            let expected = (!role.has(Capability::KeyManage)).then_some(StatusCode::FORBIDDEN);
            for (method, path) in [
                ("GET", "/_keys"),
                ("POST", "/_keys"),
                ("PATCH", "/_keys/ab12"),
                ("DELETE", "/_keys/ab12"),
            ] {
                assert_eq!(
                    status_of(&decide(&ring, method, path, &headers)),
                    expected,
                    "{role} {method} {path}"
                );
            }
        }
    }

    /// A provisioner reaches no data and no node administration: its one capability guards
    /// routes of its own.
    #[test]
    fn a_provisioner_is_refused_on_data_admin_and_mcp() {
        let (key, config) = key_for(Role::Provisioner, None);
        let ring = ring(vec![config]);
        let headers = headers_with(Some(&key));
        for (method, path) in [
            ("POST", "/api/docs/search"),
            ("GET", "/api/docs/_config"),
            ("PUT", "/api/docs/document"),
            ("PUT", "/api/docs/_config"),
            ("GET", "/_indexes"),
            ("GET", "/_admin/memory"),
            ("POST", "/_admin/keys/reload"),
            ("POST", "/mcp"),
        ] {
            assert_eq!(
                status_of(&decide(&ring, method, path, &headers)),
                Some(StatusCode::FORBIDDEN),
                "{method} {path}"
            );
        }
    }

    /// A tenant's scope is enforced at the same chokepoints a key's own list is: named
    /// access to another tenant's index is refused, and a listing hides it.
    #[test]
    fn a_tenant_scope_is_enforced_on_requests_and_listings() {
        let (key, mut config) = key_for(Role::Writer, None);
        config.tenant = Some("acme".to_string());
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![config],
            tenants: [(
                "acme".to_string(),
                crate::auth::TenantQuota {
                    allowed_indexes: Some(vec!["acme-*".to_string()]),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        let headers = headers_with(Some(&key));
        assert!(decide(&ring, "PUT", "/api/acme-docs/document", &headers).is_ok());
        assert_eq!(
            status_of(&decide(&ring, "PUT", "/api/beta-docs/document", &headers)),
            Some(StatusCode::FORBIDDEN)
        );

        let mut listing = serde_json::json!({
            "indexes": [{"name": "acme-docs"}, {"name": "beta-docs"}],
            "total_indexes": 2,
        });
        let authz = Authz::Key(ring.authenticate(key.expose()).unwrap());
        filter_index_listing(&mut listing, &authz);
        assert_eq!(
            listing["indexes"],
            serde_json::json!([{"name": "acme-docs"}])
        );
        assert_eq!(listing["total_indexes"], 1);
    }

    /// A tenant's read share is read, listed and searched, and refused every change — a write,
    /// a schema change, a drop — with a refusal naming the share; the tenant's own scope keeps
    /// the key's role (R10).
    #[test]
    fn a_read_share_is_read_and_never_changed() {
        let (key, mut config) = key_for(Role::Maintainer, None);
        config.tenant = Some("acme".to_string());
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![config],
            tenants: [(
                "acme".to_string(),
                crate::auth::TenantQuota {
                    read_shares: Some(vec!["catalog".to_string()]),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        let headers = headers_with(Some(&key));
        for (method, path) in [
            ("POST", "/api/catalog/search"),
            ("GET", "/api/catalog/_config"),
            ("PUT", "/api/acme-docs/_config"),
            ("PUT", "/api/acme-docs/document"),
        ] {
            assert!(
                decide(&ring, method, path, &headers).is_ok(),
                "{method} {path}"
            );
        }
        for (method, path) in [
            ("PUT", "/api/catalog/document"),
            ("POST", "/api/catalog/_bulk"),
            ("PUT", "/api/catalog/_config"),
            ("DELETE", "/api/catalog"),
        ] {
            let refusal = decide(&ring, method, path, &headers).expect_err(path);
            assert_eq!(refusal.status, StatusCode::FORBIDDEN, "{method} {path}");
            assert!(
                refusal.message.contains("read share of tenant 'acme'"),
                "{}",
                refusal.message
            );
        }
        assert_eq!(
            status_of(&decide(&ring, "POST", "/api/beta-docs/search", &headers)),
            Some(StatusCode::FORBIDDEN)
        );

        let mut listing = serde_json::json!({
            "indexes": [{"name": "acme-docs"}, {"name": "catalog"}, {"name": "beta-docs"}],
            "total_indexes": 3,
        });
        let authz = Authz::Key(ring.authenticate(key.expose()).unwrap());
        filter_index_listing(&mut listing, &authz);
        assert_eq!(
            listing["indexes"],
            serde_json::json!([{"name": "acme-docs"}, {"name": "catalog"}])
        );
        assert!(McpAuthz::has_on(&authz, McpCapability::Read, "catalog"));
        assert!(!McpAuthz::has_on(&authz, McpCapability::Write, "catalog"));
        assert!(!McpAuthz::has_on(
            &authz,
            McpCapability::IndexAdmin,
            "catalog"
        ));
    }

    /// An [`Authz`] holding a key scoped to `indexes`.
    fn scoped_as(indexes: Option<Vec<&str>>) -> Authz {
        let (key, config) = key_for(Role::Reader, indexes);
        let keyring = ring(vec![config]);
        Authz::Key(keyring.authenticate(key.expose()).unwrap())
    }

    #[test]
    fn a_scoped_key_sees_only_its_own_indexes_in_a_listing() {
        let mut listing = serde_json::json!({
            "indexes": [
                {"name": "docs", "document_count": 3},
                {"name": "payroll", "document_count": 9},
                {"name": "incidents", "document_count": 1},
            ],
            "total_indexes": 3,
            "node_id": "n1",
        });
        filter_index_listing(&mut listing, &scoped_as(Some(vec!["docs"])));

        let names: Vec<&str> = listing["indexes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect();
        assert_eq!(names, ["docs"]);
        // The count follows the list: "3" over one row would disclose how many were withheld.
        assert_eq!(listing["total_indexes"], 1);
        // Everything that is not an index name is left alone.
        assert_eq!(listing["node_id"], "n1");
    }

    #[test]
    fn the_mcp_catalog_shape_is_filtered_too() {
        // `/_indexes` calls an entry `name`; the MCP catalog calls it `index`.
        let mut listing = serde_json::json!({
            "indexes": [
                {"index": "docs", "stats": {}},
                {"index": "payroll", "stats": {}},
            ],
            "total_indexes": 2,
        });
        filter_index_listing(&mut listing, &scoped_as(Some(vec!["docs"])));
        assert_eq!(listing["indexes"].as_array().unwrap().len(), 1);
        assert_eq!(listing["indexes"][0]["index"], "docs");
    }

    #[test]
    fn the_cluster_listing_is_filtered_under_every_node_as_well() {
        // The names appear twice: once merged at the top, once per node that answered.
        let mut listing = serde_json::json!({
            "indexes": [{"name": "docs"}, {"name": "payroll"}],
            "total_indexes": 2,
            "nodes_contacted": 2,
            "nodes": [
                {"node_id": "n1", "indexes": [{"name": "docs"}, {"name": "payroll"}], "total_indexes": 2, "total_shards": 4},
                {"node_id": "n2", "indexes": [{"name": "payroll"}], "total_indexes": 1, "total_shards": 2},
            ],
        });
        filter_index_listing(&mut listing, &scoped_as(Some(vec!["docs"])));

        assert_eq!(listing["total_indexes"], 1);
        assert_eq!(listing["nodes"][0]["indexes"].as_array().unwrap().len(), 1);
        assert_eq!(listing["nodes"][0]["total_indexes"], 1);
        assert_eq!(listing["nodes"][1]["indexes"].as_array().unwrap().len(), 0);
        assert_eq!(listing["nodes"][1]["total_indexes"], 0);
        assert!(!serde_json::to_string(&listing).unwrap().contains("payroll"));
    }

    #[test]
    fn an_unscoped_caller_sees_the_listing_untouched() {
        let full = serde_json::json!({
            "indexes": [{"name": "docs"}, {"name": "payroll"}],
            "total_indexes": 2,
        });
        for authz in [Authz::Disabled, scoped_as(None)] {
            let mut listing = full.clone();
            filter_index_listing(&mut listing, &authz);
            assert_eq!(listing, full, "{authz:?} should see everything");
        }
    }

    #[test]
    fn the_refusal_log_thins_out_instead_of_growing_without_bound() {
        // A loop of unauthenticated requests must not be a way to fill the disk. What has to
        // survive the thinning is the fact that probing is happening, not every instance.
        let logged = (1..=1_000_000u64)
            .filter(|n| should_log_refusal(*n))
            .count();
        assert!(logged < 40, "{logged} lines for a million attempts");

        // The first few always, so a misconfigured client is diagnosable immediately.
        for n in 1..=3 {
            assert!(should_log_refusal(n), "{n}");
        }
        assert!(should_log_refusal(4));
        assert!(!should_log_refusal(5));
        // And it never goes silent: there is always another line coming.
        assert!((1_000_001..=1_100_000u64).any(should_log_refusal));
    }

    #[test]
    fn an_anonymous_caller_is_denied_rather_than_left_unrestricted() {
        // Unreachable today: no listing route and no MCP route is `Public`. The point is that
        // the guarantee should not rest on that — a route reclassified later must not turn
        // this into the catalogue for anyone who can reach the port.
        let mut listing = serde_json::json!({
            "indexes": [{"name": "docs"}, {"name": "payroll"}],
            "total_indexes": 2,
        });
        filter_index_listing(&mut listing, &Authz::Anonymous);
        assert_eq!(listing["indexes"].as_array().unwrap().len(), 0);
        assert_eq!(listing["total_indexes"], 0);

        assert!(!McpAuthz::allows_index(&Authz::Anonymous, "docs"));
        assert!(!Authz::Anonymous.has(McpCapability::Read));
        // Auth off is the one case that is genuinely unrestricted.
        assert!(McpAuthz::allows_index(&Authz::Disabled, "docs"));
        assert!(Authz::Disabled.has(McpCapability::NodeAdmin));
    }

    #[test]
    fn an_entry_whose_shape_is_unrecognised_is_dropped_not_kept() {
        // If the listing shape changes underneath this function, the failure has to be
        // "an index vanished from a list", not "a scoped key saw everything".
        let mut listing = serde_json::json!({
            "indexes": [{"name": "docs"}, {"identifier": "payroll"}, "docs", 7],
            "total_indexes": 4,
        });
        filter_index_listing(&mut listing, &scoped_as(Some(vec!["docs"])));
        assert_eq!(listing["indexes"].as_array().unwrap().len(), 1);
        assert_eq!(listing["total_indexes"], 1);
    }

    /// The gate settles who the rate limiter charges, and for a caller with no key that is the
    /// address it connected from.
    ///
    /// `ratelimit`'s own tests prove two addresses are metered in two buckets. Only this proves
    /// an address ever reaches one: the subject is decided here, from the socket, and a wire
    /// that never carried it would leave every anonymous caller back in the single shared
    /// bucket that [C8] is about — with every unit test still passing.
    ///
    /// [C8]: ../../../ROADMAP.md
    #[tokio::test]
    async fn an_unidentified_caller_is_metered_by_its_address() {
        let subject = metered_subject(None, Some("198.51.100.7:4242".parse().unwrap())).await;
        assert_eq!(
            subject,
            Some(Caller::Address("198.51.100.7".parse().unwrap())),
            "a caller with no key should be told apart by where it connected from"
        );
    }

    /// With no socket behind the request there is nothing to tell callers apart by, and the
    /// gate says so rather than inventing a distinction — which is still a subject, so the
    /// caller is metered rather than exempt.
    #[tokio::test]
    async fn a_caller_with_no_address_is_still_a_subject() {
        assert_eq!(
            metered_subject(None, None).await,
            Some(Caller::Unattributed)
        );
    }

    /// A key outranks the address. Two keys behind one NAT are two tenants, and metering them
    /// as one would make an operator's own key allocation mean nothing.
    #[tokio::test]
    async fn a_key_outranks_the_address_it_connected_from() {
        let (key, config) = key_for(Role::Reader, None);
        let ring = ring(vec![config]);
        let expected = ring
            .authenticate(key.expose())
            .expect("the key just added should authenticate")
            .key_id();

        let subject = subject_through_gate(
            ring,
            headers_with(Some(&key)),
            Some("198.51.100.7:4242".parse().unwrap()),
        )
        .await;
        assert_eq!(subject, Some(Caller::Key(expected)));
    }

    /// A reload swaps the ring underneath the gate; the very next request is decided by the
    /// new one. This is the property `/_admin/keys/reload` relies on — tested here through
    /// the real middleware rather than asserted of `current()` in isolation.
    #[tokio::test]
    async fn a_swapped_ring_decides_the_next_request() {
        let (key_a, config_a) = key_for(Role::Reader, None);
        let (key_b, config_b) = key_for(Role::Reader, None);
        let keys = KeyReloader::for_test(ring(vec![config_a]));

        assert_eq!(
            status_through_gate(&keys, headers_with(Some(&key_a))).await,
            StatusCode::OK
        );
        assert_eq!(
            status_through_gate(&keys, headers_with(Some(&key_b))).await,
            StatusCode::UNAUTHORIZED
        );

        // What `reload` does once the new ring has been validated.
        keys.swap_for_test(ring(vec![config_b]));

        assert_eq!(
            status_through_gate(&keys, headers_with(Some(&key_b))).await,
            StatusCode::OK
        );
        assert_eq!(
            status_through_gate(&keys, headers_with(Some(&key_a))).await,
            StatusCode::UNAUTHORIZED,
            "the removed key must stop authenticating on its next request"
        );
    }

    /// Run a request through the real gate on a node that identifies nobody, and report the
    /// subject it attached.
    async fn metered_subject(
        key: Option<&ApiKey>,
        peer: Option<std::net::SocketAddr>,
    ) -> Option<Caller> {
        let ring = SecurityConfig::default().load_keyring().unwrap();
        subject_through_gate(ring, headers_with(key), peer).await
    }

    /// The same, against a given key ring: mount the gate over a handler that reports what
    /// reached it, and answer with the `Caller` extension the middleware inserted.
    async fn subject_through_gate(
        keyring: KeyRing,
        headers: HeaderMap,
        peer: Option<std::net::SocketAddr>,
    ) -> Option<Caller> {
        use tower::ServiceExt as _;

        /// Report the subject as the handler sees it. A `Mutex` rather than a response body
        /// because `Caller` is not a wire type and round-tripping it through one would test
        /// the formatting rather than the plumbing.
        async fn report(
            axum::Extension(seen): axum::Extension<Arc<std::sync::Mutex<Option<Caller>>>>,
            caller: Option<axum::Extension<Caller>>,
        ) -> StatusCode {
            *seen.lock().expect("the test's own lock") =
                caller.map(|axum::Extension(caller)| caller);
            StatusCode::OK
        }

        let seen = Arc::new(std::sync::Mutex::new(None));
        let app = axum::Router::new()
            // A route `ROUTES` classifies, so the gate admits it rather than refusing an
            // unclassified path before it ever attaches a subject.
            .route("/_indexes", axum::routing::get(report))
            .layer(axum::Extension(Arc::clone(&seen)))
            .layer(axum::middleware::from_fn_with_state(
                GateState {
                    keyring: KeyReloader::for_test(keyring),
                    audit: crate::audit::AuditSink::disabled(),
                    oauth: None,
                },
                authorize,
            ));

        let mut request = Request::builder()
            .method("GET")
            .uri("/_indexes")
            .body(axum::body::Body::empty())
            .expect("build request");
        *request.headers_mut() = headers;
        if let Some(peer) = peer {
            request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(peer));
        }

        let response = app.oneshot(request).await.expect("gate ran");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the gate should have admitted this request"
        );
        seen.lock().expect("the test's own lock").clone()
    }

    /// The same mounting as `subject_through_gate`, answering with the status the gate gave —
    /// for a test that needs a refusal rather than the subject.
    async fn status_through_gate(keyring: &Arc<KeyReloader>, headers: HeaderMap) -> StatusCode {
        use tower::ServiceExt as _;

        let app = axum::Router::new()
            // A route `ROUTES` classifies, so the gate can admit it when the key checks out.
            .route("/_indexes", axum::routing::get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(
                GateState {
                    keyring: Arc::clone(keyring),
                    audit: crate::audit::AuditSink::disabled(),
                    oauth: None,
                },
                authorize,
            ));

        let mut request = Request::builder()
            .method("GET")
            .uri("/_indexes")
            .body(axum::body::Body::empty())
            .expect("build request");
        *request.headers_mut() = headers;
        app.oneshot(request).await.expect("gate ran").status()
    }

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        headers
    }

    #[test]
    fn an_oauth_token_is_admitted_on_mcp_and_nowhere_else() {
        let (key, config) = key_for(Role::Writer, None);
        let ring = ring(vec![config]);
        let oauth = crate::oauth::OAuth::for_test("https://db.example.com");
        let entry = ring.authenticate(key.expose()).unwrap();
        let token = oauth.access_token_for_test(&entry);

        let admitted = decide_with(&ring, Some(&oauth), "POST", "/mcp", &bearer(&token))
            .unwrap_or_else(|r| panic!("refused: {}", r.message));
        assert!(admitted.oauth_client.is_some());
        assert_eq!(admitted.authz.key_id(), Some(key.digest().key_id()));

        // REST takes keys: the token's audience is /mcp.
        let refused = decide_with(&ring, Some(&oauth), "GET", "/_indexes", &bearer(&token))
            .err()
            .unwrap();
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        assert!(refused.invalid_token);

        // A node that issues no tokens does not recognise one.
        assert!(decide_with(&ring, None, "POST", "/mcp", &bearer(&token)).is_err());

        // The key gone from the ring takes the token with it.
        let (_, other) = key_for(Role::Reader, None);
        let refused = decide_with(
            &self::ring(vec![other]),
            Some(&oauth),
            "POST",
            "/mcp",
            &bearer(&token),
        )
        .err()
        .unwrap();
        assert!(refused.message.contains("revoked"));
    }

    /// R11: a suspended key, and every key of a suspended tenant, is refused `403` and the
    /// refusal attributed; an expired one `401`, a credential no longer valid. An OAuth token
    /// answers for the key it was minted from.
    #[test]
    fn a_suspended_or_expired_key_is_refused_and_its_oauth_token_with_it() {
        let (live, live_config) = key_for(Role::Reader, None);
        let (later, mut later_config) = key_for(Role::Reader, None);
        later_config.expires_at = Some("2999-01-01T00:00:00Z".to_string());
        let (suspended, mut suspended_config) = key_for(Role::Reader, None);
        suspended_config.disabled = true;
        let (expired, mut expired_config) = key_for(Role::Reader, None);
        expired_config.expires_at = Some("2020-01-01T00:00:00+01:00".to_string());
        let (member, mut member_config) = key_for(Role::Reader, None);
        member_config.tenant = Some("acme".to_string());
        let ring = SecurityConfig {
            enabled: true,
            api_keys: vec![
                live_config,
                later_config,
                suspended_config,
                expired_config,
                member_config,
            ],
            tenants: [(
                "acme".to_string(),
                crate::auth::TenantQuota {
                    disabled: true,
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        }
        .load_keyring()
        .unwrap();
        let search = |key: &ApiKey| {
            decide(
                &ring,
                "POST",
                "/api/acme-docs/search",
                &headers_with(Some(key)),
            )
        };
        assert!(search(&live).is_ok());
        assert!(search(&later).is_ok());

        let refused = search(&suspended).err().unwrap();
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert!(
            refused.message.contains("key is suspended"),
            "{}",
            refused.message
        );
        assert!(refused.identity.is_some());

        let refused = search(&expired).err().unwrap();
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
        assert!(refused.invalid_token);
        assert!(
            refused.message.contains("expired at 2019-12-31T23:00:00Z"),
            "{}",
            refused.message
        );
        assert!(refused.identity.is_none());

        let refused = search(&member).err().unwrap();
        assert_eq!(refused.status, StatusCode::FORBIDDEN);
        assert!(
            refused.message.contains("tenant 'acme' is suspended"),
            "{}",
            refused.message
        );

        let oauth = crate::oauth::OAuth::for_test("https://db.example.com");
        let via_token = |key: &ApiKey| {
            let token = oauth.access_token_for_test(&ring.authenticate(key.expose()).unwrap());
            decide_with(&ring, Some(&oauth), "POST", "/mcp", &bearer(&token))
        };
        assert!(via_token(&live).is_ok());
        assert_eq!(
            via_token(&suspended).err().unwrap().status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            via_token(&member).err().unwrap().status,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            via_token(&expired).err().unwrap().status,
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn an_oauth_caller_holds_read_alone() {
        let (key, config) = key_for(Role::Writer, None);
        let ring = ring(vec![config]);
        let entry = ring.authenticate(key.expose()).unwrap();
        let via_token = McpCaller {
            authz: Authz::Key(Arc::clone(&entry)),
            peer: None,
            read_only: true,
        };
        assert!(via_token.has(McpCapability::Read));
        assert!(!via_token.has(McpCapability::Write));
        assert!(!via_token.has_on(McpCapability::Write, "docs"));
        let via_key = McpCaller {
            authz: Authz::Key(entry),
            peer: None,
            read_only: false,
        };
        assert!(via_key.has(McpCapability::Write));
    }

    #[tokio::test]
    async fn the_401_on_mcp_points_to_the_resource_metadata() {
        use tower::ServiceExt as _;

        let (_, config) = key_for(Role::Reader, None);
        let gate = GateState {
            keyring: KeyReloader::for_test(ring(vec![config])),
            audit: crate::audit::AuditSink::disabled(),
            oauth: Some(Arc::new(crate::oauth::OAuth::for_test(
                "https://db.example.com",
            ))),
        };
        let app = axum::Router::new()
            .route("/mcp", axum::routing::post(|| async { StatusCode::OK }))
            .route("/_indexes", axum::routing::get(|| async { StatusCode::OK }))
            .layer(axum::middleware::from_fn_with_state(gate, authorize));
        let challenge = |method: &str, uri: &str, token: Option<&str>| {
            let mut request = Request::builder()
                .method(method)
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap();
            if let Some(token) = token {
                *request.headers_mut() = bearer(token);
            }
            let app = app.clone();
            async move {
                let response = app.oneshot(request).await.unwrap();
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
                response.headers()[header::WWW_AUTHENTICATE]
                    .to_str()
                    .unwrap()
                    .to_string()
            }
        };

        assert_eq!(
            challenge("POST", "/mcp", None).await,
            "Bearer realm=\"cameodb\", resource_metadata=\"https://db.example.com/.well-known/oauth-protected-resource/mcp\""
        );
        assert!(
            challenge("POST", "/mcp", Some("cameo_at1_e30.AAAA"))
                .await
                .ends_with(", error=\"invalid_token\"")
        );
        assert_eq!(
            challenge("GET", "/_indexes", None).await,
            "Bearer realm=\"cameodb\""
        );
    }
}
