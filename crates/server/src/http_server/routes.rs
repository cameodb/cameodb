//! Every route this node exposes, and the middleware stack in front of them.
//!
//! One file on purpose. The layer order below is a security property — the body limit is applied
//! after decompression so a compression bomb is measured expanded, the auth gate sits inside CORS,
//! and the concurrency guard exempts the liveness path — and an order spread across files is an
//! order nobody can read. `crate::authz` also parses this file to prove that every mounted route
//! has a row in its authorization table, which is why mounting happens here and nowhere else.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    http::{HeaderName, HeaderValue, StatusCode, header},
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
};
use cameodb_mcp::{
    MCP_PROTOCOL_VERSION_HEADER, MCP_SESSION_ID_HEADER, McpShutdownHandle, mcp_router,
};
use futures::StreamExt;
use tower_http::{
    catch_panic::CatchPanicLayer,
    compression::CompressionLayer,
    cors::{AllowOrigin, CorsLayer},
    decompression::RequestDecompressionLayer,
    limit::RequestBodyLimitLayer,
    timeout::TimeoutLayer,
    trace::TraceLayer,
};
use tracing::{info, warn};

use crate::http_server::HEALTH_PATH;
use crate::http_server::admin::{
    admin_audit_handler, admin_index_commit_handler, admin_index_evict_writer_handler,
    admin_index_merge_handler, admin_keys_reload_handler, admin_memory_handler,
    admin_memory_purge_handler, admin_workers_handler,
};
use crate::http_server::browser_guard::{self, BrowserGuard};
use crate::http_server::catalogue::{
    create_config_handler, delete_index_handler, get_config_handler, list_cluster_indexes_handler,
    list_indexes_handler, update_schema_handler,
};
use crate::http_server::door::{DoorClass, DoorPermits, drain_refused_body, is_for_the_operator};
use crate::http_server::error::AppError;
use crate::http_server::health::health_handler;
use crate::http_server::oauth::{
    authorization_server_handler, authorize_page_handler, authorize_submit_handler,
    protected_resource_handler, register_handler, token_handler,
};
use crate::http_server::search::{search_handler, search_stream_handler};
use crate::http_server::shapes::{
    get_shape_handler, list_shapes_handler, put_shape_handler, reset_shape_handler,
};
use crate::http_server::shed::{self, ShedLog};
use crate::http_server::studio::{
    console_file_handler, console_page_handler, list_files_handler, put_files_handler,
    reset_files_handler, studio_file_handler, studio_page_handler, to_console_handler,
    to_studio_handler,
};
use crate::http_server::tenants::{
    adopt_index_handler, create_key_handler, create_tenant_key_handler, delete_group_handler,
    delete_tenant_handler, get_group_handler, get_tenant_handler, list_groups_handler,
    list_keys_handler, list_tenants_handler, put_group_handler, put_tenant_handler,
    release_index_handler, revoke_key_handler, revoke_tenant_key_handler, update_key_handler,
    update_tenant_key_handler,
};
use crate::http_server::texts::{
    get_text_handler, list_texts_handler, put_text_handler, reset_text_handler,
};
use crate::http_server::write::{
    bulk_delete_handler, bulk_write_handler, delete_by_query_handler, delete_document_handler,
    write_handler,
};
use crate::http_server::write_stream::write_stream_handler;
use crate::node::{OpClass, REQUEST_STARTED_AT};
use crate::state::AppState;

/// What the surface in front of the handlers is configured with.
///
/// Named rather than passed as a run of positional arguments: five of these are numbers or
/// booleans, two of them are derived from other settings rather than read straight out of the
/// file, and a transposition among them is the kind that compiles. `max_body_size_mb` next to
/// `max_concurrent_requests` is the pair that matters most — swapped, the node would accept
/// enormous bodies four at a time.
pub struct RouterConfig<'a> {
    /// Maximum request body size in MB. Derived from `limits.max_record_size_mb` unless pinned.
    pub max_body_size_mb: usize,
    /// Allowed CORS origins, from `[network.http]`.
    pub cors_allowed_origins: &'a [String],
    /// Names this node answers to with authentication off, from `[network.http]`, beside the
    /// ones no web page can hold and `bind_address`. See `browser_guard`.
    pub allowed_hosts: &'a [String],
    /// What the HTTP listener is bound to: when it is a name, one the node answers to.
    pub bind_address: &'a str,
    /// Maximum concurrent in-flight HTTP requests.
    pub max_concurrent_requests: usize,
    /// How long one request may take before it is answered `408`. Also derived.
    pub request_timeout_secs: u64,
    /// Whether `/_admin/*` is mounted at all.
    pub admin_enabled: bool,
    /// The `[mcp]` section: which of the MCP transport is mounted, and session lifetime.
    pub mcp: &'a crate::config::McpConfig,
}

