//! Reading documents out: one search, and the streaming form of it.

use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Deserializer};
use tracing::debug;

use crate::cluster_coordinator::OperationType;
use crate::http_server::body::ApiJson;
use crate::http_server::caller_of;
use crate::http_server::error::AppError;
use crate::node::{ClientOp, SearchWindow};
use crate::query::parse_query_keywords;
use crate::ratelimit::{Caller, Verdict};
use crate::state::AppState;
use storage::{SortOrder, SortSpec, grep::GrepSpec};

/// Search request payload. A key it does not know is refused: a misspelt option, taken for one not
/// given, answered another search than the one asked for.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchPayload {
    pub query: String,
    pub limit: Option<usize>,
    /// How many ordered hits to skip before the first one returned (paging offset).
    ///
    /// Accepted by `_search` and refused by `_search/stream`, which has no page to take — see
    /// [`search_stream_handler`].
    pub offset: Option<usize>,
    /// Optional list of fields to return (field projection)
    pub fields: Option<Vec<String>>,
    /// Optional sort specification
    #[serde(default, deserialize_with = "asked_sort")]
    pub sort: Option<SortSpec>,
    /// Most elements kept of each array in a hit. Absent is the node's
    /// `[search] default_array_limit`; past `[security.limits] max_array_limit` is refused.
    pub array: Option<usize>,
    /// Most characters kept of each string in a hit; a hit that lost some names them in
    /// `_truncated_strings` with their original lengths. Absent keeps every string whole.
    pub chars: Option<usize>,
    /// Whether an array `array` cuts leads with the elements the query matched. Absent is the
    /// node's `[search] match_elements_first`.
    pub matches: Option<bool>,
    /// Fields whose lowest and highest value over every matching document the answer carries
    /// as `metrics`: `{"min": [...], "max": [...]}`. With `limit: 0`, the metrics and the count
    /// alone (ROADMAP K3).
    pub metrics: Option<storage::MetricsSpec>,
    /// A regex over one field's stored text (ROADMAP Y6): `{"field", "pattern",
    /// "case_sensitive"}`. The hits are the query's documents whose text matches, each with its
    /// matching lines under `_grep`, and the answer says what was verified under `grep`.
    #[serde(default, deserialize_with = "asked_grep")]
    pub grep: Option<GrepSpec>,
}

/// [`SortSpec`] as a request gives it. The type itself also travels between nodes, where one built
/// before a key was added has to read a peer's.
#[derive(Deserialize)]
#[serde(remote = "SortSpec", deny_unknown_fields)]
struct AskedSort {
    field: String,
    #[serde(default)]
    order: SortOrder,
}

/// [`GrepSpec`] as a request gives it; see [`AskedSort`].
#[derive(Deserialize)]
#[serde(remote = "GrepSpec", deny_unknown_fields)]
struct AskedGrep {
    field: String,
    pattern: String,
    #[serde(default)]
    case_sensitive: bool,
}

