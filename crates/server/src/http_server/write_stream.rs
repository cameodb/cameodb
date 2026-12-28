//! Documents written as their body arrives: one per line, NDJSON.

use std::borrow::Cow;
use std::time::Duration;

use axum::{
    Extension,
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::Response,
};
use futures::StreamExt;
use serde_json::Value as JsonValue;
use tokio::task::JoinHandle;
use tracing::{Instrument, info, warn};

use super::write::{batch_answer, json_response, write_rate_message};
use crate::cluster_coordinator::OperationType;
use crate::http_server::error::AppError;
use crate::http_server::{caller_of, tenant_of};
use crate::node::{ClientOp, DocPayload, REQUEST_STARTED_AT, RouterActor, request_started_at};
use crate::ratelimit::{Caller, Verdict};
use crate::state::AppState;

/// The most reasons a streaming-ingest response will list before it counts the rest.
///
/// The wire body limit caps the input, not the amplification: 2-byte garbage lines become one
/// serde error string each, all held at once and then serialized whole. An operator gets the
/// same shape of answer from the first N reasons plus a count of the rest, and the node does
/// not allocate a string per line of a hostile body.
const MAX_LISTED_STREAM_ERRORS: usize = 100;

/// The most batches of `stream_batch_size` one write of a stream takes. With the default of 400
/// that is the 4,000 documents `data load` sends in a request, past which there is little to gain.
const BATCHES_PER_WRITE: usize = 10;

/// What a stream holds of its body, in bytes, before it waits for the write under way: with
/// large documents this is reached first, and bounds the memory of each stream.
const HELD_WHILE_WRITING_BYTES: usize = 4 * 1024 * 1024;

/// The longest a stream stopped part-way reads the rest of its body before it answers, and the
/// longest it waits for the next of it. Longer than the door gives a request it refuses: a
/// stream is the largest body there is, and its answer says where to resume.
const STOPPED_BODY_DRAIN_TIME: Duration = Duration::from_secs(5);
const STOPPED_BODY_DRAIN_IDLE: Duration = Duration::from_secs(1);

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

    fn append(&mut self, other: Self) {
        self.extend(other.listed);
        self.suppressed += other.suppressed;
    }

    /// The number of reasons held, listed or suppressed — every bad line the body held.
    fn total(&self) -> u64 {
        self.listed.len() as u64 + self.suppressed
    }
}

/// A line of a body, without its newline.
#[derive(Debug, PartialEq, Eq)]
enum BodyLine<'a> {
    Whole(Cow<'a, [u8]>),
    /// Longer than one record may be, so not kept.
    TooLong,
}

/// The lines of a body that arrives in chunks.
///
/// Each byte is looked at once, however many chunks its line takes, and a line that arrived in
/// one chunk is not copied.
struct BodyLines {
    /// The line the last chunk ended in the middle of.
    begun: Vec<u8>,
    /// That line was too long already and has been refused: the rest of it is dropped as it
    /// arrives.
    dropping: bool,
    max_len: usize,
}

impl BodyLines {
    fn new(max_len: usize) -> Self {
        Self {
            begun: Vec::new(),
            dropping: false,
            max_len,
        }
    }

    /// The next line of `chunk`, which is left holding what follows it. `None` once no line ends
    /// in the chunk any more: what is left of it is kept for the next one.
    fn next<'a>(&mut self, chunk: &mut &'a [u8]) -> Option<BodyLine<'a>> {
        while let Some(end) = memchr::memchr(b'\n', chunk) {
            let part = &chunk[..end];
            *chunk = &chunk[end + 1..];
            if std::mem::take(&mut self.dropping) {
                continue;
            }
            let line = if self.begun.is_empty() {
                Cow::Borrowed(part)
            } else {
                self.begun.extend_from_slice(part);
                Cow::Owned(std::mem::take(&mut self.begun))
            };
            // Judged whole as well as while it arrives: with only the check below, the verdict on
            // a line depended on where the wire happened to split it.
            return Some(if line.len() > self.max_len {
                BodyLine::TooLong
            } else {
                BodyLine::Whole(line)
            });
        }
        let part = std::mem::take(chunk);
        if self.dropping {
            return None;
        }
        self.begun.extend_from_slice(part);
        if self.begun.len() <= self.max_len {
            return None;
        }
        self.begun = Vec::new();
        self.dropping = true;
        Some(BodyLine::TooLong)
    }

    /// The last line of a body that does not end in a newline.
    fn unterminated(self) -> Option<BodyLine<'static>> {
        (!self.begun.is_empty()).then_some(BodyLine::Whole(Cow::Owned(self.begun)))
    }
}