/// Creates the main HTTP router with all endpoints and middleware
///
/// # Arguments
/// * `state` - Application state with actor references; `state.keyring` is the live ring
///   the authorization gate decides against and `/_admin/keys/reload` swaps
/// * `config` - See [`RouterConfig`]
pub fn create_router(state: AppState, config: &RouterConfig<'_>) -> (Router, McpShutdownHandle) {
    let &RouterConfig {
        max_body_size_mb,
        cors_allowed_origins,
        allowed_hosts,
        bind_address,
        max_concurrent_requests,
        request_timeout_secs,
        admin_enabled,
        mcp,
    } = config;
    let pages = state.pages;

    let body_limit_bytes = max_body_size_mb * 1024 * 1024;
    let (mcp_routes, mcp_handle) = mcp_router::<AppState>(mcp.transport());
    // The gate writes to the same sink the handlers do, so a request produces one record
    // whichever layer had the last word about it. The keyring is shared the same way: the
    // handle the gate reads is the one `/_admin/keys/reload` swaps.
    let audit = Arc::clone(&state.audit);
    let keyring = Arc::clone(&state.keyring);
    let oauth = state.oauth.clone();
    let browser_guard = BrowserGuard::new(
        Arc::clone(&keyring),
        allowed_hosts,
        bind_address,
        cors_allowed_origins,
    );

    // Concurrency limiter: rejects with 503 when too many requests are in flight.
    //
    // The liveness endpoint is exempt. Sharing the semaphore with it meant a node under
    // load answered its own health check with 503, so a load balancer would evict a node
    // that was merely busy — turning local overload into a cluster-wide outage.
    //
    // Beside it, and tighter: a permit count is a bound on requests, not on the work they
    // imply. At 3,000 permits against a node that serves ~730 searches/s, a full house is
    // about four seconds of backlog against a one-second budget, so most of what the
    // semaphore admits is already doomed — it just takes a body read, a parse and a trip to a
    // worker to find out. `QueueLoad` is the pool's own estimate of that backlog, and asking
    // it here refuses the same request for the price of a few atomic loads. See ROADMAP F7.
    //
    // The permits are split by what a request is — see `door`: searches and writes each have a
    // share of the count they cannot pass, so a flood of one leaves room for the other.
    let door = DoorPermits::new(max_concurrent_requests);
    let queue_load = state.queue_load.clone();
    let concurrency_guard = from_fn(move |req: axum::extract::Request, next: Next| {
        let door = door.clone();
        let queue_load = queue_load.clone();
        async move {
            // Health checks may arrive with or without a trailing slash; exempt them all so a
            // load balancer's probe is never starved out by ordinary traffic.
            let path = req.uri().path().trim_end_matches('/');
            if path == HEALTH_PATH {
                return next.run(req).await;
            }
            // What an operator needs in an overload passes the backlog gate, though not the
            // permits: see `is_for_the_operator`.
            if !is_for_the_operator(path)
                && let Some(load) = queue_load.as_ref()
                && let Some(predicted) = load.would_refuse(OpClass::Any)
            {
                // `refuse` counts it and builds the one refusal text — the dispatch path
                // answers with the same error, so the two layers cannot drift.
                let err = load.refuse(predicted);
                return refuse_at_the_door(req, AppError::from_route(err)).await;
            }
            let class = DoorClass::of(req.method(), path);
            match door.try_admit(class) {
                Ok(permit) => hold_permit_for_streamed_body(next.run(req).await, permit),
                // A second: without a `Retry-After`, clients retry immediately and deepen
                // the overload.
                Err(full) => refuse_at_the_door(req, AppError::overloaded(full.message(), 1)).await,
            }
        }
    });

    let cors_layer = cors_layer(cors_allowed_origins, oauth.is_some());

    // `/mcp` is mounted unless an operator turned it off, in which case the routes are absent
    // rather than refusing — the same reasoning as `admin_enabled` below. The handle is still
    // returned so shutdown has one code path either way; it drains an empty registry.
    let router = Router::new();
    let router = if mcp.enabled {
        router
            .nest("/mcp", mcp_routes)
            // What those routes tell an agent, edited. Outside `/_admin`, which the `external`
            // profile withholds: a production node's texts are edited too.
            .route("/_mcp/texts", get(list_texts_handler))
            .route(
                "/_mcp/texts/{name}",
                get(get_text_handler)
                    .put(put_text_handler)
                    .delete(reset_text_handler),
            )
            .route("/_mcp/shapes", get(list_shapes_handler))
            .route(
                "/_mcp/shapes/{name}",
                get(get_shape_handler)
                    .put(put_shape_handler)
                    .delete(reset_shape_handler),
            )
    } else {
        info!("MCP disabled: /mcp routes are not mounted");
        router
    };
    let router = router
        // API routes
        .route("/api/{index}/search", post(search_handler))
        .route("/api/{index}/search/stream", post(search_stream_handler))
        .route("/api/{index}/document", put(write_handler))
        .route("/api/{index}/document", delete(delete_document_handler))
        .route("/api/{index}/document/stream", post(write_stream_handler))
        .route("/api/{index}/_bulk", post(bulk_write_handler))
        .route("/api/{index}/_bulk/delete", post(bulk_delete_handler))
        .route("/api/{index}/delete", post(delete_by_query_handler))
        .route("/api/{index}/_config", put(create_config_handler))
        .route("/api/{index}/_config", get(get_config_handler))
        // Schema maintenance
        .route("/api/{index}/_schema", patch(update_schema_handler))
        // Index management
        .route("/api/{index}", delete(delete_index_handler))
        .route("/_indexes", get(list_indexes_handler))
        .route("/_cluster/_indexes", get(list_cluster_indexes_handler))
        // Tenants and their keys: mounted whatever `admin_enabled` says, since a node facing
        // the internet runs with /_admin off and is where tenants are provisioned.
        .route("/_keys", get(list_keys_handler).post(create_key_handler))
        .route(
            "/_keys/{key_id}",
            patch(update_key_handler).delete(revoke_key_handler),
        )
        .route("/_tenants", get(list_tenants_handler))
        .route(
            "/_tenants/{tenant}",
            get(get_tenant_handler)
                .put(put_tenant_handler)
                .delete(delete_tenant_handler),
        )
        .route("/_tenants/{tenant}/keys", post(create_tenant_key_handler))
        .route(
            "/_tenants/{tenant}/keys/{key_id}",
            patch(update_tenant_key_handler).delete(revoke_tenant_key_handler),
        )
        .route(
            "/_tenants/{tenant}/indexes/{index}",
            put(adopt_index_handler).delete(release_index_handler),
        )
        .route("/_groups", get(list_groups_handler))
        .route(
            "/_groups/{group}",
            get(get_group_handler)
                .put(put_group_handler)
                .delete(delete_group_handler),
        )
        // Health check
        .route(HEALTH_PATH, get(health_handler))
        .fallback(fallback_handler);

    // Admin endpoints are mounted only when enabled, so a disabled admin API is absent
    // rather than merely refusing — nothing to probe, nothing to accidentally re-enable
    // with a misconfigured guard.
    let router = if admin_enabled {
        router
            .route("/_admin/memory", get(admin_memory_handler))
            .route("/_admin/memory/purge", post(admin_memory_purge_handler))
            .route("/_admin/workers", get(admin_workers_handler))
            .route("/_admin/audit", get(admin_audit_handler))
            .route("/_admin/keys/reload", post(admin_keys_reload_handler))
            .route(
                "/_admin/index/{index}/commit",
                post(admin_index_commit_handler),
            )
            .route(
                "/_admin/index/{index}/merge",
                post(admin_index_merge_handler),
            )
            .route(
                "/_admin/index/{index}/evict-writer",
                post(admin_index_evict_writer_handler),
            )
    } else {
        info!("Admin API disabled: /_admin/* routes are not mounted");
        router
    };

    // The files of Studio and of the Console, public: each page asks for a key and holds nothing
    // until it has one. Absent when off, as the admin API is.
    let router = if pages.studio {
        router
            .route("/", get(to_studio_handler))
            .route("/studio", get(to_studio_handler))
            .route("/studio/", get(studio_page_handler))
            .route("/studio/{file}", get(studio_file_handler))
            .route(
                "/_studio/files",
                get(list_files_handler)
                    .put(put_files_handler)
                    .delete(reset_files_handler),
            )
    } else {
        info!("Studio disabled: /studio and /_studio are not mounted");
        router
    };
    let router = if pages.console {
        let router = router
            .route("/console", get(to_console_handler))
            .route("/console/", get(console_page_handler))
            .route("/console/{file}", get(console_file_handler));
        // The way in to a node without Studio.
        if pages.studio {
            router
        } else {
            router.route("/", get(to_console_handler))
        }
    } else {
        info!("Console disabled: /console is not mounted");
        router
    };

    // OAuth for MCP clients, mounted only when `[security.oauth]` is on — absent otherwise, as
    // the admin API is. Public in the gate's table: a client calls these before it holds
    // anything, and what each one checks is its own protection.
    let router = if oauth.is_some() {
        router
            .route(
                "/.well-known/oauth-protected-resource",
                get(protected_resource_handler),
            )
            .route(
                "/.well-known/oauth-protected-resource/mcp",
                get(protected_resource_handler),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(authorization_server_handler),
            )
            .route("/oauth/register", post(register_handler))
            .route(
                "/oauth/authorize",
                get(authorize_page_handler).post(authorize_submit_handler),
            )
            .route("/oauth/token", post(token_handler))
    } else {
        router
    };

    // A route that panics on demand, so the panic-isolation smoke test can prove the catch layer
    // turns a handler panic into a 500 against the built binary. Absent unless the feature is on.
    #[cfg(feature = "fault-injection")]
    let router = router.route("/__fault/panic", get(fault_panic_handler));

    let router = router
        .with_state(state)
        // Response compression (outermost for responses) — and reachable only since the
        // response-side decompression layer that used to sit outside it came out. That one
        // filled in `accept-encoding: br` on any request lacking one and then inflated the
        // reply again on the way out, so this layer compressed every response and nothing
        // compressed ever left the process.
        .layer(CompressionLayer::new())
        // Decompressed-size limit for body *extractors* (Json/Bytes/String). Sits inside the
        // decompression layer below, so a compression bomb is measured expanded rather than
        // compressed. An extractor-level limit only: it does not count bytes off the socket,
        // which is what RequestBodyLimitLayer does, and it never reaches a handler taking a
        // raw `Body`. The NDJSON stream handler is that handler, and counts its own
        // decompressed bytes against the same allowance — see `AppState::max_body_size_bytes`.
        .layer(DefaultBodyLimit::max(body_limit_bytes))
        // Inflate compressed request bodies: gzip, deflate and brotli. This is the
        // request-side layer; `DecompressionLayer`, which stood here before, is the
        // response-side one. A compressed request body therefore reached the handler as bytes,
        // for every codec, and the two comments here that said otherwise were simply wrong. An
        // encoding outside the set above is refused with 415 rather than parsed as text.
        .layer(RequestDecompressionLayer::new())
        // Wire-level limit: counts bytes as they arrive and returns 413 once the cap is
        // passed, regardless of how the handler consumes the body. This is the only guard
        // that covers handlers taking a raw `Body` (the streaming ingest path), which
        // `DefaultBodyLimit` never applied to.
        .layer(RequestBodyLimitLayer::new(body_limit_bytes))
        // Concurrency guard — reject excess requests with 503
        .layer(concurrency_guard)
        // Stamp request arrival for the deadline checks downstream: the admission gate above,
        // the dispatch path, and the worker dequeue check all measure spent budget against
        // this instant. Just inside the timeout layer, so the stamp and the client's deadline
        // start together — a request that spent its budget being received (a max-size record
        // at the derived timeout) is refused as stale work rather than given a fresh budget.
        .layer(from_fn(
            |req: axum::extract::Request, next: Next| async move {
                REQUEST_STARTED_AT
                    .scope(Instant::now(), next.run(req))
                    .await
            },
        ))
        // Bound how long a single request may occupy a concurrency permit. Without this,
        // `max_concurrent_requests` trickle-fed connections hold every permit forever and
        // the limit meant to prevent a DoS becomes the mechanism for one.
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(request_timeout_secs),
        ))
        // Authentication and authorization. Inside CORS, so a browser preflight — which
        // never carries `Authorization` — still gets its headers; outside everything below,
        // so a flood of unauthenticated requests neither takes a concurrency permit nor has
        // a body buffered on its behalf.
        .layer(axum::middleware::from_fn_with_state(
            crate::authz::GateState {
                keyring,
                audit,
                oauth,
            },
            crate::authz::authorize,
        ))
        .layer(cors_layer)
        // With authentication off, refuse what only a web page would send: another site's name in
        // `Host`, or another site's page changing something. Outside CORS, whose answer to a
        // preflight is not one to give a request for somebody else's host.
        .layer(axum::middleware::from_fn_with_state(
            browser_guard,
            browser_guard::guard,
        ))
        // Convert a panic in a handler or any inner layer into a 500 rather than a dropped
        // connection. Placed just inside the trace layer, so a caught panic is logged as a
        // normal 500 response and outside every other layer, so a panic in auth, the
        // concurrency guard or a body limit is caught too. A search panic is already contained
        // at the read pool; this covers the async handlers that never reach it. It relies on the
        // release profile unwinding — under the old `panic = "abort"` there was nothing to catch.
        .layer(CatchPanicLayer::custom(handle_panic))
        // Outermost, so it sees every response — the door's and the concurrency guard's 503s,
        // the timeout's 408s and the limiter's 429s included — and counts refusals into one
        // periodic summary instead of logging each one. See `shed`.
        .layer({
            let shed = ShedLog::new(shed::REPORT_INTERVAL);
            TraceLayer::new_for_http()
                .on_response(shed.clone())
                .on_failure(shed)
        });

    (router, mcp_handle)
}

