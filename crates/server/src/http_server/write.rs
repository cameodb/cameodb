//! Getting documents in, one at a time and in bulk, and taking them out. A body written as it
//! arrives is [`write_stream`](super::write_stream)'s.

use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use tracing::{debug, info, warn};

use crate::cluster_coordinator::OperationType;
use crate::http_server::body::ApiJson;
use crate::http_server::error::AppError;
use crate::http_server::{caller_of, tenant_of};
use crate::node::{ClientOp, DeleteMode, DeletePayload, DeleteTally, DocPayload};
use crate::ratelimit::{Caller, Verdict};
use crate::state::AppState;

/// Charge a write of `documents` against this caller's allowance, before any of it happens.
///
/// Metered in documents rather than requests, because one request is not one unit of work on
/// this surface: `_bulk` carries thousands, and charging it the single token a search costs
/// would leave the expensive direction — the one that also grows the disk — effectively
/// unmetered. `[security.limits] write_documents_per_minute` is the allowance, and it is `0`,
/// meaning off, unless an operator sets it.
///
/// Charged up front, so a refusal leaves the index untouched and the caller has nothing to
/// reconcile. The [stream](super::write_stream) is the one route that cannot do this — its total
/// is not known until the body has been read — and charges a micro-batch at a time instead.
fn check_write_rate(state: &AppState, caller: &Caller, documents: usize) -> Result<(), AppError> {
    // Saturating rather than wrapping: a count past `u32::MAX` is charged the largest cost
    // there is, which the limiter reads as "everything the bucket holds". Wrapping would charge
    // such a request almost nothing, which is the one outcome that must not be possible.
    let cost = u32::try_from(documents).unwrap_or(u32::MAX);
    match state.rate_limiter.check_write(caller, cost) {
        Verdict::Allow => Ok(()),
        Verdict::Deny { retry_after_secs } => Err(refuse_write_rate(documents, retry_after_secs)),
    }
}

/// The refusal a spent write allowance answers with, in one place so every write route says the
/// same thing — including the streaming one, which answers it inside a summary rather than as an
/// error and would otherwise word it differently.
pub(super) fn write_rate_message(documents: usize) -> String {
    format!(
        "write rate limit exceeded: another {documents} document(s) is past this caller's \
         allowance. See [security.limits] write_documents_per_minute."
    )
}

fn refuse_write_rate(documents: usize, retry_after_secs: u64) -> AppError {
    AppError::too_many_requests_in(write_rate_message(documents), retry_after_secs)
}

/// Handler for document write operations
pub(super) async fn write_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    authz: Option<Extension<crate::authz::Authz>>,
    ApiJson(payload): ApiJson<DocPayload>,
) -> Result<Json<JsonValue>, AppError> {
    debug!("Write request - index: {}, doc_id: {}", index, payload.id);

    check_write_rate(&state, &caller_of(caller), 1)?;
    let tenant = tenant_of(authz);

    let DocPayload {
        id,
        routing_key,
        doc,
    } = payload;

    // Optimization: Default routing_key to doc_id if not present to ensure
    // Unicast routing instead of Broadcast (Scatter-Gather).
    let effective_routing_key = routing_key.or_else(|| Some(id.clone()));

    let client_op = ClientOp::Write {
        spent_ms: None,
        index,
        id,
        routing_key: effective_routing_key.clone(),
        doc,
        // A request off the wire is the first hop by definition.
        forwarded: false,
        // And decides its own schema: nothing was settled upstream to carry.
        schema_body: None,
        // Read only if this write creates the index; an existing stamp is never rewritten.
        tenant,
    };

    let result = state
        .router
        .route_and_handle(client_op, effective_routing_key, OperationType::Write)
        .await
        .map_err(AppError::from_route)?;
    Ok(Json(result))
}

/// What a delete names: the document, and optionally the shard.
#[derive(Deserialize)]
pub(super) struct DeleteDocumentParams {
    id: String,
    /// Required only where the index routes by a field that is not the document key; see
    /// `effective_delete_routing_key`, which is where a missing one is refused.
    #[serde(default)]
    routing_key: Option<String>,
}