fn asked_sort<'de, D: Deserializer<'de>>(body: D) -> Result<Option<SortSpec>, D::Error> {
    #[derive(Deserialize)]
    struct Asked(#[serde(with = "AskedSort")] SortSpec);
    Ok(Option::<Asked>::deserialize(body)?.map(|asked| asked.0))
}

fn asked_grep<'de, D: Deserializer<'de>>(body: D) -> Result<Option<GrepSpec>, D::Error> {
    #[derive(Deserialize)]
    struct Asked(#[serde(with = "AskedGrep")] GrepSpec);
    Ok(Option::<Asked>::deserialize(body)?.map(|asked| asked.0))
}

/// Handler for standard search operations
pub(super) async fn search_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    ApiJson(payload): ApiJson<SearchPayload>,
) -> Result<Response, AppError> {
    // The same token bucket the MCP surface has, charged to the same subject the gate decided
    // on, off by the same default (`tool_calls_per_minute: 0` means `Verdict::Allow`). A search
    // is one unit of work, so the cost is one — matching what the MCP `search` tool charges.
    let caller = caller_of(caller);
    if let Verdict::Deny { retry_after_secs } = state.rate_limiter.check(&caller, 1) {
        return Err(AppError::too_many_requests_in(
            "Search rate limit exceeded.",
            retry_after_secs,
        ));
    }

    // Parse query string for embedded limit/offset/return/sort/min()/max() clauses
    let inline = parse_query_keywords(&payload.query);
    let cleaned_query = inline.query;

    // Explicit payload fields override parsed values
    let final_limit = payload.limit.or(inline.limit);
    let final_offset = payload.offset.or(inline.offset);
    let final_fields = payload.fields.or(inline.fields);
    let final_sort = payload.sort.or(inline.sort);
    let final_metrics = payload.metrics.or(inline.metrics);
    let final_grep = payload.grep.or(inline.grep);
    let array_limit = state
        .checked_array_limit(payload.array.or(inline.array))
        .map_err(AppError::bad_request)?;
    let chars = payload.chars.or(inline.chars);
    let match_elements = state.match_elements(payload.matches.or(inline.matches));

    // The ceiling is enforced here, not only on the MCP tools. `max_search_limit` is the node's
    // bound on how much one search may fetch, and the HTTP surface can ask for exactly the same
    // work — a deep `offset` more cheaply than a large `limit`, since it looks like a request
    // for ten documents. An unbounded window is an allocation the caller chooses the size of.
    let window = SearchWindow::checked(
        final_limit,
        final_offset,
        state.router.default_search_limit(),
        state.max_search_limit,
    )
    .map_err(AppError::bad_request)?;

    // `debug`, not `info`: one formatted line per search at the level operators run, and it
    // puts the caller's query text in the log — the request span already carries the route.
    debug!(
        "Search request - index: {}, query: {}, limit: {}, offset: {}, fields: {:?}, array: {}",
        index, cleaned_query, window.limit, window.offset, final_fields, array_limit
    );

    // Only the audit layer wants this, and only when configured to keep it — a clone of
    // every query string on every search would otherwise be pure cost.
    let audited_query = state
        .audit
        .records_query_text()
        .then(|| cleaned_query.clone());

    // The resolved window travels, rather than the caller's two `Option`s: the default and the
    // bound have been applied once, here, and every layer below reads the same numbers back.
    let client_op = ClientOp::Search {
        spent_ms: None,
        wait_ms: None,
        index,
        query: cleaned_query,
        limit: Some(window.limit),
        offset: Some(window.offset),
        fields: final_fields,
        sort: final_sort,
        array_limit: Some(array_limit),
        match_elements,
        metrics: final_metrics,
        grep: final_grep,
    };

    let mut result = state
        .router
        .route_and_handle(client_op, None, OperationType::Read)
        .await
        .map_err(AppError::from_route)?;
    if let Some(max) = chars {
        crate::query::cap_hit_strings(&mut result, max);
    }

    // Handed to the auth middleware on the way out. It writes the request's single audit
    // record and cannot read a body — by the time it runs again this handler has consumed
    // it — so the one thing it cannot discover for itself travels on the response.
    let mut response = Json(result).into_response();
    if let Some(query) = audited_query {
        response
            .extensions_mut()
            .insert(crate::authz::AuditedQuery(query));
    }
    Ok(response)
}

/// Handler for streaming search operations
///
/// Uses `route_and_handle_stream` to obtain a bounded `mpsc::Receiver` that
/// yields individual NDJSON lines (one per hit, plus a `_footer` metadata line).
/// The search runs before the response starts, so a refusal — an index that does not exist
/// among them — answers with its own status rather than a `200` that carries it. The answer
/// is then written one line at a time, each flushed as the client reads.
///
/// An `offset` is refused rather than ignored. A stream delivers the whole result as it is
/// produced, so there is no page to take — and a caller that paged over this route would
/// receive the first page every time, with nothing in the response saying so. Refusing costs
/// that caller one error; ignoring costs them a silently wrong answer per request.
pub(super) async fn search_stream_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    ApiJson(payload): ApiJson<SearchPayload>,
) -> Result<Response, AppError> {
    // Same rate limit as the non-streaming search, for the same reason.
    let caller = caller_of(caller);
    if let Verdict::Deny { retry_after_secs } = state.rate_limiter.check(&caller, 1) {
        return Err(AppError::too_many_requests_in(
            "Search rate limit exceeded.",
            retry_after_secs,
        ));
    }

    // Parse query string for embedded limit/return/sort/min()/max() clauses
    let inline = parse_query_keywords(&payload.query);
    let cleaned_query = inline.query;

    // Explicit payload fields override parsed values
    let final_limit = payload.limit.or(inline.limit);
    let final_fields = payload.fields.or(inline.fields);
    let final_sort = payload.sort.or(inline.sort);
    let final_metrics = payload.metrics.or(inline.metrics);
    let final_grep = payload.grep.or(inline.grep);
    let array_limit = state
        .checked_array_limit(payload.array.or(inline.array))
        .map_err(AppError::bad_request)?;
    let match_elements = state.match_elements(payload.matches.or(inline.matches));

    // Refused rather than ignored, as an offset is: the stream writes each hit as the shard
    // built it, and a cap asked for and silently not applied is a larger answer than the
    // caller planned for.
    if payload.chars.or(inline.chars).is_some() {
        return Err(AppError::bad_request(format!(
            "chars cannot be used with a streaming search: the stream writes each hit as it is \
             built. Use POST /api/{index}/search, or project the fields you need with `fields`."
        )));
    }

    if let Some(offset) = payload.offset.or(inline.offset).filter(|off| *off > 0) {
        return Err(AppError::bad_request(format!(
            "offset {offset} cannot be used with a streaming search: the stream carries every \
             hit as it is produced, so there is no page to skip to. Use POST \
             /api/{index}/search for a page, or read the stream and skip what you do not want."
        )));
    }

    // The limit still applies, and the same ceiling bounds it.
    let window = SearchWindow::checked(
        final_limit,
        None,
        state.router.default_search_limit(),
        state.max_search_limit,
    )
    .map_err(AppError::bad_request)?;

    // `debug`, as the plain search logs it: the caller's query text has no place in the log at
    // the level operators run, and the audit record below is where it is kept when asked for.
    debug!(
        "Stream request - index: {}, query: {}, limit: {}, fields: {:?}",
        index, cleaned_query, window.limit, final_fields
    );
    let audited_query = state
        .audit
        .records_query_text()
        .then(|| cleaned_query.clone());

    // The first `limit` hits: a stream has no page to take, and the route refuses an offset.
    let client_op = ClientOp::Search {
        spent_ms: None,
        wait_ms: None,
        index,
        query: cleaned_query,
        limit: Some(window.limit),
        offset: None,
        fields: final_fields,
        sort: final_sort,
        array_limit: Some(array_limit),
        match_elements,
        metrics: final_metrics,
        grep: final_grep,
    };

    // The search runs here, so a refusal answers with its own status; only the answer streams.
    let rx = state
        .router
        .route_and_handle_stream(client_op, None, OperationType::Read)
        .await
        .map_err(AppError::from_route)?;

    // Wrap the receiver into a Stream that axum can serve as a response body
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    let body = Body::from_stream(stream);

    let mut resp = Response::new(body);
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    // The hits are written after this returns, so the request's concurrency permit has to
    // outlive the handler: see `hold_permit_for_streamed_body`.
    resp.extensions_mut().insert(super::routes::StreamedBody);
    if let Some(query) = audited_query {
        resp.extensions_mut()
            .insert(crate::authz::AuditedQuery(query));
    }
    Ok(resp)
}