/// A batch the caller's write allowance did not cover, where a stream stops.
struct Refused {
    retry_after_secs: u64,
    /// The first line of it: every line before was written or is listed in `errors`, and none
    /// from there on was written.
    resume_from_line: usize,
}

/// Documents of a stream, each with its line, and the bytes of those lines.
#[derive(Default)]
struct Gathered {
    docs: Vec<(usize, DocPayload)>,
    bytes: usize,
}

impl Gathered {
    fn append(&mut self, mut other: Self) {
        self.docs.append(&mut other.docs);
        self.bytes += other.bytes;
    }
}

/// A body being written as it is read, and the account of it: each of its documents is written,
/// or named in `errors` with the reason.
///
/// **One write is under way at a time, and its answer starts the next**, with what the body
/// brought meanwhile. A write costs a flush on every shard however few documents it carries, so
/// a body that arrives faster than it is written goes in fewer, larger writes, and one that
/// arrives slowly goes a batch at a time. One at a time is also what keeps the order: a later
/// line of an id replaces an earlier one.
struct StreamLoad<'a> {
    state: &'a AppState,
    index: &'a str,
    caller: Caller,
    tenant: Option<String>,
    batch_size: usize,

    /// The lines read, blanks included, so a reason names the line an operator finds at
    /// `sed -n 41p`.
    lines: usize,
    /// The ones that are not blank: the documents the body offered, whether or not they parsed.
    documents: usize,
    unparseable: usize,
    written: u64,
    /// The writes answered.
    batches: usize,
    errors: BoundedErrors,

    /// The batch being gathered, until the caller's allowance is charged for it.
    batch: Gathered,
    /// The reasons of the lines since that batch got its first one. A refusal drops them: the
    /// lines from there on are sent again, and are reported then.
    batch_errors: BoundedErrors,
    /// The batches charged for, waiting for the write under way.
    ready: Gathered,
    writing: Option<JoinHandle<(u64, Vec<String>)>>,
    refused: Option<Refused>,
}

impl<'a> StreamLoad<'a> {
    fn new(state: &'a AppState, index: &'a str, caller: Caller, tenant: Option<String>) -> Self {
        Self {
            state,
            index,
            caller,
            tenant,
            batch_size: state.stream_batch_size.max(1),
            lines: 0,
            documents: 0,
            unparseable: 0,
            written: 0,
            batches: 0,
            errors: BoundedErrors::default(),
            batch: Gathered::default(),
            batch_errors: BoundedErrors::default(),
            ready: Gathered::default(),
            writing: None,
            refused: None,
        }
    }

    /// Take the next line, and write what is due; `false` once the caller's allowance does not
    /// cover a batch, where the stream stops.
    async fn take(&mut self, line: BodyLine<'_>) -> bool {
        self.gather(line);
        if self.batch.docs.len() >= self.batch_size && !self.charge() {
            return false;
        }
        if self.holds_enough() {
            self.answered().await;
        }
        self.write_ready();
        true
    }

    /// Gather a line for the next write, or report it.
    fn gather(&mut self, line: BodyLine<'_>) {
        self.lines += 1;
        let line = match line {
            BodyLine::Whole(line) if line.trim_ascii().is_empty() => return,
            BodyLine::Whole(line) => line,
            BodyLine::TooLong => {
                self.documents += 1;
                self.report(format!(
                    "line {}: exceeds the {} MB single-record limit",
                    self.lines,
                    self.state.max_record_size_bytes / (1024 * 1024)
                ));
                return;
            }
        };
        self.documents += 1;
        match serde_json::from_slice::<DocPayload>(&line) {
            Ok(doc) => {
                self.batch.docs.push((self.lines, doc));
                self.batch.bytes += line.len();
            }
            Err(e) => {
                self.unparseable += 1;
                self.report(format!("line {}: {e}", self.lines));
            }
        }
    }

    /// The reason of a line that is no document.
    fn report(&mut self, reason: String) {
        if self.batch.docs.is_empty() {
            self.errors.push(reason);
        } else {
            self.batch_errors.push(reason);
        }
    }

    /// Charge the caller for the batch gathered, which is then ready to be written; `false`, and
    /// nothing of it written, when the allowance does not cover it.
    ///
    /// A batch at a time, whatever a write takes, so where a stream stops does not depend on how
    /// fast it was written. Before the batch is written, not after: a refusal must mean these
    /// documents were not, or the count the summary reports would not be what the index holds.
    fn charge(&mut self) -> bool {
        let Some(&(first_line, _)) = self.batch.docs.first() else {
            return true;
        };
        let batch = std::mem::take(&mut self.batch);
        let batch_errors = std::mem::take(&mut self.batch_errors);
        if let Verdict::Deny { retry_after_secs } = self
            .state
            .rate_limiter
            .check_write(&self.caller, batch.docs.len() as u32)
        {
            self.refused = Some(Refused {
                retry_after_secs,
                resume_from_line: first_line,
            });
            return false;
        }
        self.errors.append(batch_errors);
        self.ready.append(batch);
        true
    }

