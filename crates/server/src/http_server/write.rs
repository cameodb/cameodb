//! Getting documents in: one at a time, in bulk, and as an NDJSON stream — and taking one out.

use std::time::Duration;

use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::BytesMut;
use futures::StreamExt;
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
/// reconcile. [`write_stream_handler`] is the one route that cannot do this — its total is not
/// known until the body has been read — and charges a micro-batch at a time instead.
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
fn write_rate_message(documents: usize) -> String {
    format!(
        "write rate limit exceeded: another {documents} document(s) is past this caller's \
         allowance. See [security.limits] write_documents_per_minute."
    )
}

fn refuse_write_rate(documents: usize, retry_after_secs: u64) -> AppError {
    AppError::too_many_requests_in(write_rate_message(documents), retry_after_secs)
}

/// The most reasons a streaming-ingest response will list before it counts the rest.
///
/// The wire body limit caps the input, not the amplification: 2-byte garbage lines become one
/// serde error string each, all held at once and then serialized whole. An operator gets the
/// same shape of answer from the first N reasons plus a count of the rest, and the node does
/// not allocate a string per line of a hostile body.
const MAX_LISTED_STREAM_ERRORS: usize = 100;

/// The reasons a streaming ingest reports, bounded to the first N plus a count of the rest.
///
/// Pushing past the cap drops the reason and increments the suppressed count, so the final
/// tally (`listed.len() + suppressed`) is still every bad line — the accounting the
/// `debug_assert!` at the end of `write_stream_handler` checks against `documents`.
#[derive(Default)]
struct BoundedErrors {
    listed: Vec<String>,
    suppressed: u64,
}

impl BoundedErrors {
    fn push(&mut self, reason: String) {
        if self.listed.len() < MAX_LISTED_STREAM_ERRORS {
            self.listed.push(reason);
        } else {
            self.suppressed += 1;
        }
    }

    fn extend(&mut self, reasons: Vec<String>) {
        for reason in reasons {
            self.push(reason);
        }
    }

    /// Where the reasons stand now, for [`Self::back_to`].
    fn mark(&self) -> (usize, u64) {
        (self.listed.len(), self.suppressed)
    }

    /// Forget every reason pushed since `mark` was taken.
    fn back_to(&mut self, (listed, suppressed): (usize, u64)) {
        self.listed.truncate(listed);
        self.suppressed = suppressed;
    }

    /// The number of reasons held, listed or suppressed — every bad line the body held.
    fn total(&self) -> u64 {
        self.listed.len() as u64 + self.suppressed
    }
}

/// The longest a stream stopped part-way reads the rest of its body before it answers, and the
/// longest it waits for the next of it. Longer than the door gives a request it refuses: a
/// stream is the largest body there is, and its answer says where to resume.
const STOPPED_BODY_DRAIN_TIME: Duration = Duration::from_secs(5);
const STOPPED_BODY_DRAIN_IDLE: Duration = Duration::from_secs(1);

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