/// Handler for removing one document by its key.
///
/// The id travels in the query string rather than in a path segment or a body, and both
/// alternatives were considered and rejected. `DELETE /api/{index}/document/{id}` would need a
/// second placeholder in `authz::match_pattern` — the matcher every request is classified by —
/// and an id is an arbitrary string, so authz reading the raw path while this handler reads the
/// decoded one means an id containing `%2F` is two different documents to the two of them. A body
/// on `DELETE` is the part proxies drop. Deleting an index already carries its parameters in the
/// query, so this is the shape the API already has.
pub(super) async fn delete_document_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    Query(params): Query<DeleteDocumentParams>,
) -> Result<Json<JsonValue>, AppError> {
    let DeleteDocumentParams { id, routing_key } = params;
    debug!("Delete request - index: {}, doc_id: {}", index, id);

    // A removal is charged like a write, and for the same reason: it is a document through the
    // writer, a commit and a merge. Cheaper to send than a write, not cheaper to serve.
    check_write_rate(&state, &caller_of(caller), 1)?;

    if id.trim().is_empty() {
        return Err(AppError::bad_request(
            "query parameter 'id' is required and cannot be empty",
        ));
    }

    // As on a write, the key doubles as the routing hint so the operation is unicast rather than
    // broadcast. Where the index routes by something other than the key this hint is wrong, and
    // the schema-aware refusal downstream is what catches that — it is the only place the schema
    // is in hand without paying for an extra lookup on every delete.
    let effective_routing_key = routing_key.clone().or_else(|| Some(id.clone()));

    let client_op = ClientOp::Delete {
        spent_ms: None,
        index,
        id,
        routing_key,
        forwarded: false,
    };

    let result = state
        .router
        .route_and_handle(client_op, effective_routing_key, OperationType::Write)
        .await
        .map_err(AppError::from_route)?;
    Ok(Json(result))
}

/// Handler for removing many documents in one request.
///
/// `POST` rather than `DELETE` because the ids are a body, and a body on `DELETE` is the part
/// proxies drop. The path keeps the `_bulk` prefix the write side uses, so the two halves of
/// bulk ingest read as a pair.
pub(super) async fn bulk_delete_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    ApiJson(docs): ApiJson<Vec<DeletePayload>>,
) -> Result<Response, AppError> {
    info!(
        "Bulk delete request - index: {}, ids: {}",
        index,
        docs.len()
    );

    if docs.is_empty() {
        return Err(AppError::bad_request(
            "no ids to delete: the body must be a non-empty array",
        ));
    }

    check_write_rate(&state, &caller_of(caller), docs.len())?;

    let client_op = ClientOp::BulkDelete {
        spent_ms: None,
        index,
        docs,
        // A request off the wire is the first hop.
        forwarded: false,
    };

    let result = state
        .router
        // No key: a bulk op runs where it was received — see `route_and_handle_inner`.
        .route_and_handle(client_op, None, OperationType::Write)
        .await
        .map_err(AppError::from_route)?;
    Ok(batch_answer(result, "items_deleted", "items_received"))
}

/// Handler for bulk write operations
pub(super) async fn bulk_write_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    authz: Option<Extension<crate::authz::Authz>>,
    ApiJson(docs): ApiJson<Vec<DocPayload>>,
) -> Result<Response, AppError> {
    info!(
        "Bulk write request - index: {}, docs: {}",
        index,
        docs.len()
    );

    check_write_rate(&state, &caller_of(caller), docs.len())?;
    let tenant = tenant_of(authz);

    let client_op = ClientOp::BulkWrite {
        spent_ms: None,
        index,
        docs,
        // A request off the wire is the first hop, and decides its own schema.
        forwarded: false,
        schema_body: None,
        tenant,
    };

    let result = state
        .router
        // No key: a bulk op runs where it was received — see `route_and_handle_inner`.
        .route_and_handle(client_op, None, OperationType::Write)
        .await
        .map_err(AppError::from_route)?;

    // The response is measured by what can actually be large in it, rather than by
    // serialising it.
    //
    // This line used to call `serde_json::to_string(&result)` for its length alone — a second
    // full pass over a response axum is about to serialise itself, into a `String` dropped on
    // the next line. On a 5 000-document batch that was the largest allocation anywhere on the
    // write path, spent on a log line, on every bulk write, at `info!`.
    //
    // A bulk response is `items_written` and one reason per item that failed, so its size is
    // its reasons plus a few dozen bytes of framing. Summing the reason lengths costs nothing
    // and is what the HTTP/2 warning below was reading a whole serialisation to learn.
    let errors = result.get("errors").and_then(|v| v.as_array());
    let error_count = errors.map(|e| e.len()).unwrap_or(0);
    let reason_bytes: usize = errors
        .map(|e| {
            e.iter()
                .map(|r| r.as_str().map(str::len).unwrap_or(0))
                .sum()
        })
        .unwrap_or(0);
    info!(
        "Bulk write completed - items written: {}, errors: {}, reason bytes: {}",
        result
            .get("items_written")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        error_count,
        reason_bytes
    );

    // If response is very large, this could cause HTTP/2 issues
    if reason_bytes > 1_000_000 {
        warn!(
            "Large bulk response ({} bytes of failure reasons across {} errors) may cause HTTP/2 issues",
            reason_bytes, error_count
        );
    }

    Ok(batch_answer(result, "items_written", "items_received"))
}