    /// Whether to read no further while a write is under way.
    fn holds_enough(&self) -> bool {
        self.ready.docs.len() + self.batch.docs.len() >= BATCHES_PER_WRITE * self.batch_size
            || self.ready.bytes + self.batch.bytes >= HELD_WHILE_WRITING_BYTES
    }

    /// Start writing what is ready, unless a write is under way: its answer starts the next.
    ///
    /// On a task of its own, so the body is read and parsed meanwhile, with the request's clock.
    fn write_ready(&mut self) {
        if self.writing.is_some() || self.ready.docs.is_empty() {
            return;
        }
        let docs = std::mem::take(&mut self.ready).docs;
        let router = self.state.router.clone();
        let (index, tenant) = (self.index.to_string(), self.tenant.clone());
        let write = async move { write_lines(&router, &index, docs, tenant).await };
        self.writing = Some(tokio::spawn(
            REQUEST_STARTED_AT
                .scope(request_started_at(), write)
                .in_current_span(),
        ));
    }

    /// Wait for the write under way, if there is one, and count what it answers. Dropped before
    /// it ends, it leaves the write to be waited for again.
    async fn answered(&mut self) {
        let Some(writing) = &mut self.writing else {
            return;
        };
        let answer = writing.await;
        self.writing = None;
        // Never cancelled, so an error is a panic, and this request's to end with.
        let (written, errors) =
            answer.unwrap_or_else(|err| std::panic::resume_unwind(err.into_panic()));
        self.batches += 1;
        self.written += written;
        self.errors.extend(errors);
    }

    /// Write what is still held, and wait until all of it is answered. After a refusal that is
    /// what was charged for before it.
    async fn finish(&mut self) {
        // The batch just refused is gone, so it cannot be charged again, and pass on the tokens
        // refilled since: it would be written under a 429 naming its first line as where to
        // resume, and a client resuming there writes it twice.
        self.charge();
        self.answered().await;
        self.write_ready();
        self.answered().await;
    }

    /// What the answer says of the body, whichever answer it is.
    fn summary(&self) -> JsonValue {
        serde_json::json!({
            "items_written": self.written,
            "lines_received": self.documents,
            "batches": self.batches,
            "errors": self.errors.listed,
            "suppressed_errors": self.errors.suppressed,
        })
    }

    /// The answer to a stream stopped part-way. It reports what landed before: a status alone
    /// would leave the caller unable to tell which half of its file is in the index, the one thing
    /// it cannot work out for itself.
    fn stopped(&self, status: StatusCode, error: &str, resume_from_line: usize) -> JsonValue {
        warn!(
            index = %self.index,
            status = status.as_u16(),
            items_written = self.written,
            resume_from_line,
            "Write stream stopped: {error}"
        );
        let mut answer = self.summary();
        answer["status"] = "refused".into();
        answer["error"] = error.into();
        answer["resume_from_line"] = resume_from_line.into();
        answer
    }
}