/// The OAuth endpoints any origin may call: discovery, registration and the token exchange.
/// Not the approval page, which a browser navigates to rather than fetches.
fn is_open_oauth_path(path: &str) -> bool {
    matches!(
        path,
        "/.well-known/oauth-protected-resource"
            | "/.well-known/oauth-protected-resource/mcp"
            | "/.well-known/oauth-authorization-server"
            | "/oauth/register"
            | "/oauth/token"
    )
}

/// Panic on request, so the smoke test can prove a handler panic is caught. Feature-gated, so a
/// shipped binary never mounts it.
#[cfg(feature = "fault-injection")]
async fn fault_panic_handler() -> axum::response::Response {
    panic!("fault-injection: handler panic");
}

/// The CORS layer as configured. `CameoDbConfig::validate` has already rejected "*"
/// mixed with specific origins, and origins that are not valid header values, so the parse
/// below cannot silently drop an entry and turn a configured allow-list into deny-all.
///
/// An empty list is not rejected there — it is the default, and deny-all is what it means.
/// CORS governs browsers only, so no API or MCP client is affected.
fn cors_layer(cors_allowed_origins: &[String], open_oauth: bool) -> CorsLayer {
    if cors_allowed_origins.iter().any(|o| o == "*") {
        warn!("CORS: allowing any origin (cors_allowed_origins = [\"*\"])");
        CorsLayer::permissive()
    } else {
        let origins: Vec<HeaderValue> = cors_allowed_origins
            .iter()
            .filter_map(|o| o.parse::<HeaderValue>().ok())
            .collect();
        if origins.is_empty() {
            info!("CORS: no origins configured; browsers get no cross-origin access");
        } else {
            info!(origins = ?cors_allowed_origins, "CORS: restricting to configured origins");
        }
        // The OAuth endpoints a browser-based MCP client calls with `fetch` answer any origin,
        // whatever the list says: they hold nothing a credentialed request could reach, and a
        // client cannot be expected to be on an operator's list before it has registered.
        // Credentials stay disallowed, so no cookie or key rides along.
        CorsLayer::new()
            .allow_origin(AllowOrigin::predicate(move |origin, parts| {
                origins.contains(origin) || (open_oauth && is_open_oauth_path(parts.uri.path()))
            }))
            .allow_methods([
                axum::http::Method::GET,
                axum::http::Method::POST,
                axum::http::Method::PUT,
                axum::http::Method::PATCH,
                axum::http::Method::DELETE,
            ])
            // `mcp-session-id` is required by the MCP Streamable HTTP transport: the
            // client sends it on every follow-up request and must be able to read it off
            // the initialize response, so it has to be both allowed and exposed. Without
            // that, restricting origins silently breaks every browser-based MCP client. So does
            // leaving out `mcp-protocol-version`, which one sends once it has agreed a revision.
            //
            // `If-Match` is how an edit names the revision it was made on, and `Retry-After` is
            // when a refused request may come back.
            .allow_headers([
                header::CONTENT_TYPE,
                header::AUTHORIZATION,
                header::ACCEPT,
                header::IF_MATCH,
                HeaderName::from_static(MCP_SESSION_ID_HEADER),
                HeaderName::from_static(MCP_PROTOCOL_VERSION_HEADER),
            ])
            .expose_headers([
                header::ETAG,
                header::RETRY_AFTER,
                HeaderName::from_static(MCP_SESSION_ID_HEADER),
            ])
    }
}