/// The answer to a request that carried many documents, from its counts: `applied` and
/// `received` name them in `result`.
///
/// `200` says every document was applied, `207` that `errors` has to be read; `status` says the
/// same in the body, and tells some from none. The reasons used to come under a `200`, which a
/// client looking at the code alone takes for the whole batch. A `4xx` or `5xx` would be wrong the
/// other way: it reads as "nothing was done", loses the reasons in most clients, and a `503` is
/// sent again whole by many. So a refusal of the request keeps those, and `207` is used however
/// many documents failed: how a load is cut into batches must not change what its answer means.
pub(super) fn batch_answer(mut result: JsonValue, applied: &str, received: &str) -> Response {
    let count = |name: &str| result[name].as_u64().unwrap_or(0);
    let (status, outcome) = match (count(applied), count(received)) {
        (applied, received) if applied >= received => (StatusCode::OK, "ok"),
        (0, _) => (StatusCode::MULTI_STATUS, "failed"),
        _ => (StatusCode::MULTI_STATUS, "partial"),
    };
    result["status"] = outcome.into();
    json_response(status, &result)
}

/// A JSON response at a given status.
///
/// Shared by the batch routes' summaries and the refusals a stream answers with when it is cut
/// short, which differ in status and in a few fields, and should not differ in anything else.
pub(super) fn json_response(status: StatusCode, body: &JsonValue) -> Response {
    // Serialising a `serde_json::Value` cannot fail, so the fallible form this replaces was
    // carrying an error arm nothing could reach.
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

/// Body of `POST /api/{index}/delete`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteByQueryPayload {
    /// The documents to delete: exact clauses only — see the API reference.
    pub query: String,
    /// Most documents deleted without `confirm`; absent is `[search] delete_max_docs`.
    pub max_docs: Option<usize>,
    /// Delete even past `max_docs`, or without the count of a shard or node that gave none: the
    /// operator has seen the count and decided.
    #[serde(default)]
    pub confirm: bool,
    /// Count what would be deleted, and delete nothing.
    #[serde(default)]
    pub dry_run: bool,
    /// Commit at the end, so search reflects the delete at once.
    #[serde(default)]
    pub refresh: bool,
}

/// What a count has missing from it, for the refusal to name; `None` when it is whole.
fn uncounted(count: &DeleteTally) -> Option<String> {
    let mut missing = Vec::new();
    match count.shards_failed {
        0 => {}
        1 => missing.push("1 shard failed".to_string()),
        failed => missing.push(format!("{failed} shards failed")),
    }
    if !count.nodes_failed.is_empty() {
        missing.push(format!("no count from {}", count.nodes_failed.join(", ")));
    }
    (!missing.is_empty()).then(|| missing.join(", "))
}