/// Handler for streaming document write operations (NDJSON input)
///
/// Reads the request body incrementally, a document a line. Documents are gathered into
/// batches of `stream_batch_size` and written through the normal routing path as a `BulkWrite`,
/// several batches at once where the body arrives faster than it is written: see [`StreamLoad`].
/// This keeps peak memory bounded regardless of total import size.
///
/// **A bad line is reported, not fatal.** Batches commit as the body is read, so a request
/// that aborts partway has already written documents it will not account for — the caller is left
/// with a `400`, no counts, and no way to know where to resume. So a line that will not parse, or
/// that is larger than one record may be, is answered like any other refusal: a reason naming the
/// line, and the rest of the file still loaded. `_bulk` has always answered this way.
pub(super) async fn write_stream_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    caller: Option<Extension<Caller>>,
    authz: Option<Extension<crate::authz::Authz>>,
    body: Body,
) -> Result<Response, AppError> {
    info!("Write stream request - index: {}", index);

    // Charged a batch at a time, because how many documents this request carries is not
    // knowable until it has been read — the one route where the allowance cannot be taken up
    // front. So a caller that runs out mid-file gets the same answer the body limit gives: the
    // stream stops, what was written stays written and is reported, and the summary says why.
    let mut load = StreamLoad::new(&state, &index, caller_of(caller), tenant_of(authz));
    let mut lines = BodyLines::new(state.max_record_size_bytes);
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

    let mut body = body.into_data_stream();
    'body: loop {
        let chunk = tokio::select! {
            // What gathered during the write goes now, not when the body brings more.
            () = load.answered(), if load.writing.is_some() => {
                load.write_ready();
                continue;
            }
            chunk = body.next() => chunk,
        };
        let chunk = match chunk {
            Some(Ok(chunk)) => chunk,
            None => break,
            // The body itself failed, so there is no answer to give: what was written cannot be
            // reported to a caller whose request did not finish arriving.
            Some(Err(e)) => {
                load.answered().await;
                return Err(AppError::bad_request(format!(
                    "Failed to read request body chunk: {e}"
                )));
            }
        };

        // Counted before the chunk is parsed, and decisive: the stream stops here rather than
        // finishing the lines already received, because the point is to stop doing work for a
        // body that has already had more than its allowance.
        body_bytes = body_bytes.saturating_add(chunk.len());
        if body_bytes > max_body_size_bytes {
            over_limit = true;
            break;
        }

        let mut rest: &[u8] = &chunk;
        while let Some(line) = lines.next(&mut rest) {
            if !load.take(line).await {
                break 'body;
            }
        }
    }
    // The last line may have no newline of its own. Not looked at when the body was cut at the
    // ceiling: what is held is then the front of a line whose remainder never arrived, and
    // parsing it would report a truncated document as a malformed one.
    if !over_limit
        && load.refused.is_none()
        && let Some(line) = lines.unterminated()
    {
        load.gather(line);
    }
    load.finish().await;

    // Stopped with the client perhaps still sending: read what is left, so it reads the answer
    // rather than finding the connection closed under its body, which loses the resume line. No
    // more than one body's allowance again, no parse, and the connection closes if that was not
    // all of it.
    let stopped = over_limit || load.refused.is_some();
    let close = stopped
        && !super::door::drain(
            &mut body,
            max_body_size_bytes as u64,
            STOPPED_BODY_DRAIN_TIME,
            STOPPED_BODY_DRAIN_IDLE,
        )
        .await;

    // The status is the same one `RequestBodyLimitLayer` gives an uncompressed body of the same
    // size, so a caller cannot tell from the code whether it compressed.
    if over_limit {
        // Every complete line read was written or is in `errors`, unless the last batch of them
        // was itself past the caller's rate.
        let resume = load
            .refused
            .as_ref()
            .map(|refused| refused.resume_from_line);
        let answer = load.stopped(
            StatusCode::PAYLOAD_TOO_LARGE,
            &format!(
                "request body exceeded the {max_body_size_bytes}-byte limit after decompression; \
                 the stream was stopped and the documents already written are reported below"
            ),
            resume.unwrap_or(load.lines + 1),
        );
        return Ok(refusal(StatusCode::PAYLOAD_TOO_LARGE, &answer, close));
    }

    // The same bargain the 413 above makes, for the other reason a stream can be cut short.
    // `Retry-After` carries the wait, so a client that obeys it can resume.
    if let Some(refused) = &load.refused {
        let status = StatusCode::TOO_MANY_REQUESTS;
        let error = write_rate_message(load.batch_size);
        let mut answer = load.stopped(status, &error, refused.resume_from_line);
        answer["retry_after_secs"] = refused.retry_after_secs.into();
        let mut response = refusal(status, &answer, close);
        response.headers_mut().insert(
            header::RETRY_AFTER,
            HeaderValue::from(refused.retry_after_secs),
        );
        response
            .extensions_mut()
            .insert(crate::authz::AuditedRefusal(format!(
                "{error} {} items were written before it.",
                load.written
            )));
        return Ok(response);
    }

    if load.documents == 0 {
        return Err(AppError::bad_request("No documents found in request body"));
    }

    // Nothing written and nothing that even parsed: this body was not NDJSON. Reporting a line
    // at a time would answer 207 to a request that was the wrong shape entirely, which is the
    // one thing a caller cannot tell from a partial success.
    if load.written == 0 && load.unparseable == load.documents {
        let first = load.errors.listed.first();
        return Err(AppError::bad_request(format!(
            "no line of the body parsed as a document; the first was: {}",
            first.map(String::as_str).unwrap_or("unknown")
        )));
    }

    // Every document the body held is written or explained, the same arithmetic `_bulk` answers
    // with. A path that stops accounting is a test failure here rather than a silent shortfall,
    // and a log line in the release build that would otherwise just serve the bad total.
    let accounted = (load.written + load.errors.total()) as usize;
    debug_assert_eq!(
        accounted, load.documents,
        "a write stream must account for every document its body held"
    );
    if accounted != load.documents {
        tracing::error!(
            index = %index,
            lines_received = load.documents,
            items_written = load.written,
            errors = load.errors.total(),
            "Write stream did not account for every document its body held"
        );
    }

    info!(
        "Write stream completed - index: {}, lines: {}, batches: {}, written: {}, errors: {}",
        index,
        load.documents,
        load.batches,
        load.written,
        load.errors.total()
    );

    Ok(batch_answer(
        load.summary(),
        "items_written",
        "lines_received",
    ))
}