/// Marks a response whose body is produced after the handler returns — a streaming search —
/// so the concurrency guard keeps the request's permit until the body ends.
#[derive(Clone, Copy)]
pub(crate) struct StreamedBody;

/// Answer a request the door will not admit: `503`, when to come back, and why.
///
/// The request's body is read first, within [`drain_refused_body`]'s bounds, so the client
/// reads the refusal rather than finding the connection closed under the body it was still
/// sending. A body left unread closes the connection, and the response says so.
async fn refuse_at_the_door(req: axum::extract::Request, refusal: AppError) -> Response {
    let drained = drain_refused_body(req).await;
    let mut response = refusal.into_response();
    if !drained {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

/// Release `permit` with `response`, or, for a [`StreamedBody`], only once its body is done.
///
/// A permit held by the guard ends when the handler returns, which for an ordinary response
/// is when the work is done. A streaming search returns a body that has not been produced yet,
/// and the search and the sending run after that — so its work ran outside the one bound on
/// how many requests may be in flight, and a caller could open streams without limit. Moved
/// into the body, the permit lasts as long as the stream: to its end, to the client leaving,
/// or to the search giving up on a client that stopped reading.
fn hold_permit_for_streamed_body<P: Send + 'static>(response: Response, permit: P) -> Response {
    if response.extensions().get::<StreamedBody>().is_none() {
        return response;
    }
    let (parts, body) = response.into_parts();
    let body = axum::body::Body::from_stream(body.into_data_stream().map(move |chunk| {
        let _held = &permit;
        chunk
    }));
    Response::from_parts(parts, body)
}

/// Turn a caught handler panic into the same masked 500 an unclassified error answers with.
///
/// The panic payload is logged for an operator and withheld from the caller — a panic message can
/// carry internals, and the caller can act on none of it. A JSON `{"error":"Internal server
/// error"}` matches what [`crate::http_server::error::AppError`] returns for a server fault, so a
/// panicked request is indistinguishable on the wire from any other 500.
fn handle_panic(panic: Box<dyn std::any::Any + Send + 'static>) -> axum::response::Response {
    let detail = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("<non-string panic payload>");
    tracing::error!(panic = %detail, "request handler panicked; answering 500");

    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": "Internal server error" })),
    )
        .into_response()
}