/// Handler for streaming document write operations (NDJSON input)
///
/// Reads the request body incrementally, splitting on newlines to decode `DocPayload` items one
/// at a time. Documents are accumulated into micro-batches of `stream_batch_size` and each batch
/// is dispatched through the normal routing path as a `BulkWrite`. This keeps peak memory bounded
/// regardless of total import size.
///
/// **A bad line is reported, not fatal.** Micro-batches commit as the body is read, so a request
/// that aborts partway has already written documents it will not account for — the caller is left
/// with a `400`, no counts, and no way to know where to resume. So a line that will not parse, or
/// that is larger than one record may be, is answered like any other refusal: a reason naming the
/// line, and the rest of the file still loaded. `_bulk` has always answered this way.
///
/// Lines are counted as they appear in the file, blanks included, so `line 41` is the line an
/// operator finds at `sed -n 41p`. Every reason names one, and `items_written` plus the reasons
/// is the number of documents the body held.
pub(super) async fn write_stream_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    authz: Option<Extension<crate::authz::Authz>>,
    body: Body,
) -> Result<Response, AppError> {
    info!("Write stream request - index: {}", index);

    let tenant = tenant_of(authz);

    // Charged a micro-batch at a time, because how many documents this request carries is not
    // knowable until it has been read — the one route where the allowance cannot be taken up
    // front. So a caller that runs out mid-file gets the same answer the body limit gives: the
    // stream stops, what was written stays written and is reported, and the summary says why.
    let caller = caller_of(caller);
    let mut rate_limited: Option<u64> = None;
    // The first line of the batch a spent allowance refused: where a client resumes.
    let mut resume_from_line: Option<usize> = None;
    // The reasons held when the batch being gathered got its first line. A refusal goes back to
    // them: the lines from there on are sent again, and are reported then.
    let mut before_batch = (0, 0);

    let batch_size = state.stream_batch_size.max(1);
    let max_record_size_bytes = state.max_record_size_bytes;
    // The same allowance every other route gets, counted where this one can see it. See
    // `AppState::max_body_size_bytes`: a raw-`Body` handler is outside every extractor limit,
    // and the wire limit that does cover it counts bytes before `RequestDecompressionLayer`
    // inflates them — so without this, compressing a request bought more allowance than
    // sending it plain, without bound.
    let max_body_size_bytes = state.max_body_size_bytes;
    let mut body_bytes: usize = 0;
    // Set when the body has passed the ceiling. What has been written stays written and is
    // reported; nothing further is read.
    let mut over_limit = false;

    let mut written: u64 = 0;
    let mut errors = BoundedErrors::default();
    // Non-blank lines: the documents the body offered, whether or not any of them parsed.
    let mut documents: usize = 0;
    let mut unparseable: usize = 0;
    let mut batches: usize = 0;
    // Physical lines, so a reason names what the caller can go and look at.
    let mut line_number: usize = 0;

    let mut buf = BytesMut::new();
    let mut batch: Vec<(usize, DocPayload)> = Vec::with_capacity(batch_size);
    // Set when a line has outgrown the record limit: its bytes keep arriving after it has been
    // refused, and they are dropped until the newline that ends it.
    let mut discarding = false;

    let mut body_stream = body.into_data_stream();

    'body: while let Some(chunk) = body_stream.next().await {
        // The body itself failed, so there is no answer to give: what was written cannot be
        // reported to a caller whose request did not finish arriving.
        let chunk = chunk.map_err(|e| {
            AppError::bad_request(format!("Failed to read request body chunk: {e}"))
        })?;

        // Counted before the chunk is parsed, and decisive: the stream stops here rather than
        // finishing the lines already buffered, because the point is to stop doing work for a
        // body that has already had more than its allowance.
        body_bytes = body_bytes.saturating_add(chunk.len());
        if body_bytes > max_body_size_bytes {
            over_limit = true;
            break;
        }

        buf.extend_from_slice(&chunk);

        loop {
            let newline = buf.iter().position(|&b| b == b'\n');

            if discarding {
                match newline {
                    Some(at) => {
                        let _ = buf.split_to(at + 1);
                        discarding = false;
                    }
                    None => {
                        buf.clear();
                        break;
                    }
                }
                continue;
            }

            let Some(at) = newline else {
                // What is left is one unterminated line, and it has already outgrown the limit
                // — the rest of it is still arriving. Checked only now, after every complete
                // line has been taken out: several ordinary lines in the buffer at once are not
                // one oversized one, and measuring the buffer before draining it called them
                // that.
                if buf.len() > max_record_size_bytes {
                    line_number += 1;
                    documents += 1;
                    errors.push(oversized_line(line_number, max_record_size_bytes));
                    buf.clear();
                    discarding = true;
                    continue;
                }
                break;
            };

            let line = buf.split_to(at + 1);
            let line = &line[..line.len() - 1];
            line_number += 1;
            if line.is_empty() {
                continue;
            }

            documents += 1;

            // The same limit, applied to a line that arrived whole. The check above only ever
            // sees a line still being received, so without this one the verdict on a given file
            // depended on where the wire happened to split it: an oversized line delivered in
            // one piece, or with its newline already buffered, was parsed and accepted while the
            // identical line delivered in two was refused.
            if line.len() > max_record_size_bytes {
                errors.push(oversized_line(line_number, max_record_size_bytes));
                continue;
            }

            match serde_json::from_slice::<DocPayload>(line) {
                Ok(doc) => {
                    if batch.is_empty() {
                        before_batch = errors.mark();
                    }
                    batch.push((line_number, doc));
                }
                Err(e) => {
                    unparseable += 1;
                    errors.push(format!("line {line_number}: {e}"));
                }
            }

            if batch.len() >= batch_size {
                // Before the batch is dispatched, not after: a refusal must mean these
                // documents were not written, or the count the summary reports would not be
                // what the index holds.
                if let Verdict::Deny { retry_after_secs } =
                    state.rate_limiter.check_write(&caller, batch.len() as u32)
                {
                    rate_limited = Some(retry_after_secs);
                    resume_from_line = batch.first().map(|(line, _)| *line);
                    break 'body;
                }
                let flushed = std::mem::replace(&mut batch, Vec::with_capacity(batch_size));
                let (batch_written, batch_errors) =
                    flush_lines(&state, &index, flushed, tenant.as_deref()).await;
                batches += 1;
                written += batch_written;
                errors.extend(batch_errors);
            }
        }
    }

    // A trailing line with no newline of its own. One that outgrew the limit was already refused
    // above, when the buffer passed it. Skipped when the body was cut at the ceiling, because
    // what is left in the buffer is then the front of a line whose remainder never arrived —
    // parsing it would report a truncated document as a malformed one.
    if !over_limit && rate_limited.is_none() && !discarding && !buf.is_empty() {
        line_number += 1;
        documents += 1;
        let line = buf.freeze();
        match serde_json::from_slice::<DocPayload>(&line) {
            Ok(doc) => {
                if batch.is_empty() {
                    before_batch = errors.mark();
                }
                batch.push((line_number, doc));
            }
            Err(e) => {
                unparseable += 1;
                errors.push(format!("line {line_number}: {e}"));
            }
        }
    }

    // Not after a refusal: the batch still held is the one just refused, and checking it again
    // could pass on the tokens refilled since. It would then be written under a 429 naming its
    // first line as where to resume, and a client resuming there writes it twice.
    if rate_limited.is_none() && !batch.is_empty() {
        match state.rate_limiter.check_write(&caller, batch.len() as u32) {
            Verdict::Deny { retry_after_secs } => {
                rate_limited = Some(retry_after_secs);
                resume_from_line = batch.first().map(|(line, _)| *line);
            }
            Verdict::Allow => {
                let (batch_written, batch_errors) =
                    flush_lines(&state, &index, batch, tenant.as_deref()).await;
                batches += 1;
                written += batch_written;
                errors.extend(batch_errors);
            }
        }
    }

    if rate_limited.is_some() {
        errors.back_to(before_batch);
    }
    // Stopped with the client perhaps still sending: read what is left, so it reads the answer
    // rather than finding the connection closed under its body, which loses the resume line. No
    // more than one body's allowance again, no parse, and the connection closes if that was not
    // all of it.
    let stopped = over_limit || rate_limited.is_some();
    let close = stopped
        && !super::door::drain(
            &mut body_stream,
            max_body_size_bytes as u64,
            STOPPED_BODY_DRAIN_TIME,
            STOPPED_BODY_DRAIN_IDLE,
        )
        .await;

    // Refused, and the refusal reports what landed before it. A 413 alone would leave the
    // caller unable to tell whether the documents it sent are in the index, which on a
    // partially-consumed stream is the one thing it cannot work out for itself. The status is
    // the same one `RequestBodyLimitLayer` gives an uncompressed body of the same size, so a
    // caller cannot tell from the code whether it compressed.
    if over_limit {
        warn!(
            index = %index,
            limit_bytes = max_body_size_bytes,
            items_written = written,
            "Write stream refused: body exceeded the decompressed size limit"
        );
        let result = serde_json::json!({
            "status": "refused",
            "error": format!(
                "request body exceeded the {max_body_size_bytes}-byte limit after decompression; \
                 the stream was stopped and the documents already written are reported below"
            ),
            // Every complete line read was written or is in `errors`, unless the last batch of
            // them was itself past the caller's rate.
            "resume_from_line": resume_from_line.unwrap_or(line_number + 1),
            "items_written": written,
            "lines_received": documents,
            "batches": batches,
            "errors": errors.listed,
            "suppressed_errors": errors.suppressed,
        });
        let mut response = json_response(StatusCode::PAYLOAD_TOO_LARGE, &result);
        if close {
            close_after(&mut response);
        }
        return Ok(response);
    }

    // The same bargain the 413 above makes, for the other reason a stream can be cut short.
    // The status differs and the rest does not: a caller that is told only "too many requests"
    // cannot tell which half of its file is in the index, and it is the one thing it has no way
    // to work out. `Retry-After` carries the wait, so a client that obeys it can resume.
    if let Some(retry_after_secs) = rate_limited {
        warn!(
            index = %index,
            retry_after_secs,
            items_written = written,
            "Write stream refused: the caller's write allowance is spent"
        );
        // Where a client resumes (R12): every line before it was written or is listed in
        // `errors`; this line and those after it were not written, and are not in `errors`.
        let result = serde_json::json!({
            "status": "refused",
            "error": write_rate_message(batch_size),
            "retry_after_secs": retry_after_secs,
            "resume_from_line": resume_from_line,
            "items_written": written,
            "lines_received": documents,
            "batches": batches,
            "errors": errors.listed,
            "suppressed_errors": errors.suppressed,
        });
        let mut response = json_response(StatusCode::TOO_MANY_REQUESTS, &result);
        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from_str(&retry_after_secs.to_string())
                .unwrap_or(HeaderValue::from_static("1")),
        );
        response
            .extensions_mut()
            .insert(crate::authz::AuditedRefusal(format!(
                "{} {written} items were written before it.",
                write_rate_message(batch_size)
            )));
        if close {
            close_after(&mut response);
        }
        return Ok(response);
    }

    if documents == 0 {
        return Err(AppError::bad_request("No documents found in request body"));
    }

    // Nothing written and nothing that even parsed: this body was not NDJSON. Reporting a line
    // at a time would answer 207 to a request that was the wrong shape entirely, which is the
    // one thing a caller cannot tell from a partial success.
    if written == 0 && unparseable == documents {
        return Err(AppError::bad_request(format!(
            "no line of the body parsed as a document; the first was: {}",
            errors
                .listed
                .first()
                .map(String::as_str)
                .unwrap_or("unknown")
        )));
    }

    // Every document the body held is written or explained, the same arithmetic `_bulk` answers
    // with. A path that stops accounting is a test failure here rather than a silent shortfall,
    // and a log line in the release build that would otherwise just serve the bad total.
    debug_assert_eq!(
        written as usize + errors.total() as usize,
        documents,
        "a write stream must account for every document its body held"
    );
    if written as usize + errors.total() as usize != documents {
        tracing::error!(
            index = %index,
            lines_received = documents,
            items_written = written,
            errors = errors.total(),
            "Write stream did not account for every document its body held"
        );
    }

    info!(
        "Write stream completed - index: {}, lines: {}, batches: {}, written: {}, errors: {}",
        index,
        documents,
        batches,
        written,
        errors.total()
    );

    let result = serde_json::json!({
        "items_written": written,
        "lines_received": documents,
        "batches": batches,
        "errors": errors.listed,
        "suppressed_errors": errors.suppressed,
    });

    Ok(batch_answer(result, "items_written", "lines_received"))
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
fn batch_answer(mut result: JsonValue, applied: &str, received: &str) -> Response {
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
fn json_response(status: StatusCode, body: &JsonValue) -> Response {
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

/// Close the connection once `response` is sent: part of the request's body is still unread.
fn close_after(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CONNECTION, HeaderValue::from_static("close"));
}

/// The one wording for a line larger than a single record may be.
///
/// Reported from two places — a line still arriving that has already outgrown the limit, and one
/// that arrived whole — which have to say the same thing about the same line.
fn oversized_line(line_number: usize, max_record_size_bytes: usize) -> String {
    format!(
        "line {line_number}: exceeds the {} MB single-record limit",
        max_record_size_bytes / (1024 * 1024)
    )
}

/// Dispatch one micro-batch and report its answer in the file's own line numbers.
///
/// The engine numbers its reasons against the batch it was handed — `document 3` of five hundred
/// — which says nothing to someone holding the file. Renumbered here, by the same function the
/// bulk path uses to renumber a peer's reasons, so `line 1503` is the line to go and fix.
async fn flush_lines(
    state: &AppState,
    index: &str,
    batch: Vec<(usize, DocPayload)>,
    tenant: Option<&str>,
) -> (u64, Vec<String>) {
    let lines: Vec<usize> = batch.iter().map(|(line, _)| *line).collect();
    let docs: Vec<DocPayload> = batch.into_iter().map(|(_, doc)| doc).collect();

    match flush_write_batch(state, index, docs, tenant).await {
        Ok(answer) => {
            let written = answer
                .get("items_written")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                .min(lines.len() as u64);
            let reasons: Vec<String> = answer
                .get("errors")
                .and_then(|v| v.as_array())
                .map(|errors| {
                    errors
                        .iter()
                        .filter_map(|e| e.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            let unwritten = lines.len() - written as usize;
            let renumbered =
                crate::node::renumber_reasons(&reasons, &lines, "line", unwritten, "batch", || {
                    "a document in this batch was neither written nor refused".to_string()
                });
            (written, renumbered)
        }
        // The batch as a whole failed: refused, or — with no answer — unconfirmed.
        Err(e) => (
            0,
            lines
                .into_iter()
                .map(|line| e.item_reason(&format!("line {line}"), "dispatching this batch"))
                .collect(),
        ),
    }
}

/// Dispatch a single micro-batch of documents through the routing layer.
pub(super) async fn flush_write_batch(
    state: &AppState,
    index: &str,
    docs: Vec<DocPayload>,
    tenant: Option<&str>,
) -> Result<JsonValue, crate::node::OrchestratorError> {
    let client_op = ClientOp::BulkWrite {
        spent_ms: None,
        index: index.to_string(),
        docs,
        forwarded: false,
        schema_body: None,
        tenant: tenant.map(str::to_string),
    };
    state
        .router
        // No key: a bulk op runs where it was received — see `route_and_handle_inner`.
        .route_and_handle(client_op, None, OperationType::Write)
        .await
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