/// Handler for deleting the documents a query matches (ROADMAP S1).
///
/// Two phases across the cluster: every node counts its matches, the limit is decided once on
/// the sum, then every node deletes. Past `max_docs` without `confirm` the answer is `409` with
/// the count, and `503` when a shard or a node could not count; nothing is deleted. The count is
/// charged to the read allowance as a search is; the delete to the write allowance per document,
/// as a bulk delete is.
pub(super) async fn delete_by_query_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    ApiJson(payload): ApiJson<DeleteByQueryPayload>,
) -> Result<Response, AppError> {
    let start = std::time::Instant::now();
    let DeleteByQueryPayload {
        query,
        max_docs,
        confirm,
        dry_run,
        refresh,
    } = payload;
    if query.trim().is_empty() {
        return Err(AppError::bad_request(
            "'query' is required: name the documents to delete",
        ));
    }
    let max_docs = max_docs.unwrap_or(state.delete_max_docs);
    info!(index = %index, dry_run, confirm, "Delete by query request");

    // The count walks every shard as a search does, so it is charged as one: a dry run, or a
    // delete refused past `max_docs`, deletes nothing and would otherwise be charged nothing.
    // The delete is charged to the write allowance below, on top.
    let caller = caller_of(caller);
    if let Verdict::Deny { retry_after_secs } = state.rate_limiter.check(&caller, 1) {
        return Err(AppError::too_many_requests_in(
            "Search rate limit exceeded: a delete by query's count is charged as a search.",
            retry_after_secs,
        ));
    }

    let audited_query = state.audit.records_query_text().then(|| query.clone());
    let respond = |tally: DeleteTally, status: StatusCode, extra: JsonValue, deleting: bool| {
        // Whether everything the query matched is gone. A count — a dry run, or a refusal
        // past `max_docs` — deleted nothing, so everything it matched remains and it is never
        // complete; after a delete, false with ids left over — the request's budget ran out,
        // or a shard or node failed — and the same request sent again continues it.
        let remaining = if deleting {
            tally.remaining
        } else {
            tally.matched
        };
        let complete =
            deleting && remaining == 0 && tally.shards_failed == 0 && tally.nodes_failed.is_empty();
        let mut body = serde_json::json!({
            "matched": tally.matched,
            "deleted": tally.deleted,
            "skipped_inexact": tally.skipped_inexact,
            "remaining": remaining,
            "complete": complete,
            "max_docs": max_docs,
            "dry_run": dry_run,
            "shards": {"total": tally.shards, "failed": tally.shards_failed},
            "nodes": {"contacted": tally.nodes_contacted, "failed": tally.nodes_failed},
            "took_ms": start.elapsed().as_millis() as u64,
        });
        if !tally.errors.is_empty() {
            body["errors"] = serde_json::json!(tally.errors);
        }
        if let (JsonValue::Object(body), JsonValue::Object(extra)) = (&mut body, extra) {
            body.extend(extra);
        }
        let mut response = (status, Json(body)).into_response();
        if let Some(query) = audited_query.clone() {
            response
                .extensions_mut()
                .insert(crate::authz::AuditedQuery(query));
        }
        response
    };

    let counted = state
        .router
        .delete_by_query(&index, &query, DeleteMode::Count, false)
        .await
        .map_err(AppError::from_route)?;
    if dry_run {
        return Ok(respond(counted, StatusCode::OK, JsonValue::Null, false));
    }
    // `max_docs` is judged on the count, so a count with a shard or a node missing from it says
    // nothing about the limit — nor, at zero, that there is nothing to delete.
    if !confirm && let Some(missing) = uncounted(&counted) {
        let error = format!(
            "the documents to delete could not all be counted: {missing}; nothing was deleted. \
             Send the request again once they can be, or with \"confirm\": true to delete without \
             their count"
        );
        return Ok(respond(
            counted,
            StatusCode::SERVICE_UNAVAILABLE,
            serde_json::json!({"error": error, "code": "delete_count_incomplete"}),
            false,
        ));
    }
    if counted.matched == 0 {
        // Nothing to delete is a delete with nothing left to do.
        return Ok(respond(counted, StatusCode::OK, JsonValue::Null, true));
    }
    if counted.matched > max_docs && !confirm {
        let error = format!(
            "the query matches {} documents, above max_docs {max_docs}; nothing was deleted. \
             Send the request again with \"confirm\": true to delete them",
            counted.matched
        );
        return Ok(respond(
            counted,
            StatusCode::CONFLICT,
            serde_json::json!({"error": error, "code": "delete_limit_exceeded"}),
            false,
        ));
    }

    // Admitted on what it matched, as any write is on what it asks to write — the limiter
    // caps that at everything the bucket holds — then given back what it did not delete. A
    // delete its budget cuts short deletes less than it matched, and the request continuing
    // it matches only what is left, so each pays for what it removed. A delete that errors
    // gets nothing back: some of its rounds may have run, and it pays for what it was
    // admitted to rather than for nothing.
    check_write_rate(&state, &caller, counted.matched)?;
    let deleted = state
        .router
        .delete_by_query(&index, &query, DeleteMode::Delete, refresh)
        .await
        .map_err(AppError::from_route)?;
    state.rate_limiter.refund_unused_write(
        &caller,
        u32::try_from(counted.matched).unwrap_or(u32::MAX),
        u32::try_from(deleted.deleted).unwrap_or(u32::MAX),
    );
    Ok(respond(deleted, StatusCode::OK, JsonValue::Null, true))
}