/// The response to a stream stopped part-way; `close` when part of its body is still unread, so
/// the connection cannot be used again.
fn refusal(status: StatusCode, answer: &JsonValue, close: bool) -> Response {
    let mut response = json_response(status, answer);
    if close {
        response
            .headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

/// Dispatch one write and report its answer in the file's own line numbers.
///
/// The engine numbers its reasons against the batch it was handed — `document 3` of five hundred
/// — which says nothing to someone holding the file. Renumbered here, by the same function the
/// bulk path uses to renumber a peer's reasons, so `line 1503` is the line to go and fix.
async fn write_lines(
    router: &RouterActor,
    index: &str,
    batch: Vec<(usize, DocPayload)>,
    tenant: Option<String>,
) -> (u64, Vec<String>) {
    let (lines, docs): (Vec<usize>, Vec<DocPayload>) = batch.into_iter().unzip();
    let op = ClientOp::BulkWrite {
        spent_ms: None,
        index: index.to_string(),
        docs,
        forwarded: false,
        schema_body: None,
        tenant,
    };
    // No key: a bulk op runs where it was received — see `route_and_handle_inner`.
    let answer = router
        .route_and_handle(op, None, OperationType::Write)
        .await;
    match answer {
        Ok(answer) => {
            let written = answer["items_written"]
                .as_u64()
                .unwrap_or(0)
                .min(lines.len() as u64);
            let reasons: Vec<String> = answer["errors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| e.as_str().map(str::to_string))
                .collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The lines of a body cut into `chunks`, in order: the text of each, `None` for one too long.
    fn lines_of(chunks: &[&str], max_len: usize) -> Vec<Option<String>> {
        let text = |line: BodyLine<'_>| match line {
            BodyLine::Whole(line) => Some(String::from_utf8_lossy(&line).into_owned()),
            BodyLine::TooLong => None,
        };
        let mut lines = BodyLines::new(max_len);
        let mut out = Vec::new();
        for chunk in chunks {
            let mut rest = chunk.as_bytes();
            while let Some(line) = lines.next(&mut rest) {
                out.push(text(line));
            }
            assert!(rest.is_empty(), "a chunk is used up before the next");
        }
        out.extend(lines.unterminated().map(text));
        out
    }

    #[test]
    fn lines_are_the_same_wherever_the_wire_splits_the_body() {
        let body = "one\n\ntoo long a line\nfour\nlast";
        let whole = lines_of(&[body], 8);
        let expected = [Some("one"), Some(""), None, Some("four"), Some("last")];
        assert_eq!(whole, expected.map(|line| line.map(str::to_string)));
        for first in 0..=body.len() {
            for second in first..=body.len() {
                let chunks = [&body[..first], &body[first..second], &body[second..]];
                assert_eq!(lines_of(&chunks, 8), whole, "split at {first} and {second}");
            }
        }
        let bytes: Vec<&str> = (0..body.len()).map(|at| &body[at..=at]).collect();
        assert_eq!(lines_of(&bytes, 8), whole, "a byte at a time");
    }

    #[test]
    fn a_body_that_ends_in_a_newline_has_no_line_after_it() {
        assert_eq!(lines_of(&["a\n", "b\n"], 8).len(), 2);
        assert_eq!(lines_of(&[], 8).len(), 0);
    }

    #[test]
    fn a_line_too_long_is_not_held_while_it_arrives() {
        let mut lines = BodyLines::new(4);
        let mut rest: &[u8] = b"12345";
        assert_eq!(lines.next(&mut rest), Some(BodyLine::TooLong));
        let mut rest: &[u8] = b"67890";
        assert_eq!(lines.next(&mut rest), None);
        assert!(lines.begun.is_empty(), "refused once, and dropped since");
        let mut rest: &[u8] = b"\nab\n";
        assert_eq!(
            lines.next(&mut rest),
            Some(BodyLine::Whole(Cow::Borrowed(b"ab")))
        );
    }
}