/// Fallback handler for 404/405 to return JSON error shape
///
/// Echoes the path only, not the query string: the audit layer strips the query from its
/// records, and the trace layer logs this body in full — so echoing the raw URI here would
/// put the query string (which may carry tokens or other secrets) into both.
pub(super) async fn fallback_handler(uri: axum::http::Uri) -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({
            "error": "Not Found",
            "path": uri.path()
        })),
    )
}

#[cfg(test)]
mod tests {
    use super::handle_panic;
    use axum::http::{StatusCode, header};

    /// A caught panic answers the masked 500, and the panic text never reaches the caller.
    #[tokio::test]
    async fn a_panic_becomes_a_masked_500() {
        // The payload a `panic!("...")` produces.
        let response = handle_panic(Box::new("handler blew up on a document".to_string()));
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);

        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let json: serde_json::Value = serde_json::from_slice(&body).expect("json body");
        assert_eq!(
            json,
            serde_json::json!({ "error": "Internal server error" })
        );
        assert!(
            !String::from_utf8_lossy(&body).contains("blew up"),
            "the panic message must not reach the caller"
        );
    }

    /// A page on a configured origin can do over HTTP what the API offers: edit on the revision it
    /// read, and read when a refused request may come back. One on another origin can do nothing.
    #[tokio::test]
    async fn a_page_on_a_configured_origin_may_send_and_read_what_the_api_uses() {
        use tower::ServiceExt as _;
        let app = axum::Router::new()
            .route(
                "/_keys/{key_id}",
                axum::routing::patch(|| async { "patched" }),
            )
            .layer(super::cors_layer(
                &["https://app.example".to_string()],
                false,
            ));
        let ask = async |method: &str, origin: &str, asked: &str| {
            let request = axum::http::Request::builder()
                .method(method)
                .uri("/_keys/k1")
                .header(header::ORIGIN, origin)
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "PATCH")
                .header(header::ACCESS_CONTROL_REQUEST_HEADERS, asked)
                .body(axum::body::Body::empty())
                .expect("request");
            let answer = app.clone().oneshot(request).await.expect("an answer");
            let said = |name| {
                let value = answer
                    .headers()
                    .get(name)
                    .map(|value| value.to_str().unwrap());
                value.unwrap_or_default().to_lowercase()
            };
            (
                said(header::ACCESS_CONTROL_ALLOW_ORIGIN),
                said(header::ACCESS_CONTROL_ALLOW_HEADERS),
                said(header::ACCESS_CONTROL_EXPOSE_HEADERS),
            )
        };

        let (origin, allowed, _) = ask("OPTIONS", "https://app.example", "if-match").await;
        assert_eq!(origin, "https://app.example");
        for header in [
            "if-match",
            "authorization",
            "mcp-session-id",
            "mcp-protocol-version",
        ] {
            assert!(allowed.contains(header), "{header}: {allowed}");
        }
        let (_, _, exposed) = ask("PATCH", "https://app.example", "").await;
        for header in ["retry-after", "etag", "mcp-session-id"] {
            assert!(exposed.contains(header), "{header}: {exposed}");
        }
        assert_eq!(
            ask("OPTIONS", "https://evil.example", "if-match").await.0,
            ""
        );
    }

    /// A panic whose payload is not a string is still a 500, not a second panic.
    #[test]
    fn a_non_string_panic_is_still_a_500() {
        let response = handle_panic(Box::new(42u32));
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    /// A request turned away at the door is told so as every other refusal is: in JSON, with when to
    /// come back. The same overload from the worker pool was JSON, and this was plain text.
    #[tokio::test]
    async fn the_door_refuses_as_the_rest_of_the_api_does() {
        let request = axum::extract::Request::new(axum::body::Body::from("{}"));
        let refusal = super::AppError::overloaded("Too many concurrent requests", 3);
        let response = super::refuse_at_the_door(request, refusal).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "3");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).expect("json body"),
            serde_json::json!({ "error": "Too many concurrent requests" })
        );
    }

    /// A streamed body holds the request's concurrency permit until the body ends; any other
    /// response gives it back with the response. Without this a streaming search released its
    /// permit before running, so the node's in-flight bound did not count it.
    #[tokio::test]
    async fn a_streamed_body_holds_its_permit_until_it_ends() {
        use super::{StreamedBody, hold_permit_for_streamed_body};
        use axum::body::Body;
        use axum::response::Response;
        use std::sync::Arc;
        use tokio::sync::Semaphore;

        let sem = Arc::new(Semaphore::new(1));

        let plain = hold_permit_for_streamed_body(
            Response::new(Body::from("done")),
            sem.clone().try_acquire_owned().expect("permit"),
        );
        assert_eq!(
            sem.available_permits(),
            1,
            "an ordinary response releases at once"
        );
        drop(plain);

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(4);
        let mut response = Response::new(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(rx),
        ));
        response.extensions_mut().insert(StreamedBody);
        let streamed = hold_permit_for_streamed_body(
            response,
            sem.clone().try_acquire_owned().expect("permit"),
        );
        assert_eq!(
            sem.available_permits(),
            0,
            "the handler has returned, but the stream is still being produced"
        );

        tx.send(Ok(bytes::Bytes::from_static(b"{}\n")))
            .await
            .expect("send");
        drop(tx);
        let body = axum::body::to_bytes(streamed.into_body(), usize::MAX)
            .await
            .expect("read body");
        assert_eq!(&body[..], b"{}\n");
        assert_eq!(
            sem.available_permits(),
            1,
            "the stream ended, so the permit is back"
        );
    }
}
