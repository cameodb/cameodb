//! The two search tools, and the merge that makes a federated one answerable.

use futures::{StreamExt, future::BoxFuture, stream};
use serde_json::{Map as JsonMap, Value as JsonValue};

use cameodb_mcp::{McpIndexSearchRequest, McpSearchBounds, ToolError};

use crate::answer_shapes::{AnswerShape, EVERY_INDEX};
use crate::cluster_coordinator::OperationType;
use crate::mcp::diagnostics::{
    WholeValueClause, approximate_sort_note, names_a_missing_field, narrowed_default_fields_note,
    paged_past_the_end, refuse_if_clauses_discarded, short_page_note, sort_kinds_note,
    string_value_clauses, tool_error, whole_value_advice, with_field_suggestions,
    without_string_value_quotes, zero_results_advice,
};
use crate::mcp::schema::{extract_field_info, index_schema};
use crate::mcp::shapes::{DEFAULTS_APPLIED, Filled, fill};
use crate::node::{
    APPROXIMATE_SORT_FIELD, ClientOp, NARROWED_DEFAULT_FIELDS, SCHEMA_DIVERGENCE_FIELD,
    SORT_KINDS_FIELD, SearchWindow, order_hit_blocks, strip_sort_keys,
};
use crate::query::parse_query_keywords;
use crate::state::AppState;

/// How many of a federated search's indexes are queried at once.
///
/// The bound on how many may be *named* is the protocol's; this is the node's. Each name is a
/// scatter-gather across that index's shards, so an uncapped fan-out lets one request occupy
/// every shard worker at once and starve the searches already running. Well below the naming
/// bound on purpose: a wide search finishes slightly later and costs the node no more than a
/// narrow one.
const MAX_CONCURRENT_INDEX_SEARCHES: usize = 8;

/// Trim a response down to `max_bytes`, and say so in the response itself.
///
/// A limit bounds how many hits come back, not how large they are: ten thousand hits is within
/// every bound the tools advertise and can still be more bytes than the node is configured to
/// carry in one message. `max_bytes` follows that configured size, so this is a backstop and
/// not a routine event — a deployment that handles large documents raises the message size and
/// this moves with it.
///
/// What is measured is one result, as its own JSON. The message that carries it adds a JSON-RPC
/// envelope and escapes the result into a text block, so the ceiling bounds the answer rather
/// than the packet — the more useful of the two to bound, and the difference is a small constant
/// rather than a surprise.
///
/// Trimming is the right answer rather than refusing: the hits that fit answer the question as
/// far as they go. But it is only safe if the caller is told. An agent that knows it saw part of
/// the result narrows its query; one that does not reports what it read as though it were all
/// there was.
///
/// `total_hits` is left alone: it counts what matched, which trimming does not change.
/// `_omitted_hits` says how many were dropped here — dropped from the end, so what remains is
/// still the front of the same order.
///
/// The hits are under `rows` when the response is a table ([`shape_for_agent`]) and under `hits`
/// when it is not; either is trimmed the same way.
///
/// One hit always survives, even one larger than the whole allowance. A response trimmed to
/// nothing reads exactly like a query that matched nothing, and the two must not look alike.
fn cap_response_bytes(response: &mut JsonValue, max_bytes: usize) {
    let Some(object) = response.as_object_mut() else {
        return;
    };
    let key = if object.contains_key("rows") {
        "rows"
    } else {
        "hits"
    };
    let Some(JsonValue::Array(hits)) = object.remove(key) else {
        return;
    };

    // Measured without the hits, so the room left for them is what is actually left.
    let envelope = serde_json::to_vec(&*object)
        .map(|bytes| bytes.len())
        .unwrap_or(0);
    let mut used = envelope;
    let mut kept = 0usize;
    for hit in &hits {
        let hit_bytes = serde_json::to_vec(hit)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        // `+ 1` for the comma that joins it to the previous hit.
        if kept > 0 && used + hit_bytes + 1 > max_bytes {
            break;
        }
        used += hit_bytes + 1;
        kept += 1;
    }

    let omitted = hits.len() - kept;
    let mut hits = hits;
    hits.truncate(kept);
    object.insert(key.to_string(), JsonValue::Array(hits));

    if omitted > 0 {
        object.insert("_truncated".to_string(), JsonValue::Bool(true));
        object.insert("_omitted_hits".to_string(), JsonValue::from(omitted));
        // Beside what the key says already, such as the default fields a search was narrowed to.
        let said = object.get("_warning").and_then(JsonValue::as_str);
        let said = said.map(|said| format!("{said} ")).unwrap_or_default();
        object.insert(
            "_warning".to_string(),
            JsonValue::String(format!(
                "{said}{omitted} of the hits for this query were left out: the full response would \
                 have exceeded the largest single message this node sends ({max_bytes} bytes). \
                 The ones returned are the highest ranked, in order. Narrow the query — add a \
                 field, a phrase or an `AND` clause — or ask for fewer fields with `return`, \
                 rather than reading these as the whole result."
            )),
        );
    }
}

/// Keys of a search answer that tell an agent nothing it can act on, removed before it is
/// returned.
///
/// `stats` is the engine's account of itself — per-stage timings, the schema thumbprint, shard
/// counts — and `took_ms` the same in one number: for an operator reading a slow query, which the
/// HTTP API still answers in full. A shard that could not be read is not among them: that is
/// `errors`, which stays. `hits_returned` is the length of what follows it. Together they were a
/// tenth of a typical code-search answer.
///
/// `limit` and `offset` stay, though they look like echoes: they are the window as it was
/// honoured — an inline clause or the node's default where no argument was given — and a caller
/// that cannot see which page it was given cannot tell a right answer from page 1 twice.
const ENGINE_ACCOUNT_KEYS: &[&str] = &["stats", "took_ms", "hits_returned"];

/// The entry in a federated answer's `errors` for an index that answered without some of its
/// shards, whose hits would otherwise read as all of them.
fn read_in_part(index: &str, answer: &JsonValue) -> Option<JsonValue> {
    let missing: Vec<&str> = answer
        .get("errors")?
        .as_array()?
        .iter()
        .filter_map(JsonValue::as_str)
        .collect();
    (!missing.is_empty()).then(|| {
        serde_json::json!({
            "index": index,
            "error": format!("read in part, so documents may be missing: {}", missing.join("; ")),
        })
    })
}

/// How a search answer is shaped for the agent reading it.
struct AgentShape {
    /// The fields the caller projected, in the order asked: hits become a table — `columns` once,
    /// then `rows` — since every hit then holds the same fields. `None` keeps whole documents as
    /// `hits`, which differ in what they hold.
    projected: Option<Vec<String>>,
    /// `_score` was named among the fields. Otherwise it is dropped: the order of the hits is
    /// their rank, and a sixteen-digit float on every hit is what an agent reads instead.
    keep_score: bool,
    /// `limit 0`: a count, so there are no hits to shape and no empty table to show.
    count_only: bool,
    /// A column that leads every row when hits carry it: `_index_source` on a federated search.
    lead: Option<&'static str>,
}

/// Whether the relevance score was named among the fields.
fn names_score(fields: Option<&[String]>) -> bool {
    fields.is_some_and(|fields| fields.iter().any(|field| field == "_score"))
}

/// A relevance score to three significant digits: `4.249905586242676` is `4.25`, `0.00312` stays
/// `0.00312`. Enough to see how far apart two hits rank, which is all a score tells an agent.
fn round_score(score: f64) -> f64 {
    if score == 0.0 || !score.is_finite() {
        return score;
    }
    let magnitude = score.abs().log10().floor() as i32;
    let scale = 10f64.powi(2 - magnitude);
    (score * scale).round() / scale
}

/// A hit's `_grep` as its lines alone: `[[line, text], …]`, the element's position third when the
/// field is an array, under `{lines, lines_total}` when the lines were cut at their cap.
///
/// The field is the one the caller named, and `ranges` — byte offsets of each match within its
/// line — serve a renderer highlighting it; an agent reads the line. The HTTP API keeps both.
fn compact_grep(grep: &mut JsonValue) {
    let Some(object) = grep.as_object() else {
        return;
    };
    let lines: Vec<JsonValue> = object
        .get("lines")
        .and_then(|lines| lines.as_array())
        .map(|lines| {
            lines
                .iter()
                .map(|line| {
                    let mut entry = vec![
                        line.get("line").cloned().unwrap_or(JsonValue::Null),
                        line.get("text").cloned().unwrap_or(JsonValue::Null),
                    ];
                    if let Some(element) = line.get("element") {
                        entry.push(element.clone());
                    }
                    JsonValue::Array(entry)
                })
                .collect()
        })
        .unwrap_or_default();
    *grep = match object.get("lines_total") {
        Some(total) => serde_json::json!({ "lines": lines, "lines_total": total }),
        None => JsonValue::Array(lines),
    };
}

/// Shape a search answer for an agent: what it acts on, once.
///
/// The engine's own account goes ([`ENGINE_ACCOUNT_KEYS`]), `_score` stays only when named, and
/// `_grep` comes as its lines. With a projection the hits
/// become `columns` and `rows` — the field names once instead of on every hit, which on a page of
/// short code-search hits was over a third of the text. The columns are the keys in the order the
/// hits carry them, which is the order the fields were asked in, then the metadata a hit gained
/// (`_grep`, `_truncated_arrays`, `_matched_elements`); a hit without one holds `null` there.
/// Everything that explains the answer — `total_hits`, `errors`, `grep`, `metrics`, `_warning`,
/// `schema_divergence` — is left as it was.
///
/// Run after [`annotate_search_response`], which reads `hits_returned`, and before
/// [`cap_response_bytes`], so the cap measures what is sent.
fn shape_for_agent(response: &mut JsonValue, shape: &AgentShape) {
    let Some(object) = response.as_object_mut() else {
        return;
    };
    for key in ENGINE_ACCOUNT_KEYS {
        object.remove(*key);
    }
    let mut hits = match object.remove("hits") {
        Some(JsonValue::Array(hits)) => hits,
        Some(other) => {
            object.insert("hits".to_string(), other);
            return;
        }
        None => return,
    };
    if shape.count_only {
        return;
    }

    for hit in &mut hits {
        let Some(hit) = hit.as_object_mut() else {
            continue;
        };
        if shape.keep_score {
            if let Some(score) = hit.get_mut("_score")
                && let Some(value) = score.as_f64()
            {
                *score = serde_json::Number::from_f64(round_score(value))
                    .map(JsonValue::Number)
                    .unwrap_or(JsonValue::Null);
            }
        } else {
            hit.remove("_score");
        }
        if let Some(grep) = hit.get_mut("_grep") {
            compact_grep(grep);
        }
    }

    let Some(projected) = &shape.projected else {
        object.insert("hits".to_string(), JsonValue::Array(hits));
        return;
    };

    let mut columns: Vec<String> = Vec::new();
    if let Some(lead) = shape.lead
        && hits.iter().any(|hit| hit.get(lead).is_some())
    {
        columns.push(lead.to_string());
    }
    for hit in &hits {
        if let Some(hit) = hit.as_object() {
            for key in hit.keys() {
                if !columns.contains(key) {
                    columns.push(key.clone());
                }
            }
        }
    }
    // No hit to read the keys from: the fields asked for, so an empty page still says what its
    // rows would have held.
    if hits.is_empty() {
        columns = shape.lead.map(str::to_string).into_iter().collect();
        for field in projected {
            if !columns.contains(field) {
                columns.push(field.clone());
            }
        }
    }

    let rows: Vec<JsonValue> = hits
        .into_iter()
        .map(|hit| {
            let mut hit = match hit {
                JsonValue::Object(hit) => hit,
                _ => serde_json::Map::new(),
            };
            JsonValue::Array(
                columns
                    .iter()
                    .map(|column| hit.remove(column).unwrap_or(JsonValue::Null))
                    .collect(),
            )
        })
        .collect();
    object.insert(
        "columns".to_string(),
        JsonValue::Array(columns.into_iter().map(JsonValue::String).collect()),
    );
    object.insert("rows".to_string(), JsonValue::Array(rows));
}

/// The MCP sort request's spelling of a sort as the storage one.
///
/// The two `SortSpec`s are the same record declared in two crates — the MCP one is what the
/// tool schema advertises, the storage one is what the engine runs — and this is the only
/// place the spelling is translated. A `From` impl cannot carry it: both types are foreign to
/// the one crate that sees both, and the `mcp` crate deliberately holds no dependency on
/// `storage`.
fn to_storage_sort(sort: cameodb_mcp::SortSpec) -> storage::SortSpec {
    storage::SortSpec {
        field: sort.field,
        order: match sort.order {
            cameodb_mcp::SortOrder::Desc => storage::SortOrder::Desc,
            cameodb_mcp::SortOrder::Asc => storage::SortOrder::Asc,
        },
    }
}

/// Resolve the window this search will run with, or refuse it.
///
/// Checked on the values the search will actually run with rather than on the arguments, because
/// the query string is a second door into the same numbers: `limit 5000000 offset 900000` written
/// inline reaches this after the arguments have already been validated and found absent.
///
/// The rule itself is [`SearchWindow::checked`], which shares it with the schema-side check
/// through [`cameodb_mcp::checked_search_window`], so a caller cannot get a different answer
/// by asking a different way.
fn effective_window(
    state: &AppState,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<SearchWindow, ToolError> {
    SearchWindow::checked(
        limit,
        offset,
        state.router.default_search_limit(),
        state.max_search_limit,
    )
    .map_err(ToolError::caller)
}

/// The `limit` a search runs with, when it is not the node's: the call's, else the one `shape`
/// sets, within what this node returns at most. And whether the shape was asked.
fn limit_or_shape(
    state: &AppState,
    named: Option<usize>,
    shape: &AnswerShape,
) -> (Option<usize>, bool) {
    match (named, shape.limit) {
        (None, Some(limit)) => (Some(limit.min(state.max_search_limit)), true),
        _ => (named, false),
    }
}

/// Resolve the array cap this search will run with, or refuse it — on the value the search will
/// run with, inline clause included, for the reason [`effective_window`] checks the window.
fn effective_array_limit(state: &AppState, array: Option<usize>) -> Result<usize, ToolError> {
    state.checked_array_limit(array).map_err(ToolError::caller)
}

/// Say what a caller cannot read off the hits: why a page is empty, and when its order is only
/// approximate.
///
/// One `_warning`, built from every note that applies, because the field is documented as
/// "present when the response needs explaining" — two notes is still one explanation, and a
/// caller that has learned to read `_warning` should not have to learn a second key.
///
/// The order of the checks is the order a reader needs them in: an empty page is answered first
/// (it is the thing they are looking at), then why the query might have matched nothing, then
/// how far to trust the order of what did come back.
fn annotate_search_response(
    response: &mut JsonValue,
    query: &str,
    window: SearchWindow,
    total_hits: usize,
    why_empty: Vec<String>,
) {
    let hits_returned = response
        .get("hits_returned")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let mut notes: Vec<String> = Vec::new();

    if hits_returned == 0 {
        // A page past the end and a query that matched nothing are different failures with the
        // same shape, and only one of them is the query's fault.
        match paged_past_the_end(window.offset, total_hits) {
            Some(note) => notes.push(note),
            // A clause found to match nothing on its own is the reason, count-only included, and
            // the general advice (try `OR`, unquote a phrase) beside it would point elsewhere.
            None if !why_empty.is_empty() => notes.extend(why_empty),
            // `limit 0` is count-only and returns no hits on purpose, so it is not explained.
            None if window.limit > 0 => notes.extend(zero_results_advice(query)),
            None => {}
        }
    }

    // A page that is short for a reason paging does not explain. Checked after the empty-page
    // cases and before the ordering note, which is the order a reader needs: what is here, why
    // some of it is not, then how far to trust the arrangement of what is.
    if let Some(note) = short_page_note(
        hits_returned as usize,
        total_hits,
        window.offset,
        window.limit,
    ) {
        notes.push(note);
    }

    if let Some(field) = response
        .get(APPROXIMATE_SORT_FIELD)
        .and_then(|value| value.as_str())
    {
        notes.push(approximate_sort_note(field));
    }

    if let Some(kinds) = response
        .get(SORT_KINDS_FIELD)
        .and_then(|value| value.as_array())
    {
        let kinds: Vec<&str> = kinds.iter().filter_map(|kind| kind.as_str()).collect();
        notes.push(sort_kinds_note(&kinds));
    }

    // One index's account is the value itself; a federated search keys one per index narrowed.
    match response.get(NARROWED_DEFAULT_FIELDS) {
        Some(value) if value.get("searched").is_some() => {
            if let Ok(narrowed) = serde_json::from_value(value.clone()) {
                notes.push(narrowed_default_fields_note(None, &narrowed));
            }
        }
        Some(JsonValue::Object(per_index)) => {
            for (index, value) in per_index {
                if let Ok(narrowed) = serde_json::from_value(value.clone()) {
                    notes.push(narrowed_default_fields_note(Some(index), &narrowed));
                }
            }
        }
        _ => {}
    }

    if notes.is_empty() {
        return;
    }
    if let Some(obj) = response.as_object_mut() {
        obj.insert("_warning".to_string(), JsonValue::String(notes.join(" ")));
    }
}

/// Whether `clause` alone matches nothing on `index`: a count, no hits fetched.
async fn clause_matches_nothing(state: &AppState, index: &str, clause: &str) -> bool {
    let result = state
        .router
        .route_and_handle(
            ClientOp::Search {
                spent_ms: None,
                wait_ms: None,
                index: index.to_string(),
                query: clause.to_string(),
                limit: Some(0),
                offset: Some(0),
                fields: None,
                sort: None,
                array_limit: None,
                match_elements: false,
                metrics: None,
                grep: None,
            },
            None,
            OperationType::Read,
        )
        .await;
    // A count that could not be read says nothing, so it blames nothing.
    result
        .ok()
        .and_then(|response| response.get("total_hits").and_then(|v| v.as_u64()))
        == Some(0)
}

/// Why a search that matched nothing may have: a whole-value clause written in another case, or
/// another way.
///
/// Read only on the zero-hit path, so a search that found something pays nothing. The index's
/// schema says which clauses name a field matched as a whole value as written — a `string`
/// field, or a `text` one under `raw` — and each such clause, at most three, is counted alone,
/// the counts side by side: every one that matches nothing on its own is named with what to try,
/// so two clauses written in the wrong case cost one round, and a clause that was right beside a
/// wrong one is never blamed. Also returns the clauses, so the caller can unquote their values
/// for the general advice, which would otherwise read a quoted value as a phrase.
async fn whole_value_retry(
    state: &AppState,
    index: &str,
    query: &str,
) -> (Vec<WholeValueClause>, Option<String>) {
    let fields = extract_field_info(&index_schema(state, index).await);
    let clauses = string_value_clauses(query, &fields);
    let empty = futures::future::join_all(
        clauses
            .iter()
            .take(3)
            .map(|clause| clause_matches_nothing(state, index, &clause.text)),
    )
    .await;
    let emptied: Vec<&WholeValueClause> = clauses
        .iter()
        .zip(empty)
        .filter(|(_, empty)| *empty)
        .map(|(clause, _)| clause)
        .collect();
    let note = whole_value_advice(&emptied);
    (clauses, note)
}

pub(super) fn search_index(
    state: AppState,
    index: McpIndexSearchRequest,
    query: String,
    bounds: McpSearchBounds,
) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
    Box::pin(async move {
        let index_name = index.index.clone();

        // Preprocess query to extract return/limit/offset/sort modifiers (same as HTTP server)
        let inline = parse_query_keywords(&query);
        let cleaned_query = inline.query;
        let cleaned_for_advice = cleaned_query.clone();

        // Merge MCP-provided values with parsed values (MCP takes precedence for limit/fields),
        // and what neither says with what the operator set for this index.
        let answer_shape = state.system_store.shapes().of(&index_name);
        let (limit, limit_filled) =
            limit_or_shape(&state, bounds.limit.or(inline.limit), &answer_shape);
        let window = effective_window(&state, limit, bounds.offset.or(inline.offset))?;
        let array_limit = effective_array_limit(&state, bounds.array.or(inline.array))?;
        let match_elements = state.match_elements(bounds.matches.or(inline.matches));
        let mut filled = fill(
            &answer_shape,
            index.fields.or(inline.fields),
            bounds.chars.or(inline.chars),
            window.limit == 0,
        );
        if limit_filled {
            filled.applied.push("limit");
        }
        // The argument wins over an inline `sort` clause, as `limit` and `fields` do: a caller
        // that passed a structured sort chose it deliberately, where the clause may be part of
        // a query string it copied.
        let final_sort = index.sort.map(to_storage_sort).or(inline.sort);
        // The structured argument wins over `min(f)`/`max(f)` clauses in the query, the same
        // precedence `sort` holds: an agent that passed both chose the argument deliberately.
        let metrics = index
            .metrics
            .map(|asked| storage::MetricsSpec {
                min: asked.min,
                max: asked.max,
                values: asked.values,
                top: asked.top,
            })
            .or(inline.metrics);
        // The argument wins over an inline `grep field:/pattern/`, as `metrics` does.
        let grep = index
            .grep
            .map(|asked| storage::grep::GrepSpec {
                field: asked.field,
                pattern: asked.pattern,
                case_sensitive: asked.case_sensitive,
            })
            .or(inline.grep);

        let search = |fields: Option<Vec<String>>| {
            state.router.route_and_handle(
                ClientOp::Search {
                    spent_ms: None,
                    wait_ms: None,
                    index: index_name.clone(),
                    query: cleaned_query.clone(),
                    limit: Some(window.limit),
                    offset: Some(window.offset),
                    fields,
                    sort: final_sort.clone(),
                    array_limit: Some(array_limit),
                    match_elements,
                    metrics: metrics.clone(),
                    grep: grep.clone(),
                },
                None,
                OperationType::Read,
            )
        };
        let mut result = search(filled.fields.clone()).await;
        if result
            .as_ref()
            .is_ok_and(|answer| filled.selects_nothing_of(answer))
        {
            filled.whole_documents();
            result = search(None).await;
        }

        match result {
            Ok(mut response) => {
                filled.overlook_missing_fields(&mut response);
                // Checked before the hits are described, since a dropped clause makes the
                // rest of this response answer a different query.
                refuse_if_clauses_discarded(&response).map_err(ToolError::caller)?;

                let total_hits = response
                    .get("total_hits")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);

                let (unquoted, why_empty) = if total_hits == 0 {
                    let (clauses, note) =
                        whole_value_retry(&state, &index_name, &cleaned_for_advice).await;
                    (without_string_value_quotes(&query, &clauses), note)
                } else {
                    (query.clone(), None)
                };
                annotate_search_response(
                    &mut response,
                    &unquoted,
                    window,
                    total_hits as usize,
                    why_empty.into_iter().collect(),
                );
                if let Some(max) = filled.chars {
                    crate::query::cap_hit_strings(&mut response, max);
                }
                if !filled.applied.is_empty() {
                    response[DEFAULTS_APPLIED] = serde_json::json!(filled.applied);
                }
                if let Some(note) = answer_shape.note() {
                    response["note"] = JsonValue::from(note);
                }
                shape_for_agent(
                    &mut response,
                    &AgentShape {
                        keep_score: names_score(filled.fields.as_deref()),
                        projected: filled.fields,
                        count_only: window.limit == 0,
                        lead: None,
                    },
                );
                cap_response_bytes(
                    &mut response,
                    bounds.byte_allowance(state.max_response_bytes),
                );
                Ok(response)
            }
            Err(err) => {
                let err_str = err.to_string();

                // A missing-field error gets the fields the mistyped name probably
                // meant, read from the schema — the correction belongs in the error,
                // and the field list itself stays on `describe_index` where it is
                // expected rather than appended to every failure.
                if names_a_missing_field(&err_str)
                    && let Ok(schema_result) = state
                        .router
                        .handle_client_op(ClientOp::GetConfig {
                            index: index_name.clone(),
                            paths_under: None,
                        })
                        .await
                {
                    let field_infos = extract_field_info(&schema_result);
                    if !field_infos.is_empty() {
                        return Err(ToolError::caller(with_field_suggestions(
                            &err_str,
                            &index_name,
                            &field_infos,
                            &query,
                        )));
                    }
                }

                Err(tool_error(err))
            }
        }
    })
}

/// Cut the strings of each hit to what holds on the index it came from.
fn cap_strings_by_index(response: &mut JsonValue, names: &[String], filled: &[Filled]) {
    let Some(hits) = response.get_mut("hits").and_then(JsonValue::as_array_mut) else {
        return;
    };
    for hit in hits {
        let source = hit.get("_index_source").and_then(JsonValue::as_str);
        let max = names
            .iter()
            .position(|name| Some(name.as_str()) == source)
            .and_then(|at| filled[at].chars);
        if let Some(max) = max {
            storage::cap_document_strings(hit, max);
        }
    }
}

/// Say on a federated answer what was filled in, and pass on the operator's notes: the settings
/// by index, `*` for the one window, and the notes by index, or as one `note` where every index
/// has the same.
fn describe_filled<'a>(
    response: &mut JsonValue,
    limit_filled: bool,
    answered: impl Iterator<Item = (&'a str, &'a Filled, AnswerShape)>,
) {
    let mut applied = JsonMap::new();
    let mut notes: Vec<(&str, Option<String>)> = Vec::new();
    if limit_filled {
        applied.insert(EVERY_INDEX.to_string(), serde_json::json!(["limit"]));
    }
    for (index, filled, shape) in answered {
        if !filled.applied.is_empty() {
            applied.insert(index.to_string(), serde_json::json!(filled.applied));
        }
        notes.push((index, shape.note().map(str::to_string)));
    }
    if !applied.is_empty() {
        response[DEFAULTS_APPLIED] = JsonValue::Object(applied);
    }
    match notes.first() {
        Some((_, Some(first))) if notes.iter().all(|(_, note)| note.as_ref() == Some(first)) => {
            response["note"] = JsonValue::from(first.as_str());
        }
        _ => {
            let by_index: JsonMap<String, JsonValue> = notes
                .into_iter()
                .filter_map(|(index, note)| Some((index.to_string(), note?.into())))
                .collect();
            if !by_index.is_empty() {
                response["notes"] = JsonValue::Object(by_index);
            }
        }
    }
}

pub(super) fn search_across_indexes(
    state: AppState,
    indexes: Vec<McpIndexSearchRequest>,
    query: String,
    bounds: McpSearchBounds,
) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
    Box::pin(async move {
        // Preprocess query to extract return/limit/offset/sort modifiers (same as HTTP server)
        let inline = parse_query_keywords(&query);
        let cleaned_query = inline.query;
        let cleaned_for_advice = cleaned_query.clone();
        // An extreme over rows from different indexes is no index's answer, so the clause is
        // refused here rather than dropped — `search_index` takes it.
        if inline.metrics.is_some() {
            return Err(ToolError::caller(format!(
                "search_across_indexes does not take min(...), max(...) or values(...) clauses: \
                 its rows come from different indexes. Call search_index on one index for \
                 '{query}'."
            )));
        }
        // A grep names one index's field and its trigram column, so it is one index's search.
        if inline.grep.is_some() {
            return Err(ToolError::caller(format!(
                "search_across_indexes does not take a grep clause: it names one index's field. \
                 Call search_index on each index for '{query}'."
            )));
        }
        let parsed_fields = inline.fields;
        let parsed_sort = inline.sort;

        // One derivation, so that the window asked of each index, the window the merge takes,
        // and the window reported back are the same numbers — including when they come from an
        // inline clause or from this node's configured default.
        // One answer has one window, so a `limit` nobody named is the one set for all indexes,
        // not any one index's own.
        let shapes = state.system_store.shapes();
        let (limit, limit_filled) = limit_or_shape(
            &state,
            bounds.limit.or(inline.limit),
            &shapes.of(EVERY_INDEX),
        );
        let window = effective_window(&state, limit, bounds.offset.or(inline.offset))?;
        // One cap for every index, as one window is: the argument, else the inline clause, else
        // this node's default.
        let array_limit = effective_array_limit(&state, bounds.array.or(inline.array))?;
        let chars = bounds.chars.or(inline.chars);
        let match_elements = state.match_elements(bounds.matches.or(inline.matches));
        let requested_limit = window.limit;
        let requested_offset = window.offset;

        // The answer is one list, so it has one order: an index's own sort, else the query's, and
        // the same for all. Merged under one index's sort, the hits of an index with another, or
        // with none, landed where neither puts them, and an agent cannot see that.
        let mut sorts = indexes.iter().map(|asked| {
            let own = asked.sort.clone().map(to_storage_sort);
            own.or_else(|| parsed_sort.clone())
        });
        let global_sort = sorts.next().flatten();
        if sorts.any(|sort| sort != global_sort) {
            return Err(ToolError::caller(
                "search_across_indexes merges its indexes into one order, and they were given \
                 different ones. Give every index the same `sort`, or write it once in the query \
                 ('sort field:desc'); for an order of each index's own, call search_index with \
                 `queries`."
                    .to_string(),
            ));
        }

        // Fields and characters are each index's own: what the call says, else what is set for
        // that index. In the order the indexes were named; a search that gives up the fields
        // filled in for it writes its entry again.
        let index_names: Vec<String> = indexes.iter().map(|req| req.index.clone()).collect();
        let mut filled: Vec<Filled> = indexes
            .iter()
            .map(|req| {
                fill(
                    &shapes.of(&req.index),
                    req.fields.clone().or_else(|| parsed_fields.clone()),
                    chars,
                    window.limit == 0,
                )
            })
            .collect();

        // Each index is searched concurrently with the others, up to
        // `MAX_CONCURRENT_INDEX_SEARCHES` at a time — the rest start as those finish.
        let searches = indexes.into_iter().zip(filled.clone()).enumerate().map(
            |(named_at, (index_request, mut filled))| {
                let McpIndexSearchRequest {
                    index,
                    fields: _,
                    sort: _,
                    metrics: _,
                    grep: _,
                } = index_request;
                let index_name = index.clone();
                let state = state.clone();
                let cleaned_query = cleaned_query.clone();
                let sort = global_sort.clone();

                async move {
                    // The merge below orders by `_sort_key`, so this is the one caller that
                    // needs it to survive the routing path. The strip after the merge is what
                    // keeps it off the response.
                    //
                    // Every index is asked for the whole window *from the front* — the same rule
                    // the shard gather follows, for the same reason (`SearchWindow::fetch_count`).
                    // Passing the caller's `offset` down here would apply it twice: once inside
                    // each index, dropping rows that belong on this page, and again at the merge
                    // below. Page 2 of a federated search would then be page 3 of an order
                    // assembled from the wrong candidates.
                    let search = |fields: Option<Vec<String>>| {
                        state.router.route_and_handle_keeping_sort_keys(
                            ClientOp::Search {
                                spent_ms: None,
                                wait_ms: None,
                                index: index.clone(),
                                query: cleaned_query.clone(),
                                limit: Some(window.fetch_count()),
                                offset: None,
                                fields,
                                sort: sort.clone(),
                                array_limit: Some(array_limit),
                                match_elements,
                                metrics: None,
                                grep: None,
                            },
                            None,
                            OperationType::Read,
                        )
                    };
                    let mut result = search(filled.fields.clone()).await;
                    if result
                        .as_ref()
                        .is_ok_and(|answer| filled.selects_nothing_of(answer))
                    {
                        filled.whole_documents();
                        result = search(None).await;
                    }

                    (named_at, index_name, filled, result)
                }
            },
        );
        let mut search_futures =
            stream::iter(searches).buffer_unordered(MAX_CONCURRENT_INDEX_SEARCHES);

        // One block per index, held against the position the caller named it at. The searches
        // finish in whatever order they finish, and a merge that let that decide a tie would
        // answer one query differently on each run.
        let mut blocks: Vec<(usize, Vec<JsonValue>)> = Vec::new();
        let mut total_hits = 0u64;
        // The indexes that answered, for explaining an empty result per index.
        let mut answered: Vec<String> = Vec::new();
        // What could not be reached, named so the caller can tell which part of its request
        // is missing from the answer. An index that fails does not sink the ones that
        // answered: partial results with an explicit account of the gap are actionable,
        // where a failed call throws away work that succeeded.
        let mut errors: Vec<JsonValue> = Vec::new();
        let mut approximate_sort: Option<String> = None;
        // Per index, unlike the approximate sort: each index has its own schema and its own
        // declared list, so which default fields a bare term reached differs between them.
        let mut narrowed_default_fields = JsonMap::new();
        let mut schema_divergence = JsonMap::new();

        while let Some((named_at, index_name, used, result)) = search_futures.next().await {
            filled[named_at] = used;
            // Schema-aware error handling
            let mut result = match result {
                Ok(r) => r,
                Err(err) => {
                    let err_str = err.to_string();
                    // The errors array is part of a successful result, so it gets the
                    // caller-facing text — a caller-fault message as raised, an internal
                    // fault masked the way the call's own failure would be.
                    let mut message = tool_error(err).into_response_text();
                    if names_a_missing_field(&err_str)
                        && let Ok(schema_result) = state
                            .router
                            .handle_client_op(ClientOp::GetConfig {
                                index: index_name.clone(),
                                paths_under: None,
                            })
                            .await
                    {
                        let field_infos = extract_field_info(&schema_result);
                        if !field_infos.is_empty() {
                            message =
                                with_field_suggestions(&err_str, &index_name, &field_infos, &query);
                        }
                    }

                    errors.push(serde_json::json!({"index": index_name, "error": message}));
                    continue;
                }
            };

            filled[named_at].overlook_missing_fields(&mut result);
            // One query string covers every index, so a dropped clause affects the whole
            // merge rather than this index alone.
            if let Err(refusal) = refuse_if_clauses_discarded(&result) {
                return Err(ToolError::caller(format!(
                    "index '{index_name}': {refusal}"
                )));
            }

            let index_hits = result
                .get("total_hits")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);

            total_hits += index_hits;
            answered.push(index_name.clone());
            errors.extend(read_in_part(&index_name, &result));
            // One index sorting approximately makes the merged order approximate, since these
            // hits are merged with the rest and the sample they came from is not the whole of
            // what matched there.
            approximate_sort = approximate_sort.or_else(|| {
                result
                    .get(APPROXIMATE_SORT_FIELD)
                    .and_then(|value| value.as_str())
                    .map(str::to_string)
            });
            if let Some(narrowed) = result.get(NARROWED_DEFAULT_FIELDS) {
                narrowed_default_fields.insert(index_name.clone(), narrowed.clone());
            }
            if let Some(divergence) = result.get(SCHEMA_DIVERGENCE_FIELD) {
                schema_divergence.insert(index_name.clone(), divergence.clone());
            }

            // The hits move out of the response rather than being copied out of it. On this
            // surface a hit *is* the document — MCP answers with bodies, not with references —
            // so deep-cloning every one of them to stamp `_index_source` on the copy doubled the
            // peak memory of every federated response, out of a value this function already
            // owns and drops at the end of the iteration. Taking the array costs a pointer
            // swap, and the stamp then happens in place.
            if let Some(hits) = result
                .get_mut("hits")
                .and_then(|value| value.as_array_mut())
            {
                let mut block = std::mem::take(hits);
                for hit in &mut block {
                    if let Some(hit_obj) = hit.as_object_mut() {
                        hit_obj.insert(
                            "_index_source".to_string(),
                            JsonValue::String(index_name.clone()),
                        );
                    }
                }
                blocks.push((named_at, block));
            }
        }

        // Nothing answered. Reported as a failure rather than as an empty result, because
        // an empty `hits` beside a populated `errors` reads to an agent exactly like a query
        // that legitimately matched nothing — which is the one reading that must not be
        // available. Partial failure is a success; total failure is not.
        if !errors.is_empty() && answered.is_empty() {
            let detail = errors
                .iter()
                .map(|entry| {
                    format!(
                        "{}: {}",
                        entry["index"].as_str().unwrap_or("?"),
                        entry["error"].as_str().unwrap_or("unknown error")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            return Err(ToolError::caller(format!(
                "no index in this search could be read — {detail}"
            )));
        }

        // Ordered by the requested sort when there is one, otherwise by relevance — and, where
        // those tie, by the order the caller named the indexes in. The same merge the routing
        // layer uses across shards and nodes, one level up.
        blocks.sort_by_key(|(named_at, _)| *named_at);
        let merged_hits = order_hit_blocks(
            blocks.into_iter().map(|(_, block)| block).collect(),
            global_sort.as_ref(),
            window,
        );

        let hits_returned = merged_hits.len();

        let mut response = serde_json::json!({
            "hits": merged_hits,
            "hits_returned": hits_returned,
            "total_hits": total_hits,
            "limit": requested_limit,
            "offset": requested_offset,
        });
        // The internal `_sort_key` leaves here, saying first whether the page ordered on keys of
        // more than one kind: one field may be typed differently in each index.
        strip_sort_keys(&mut response);

        // Present only when something is missing, so that its presence means something. The
        // engine's own search response uses the same key for shard-level failures.
        if !errors.is_empty()
            && let Some(obj) = response.as_object_mut()
        {
            obj.insert("errors".to_string(), JsonValue::Array(errors));
        }

        // The merge strips `_sort_key` but nothing has carried the approximation forward yet, so
        // put it on the response before it is annotated — `annotate_search_response` reads it
        // from there, exactly as it does for a single-index search.
        if let Some(field) = approximate_sort
            && let Some(obj) = response.as_object_mut()
        {
            obj.insert(APPROXIMATE_SORT_FIELD.to_string(), JsonValue::String(field));
        }
        if !narrowed_default_fields.is_empty()
            && let Some(obj) = response.as_object_mut()
        {
            obj.insert(
                NARROWED_DEFAULT_FIELDS.to_string(),
                JsonValue::Object(narrowed_default_fields),
            );
        }
        if !schema_divergence.is_empty()
            && let Some(obj) = response.as_object_mut()
        {
            obj.insert(
                SCHEMA_DIVERGENCE_FIELD.to_string(),
                JsonValue::Object(schema_divergence),
            );
        }

        // Nothing matched anywhere: each index that answered is asked the single-index question
        // against its own schema, since one field can be a whole-value field in one index and
        // text in another. Named per index, at most five, in the order they answered.
        let mut all_clauses = Vec::new();
        let mut why_empty = Vec::new();
        if total_hits == 0 {
            for index_name in answered.iter().take(5) {
                let (clauses, note) =
                    whole_value_retry(&state, index_name, &cleaned_for_advice).await;
                all_clauses.extend(clauses);
                if let Some(note) = note {
                    why_empty.push(format!("Index '{index_name}': {note}"));
                }
            }
        }
        let advice_query = without_string_value_quotes(&query, &all_clauses);
        annotate_search_response(
            &mut response,
            &advice_query,
            window,
            total_hits as usize,
            why_empty,
        );

        cap_strings_by_index(&mut response, &index_names, &filled);
        describe_filled(
            &mut response,
            limit_filled,
            index_names
                .iter()
                .zip(&filled)
                .filter(|(name, _)| answered.contains(name))
                .map(|(name, filled)| (name.as_str(), filled, shapes.of(name))),
        );
        // A table only when every index searched is projected: one without a projection returns
        // whole documents, and its rows beside the others' would be columns of nulls.
        let projected = filled.iter().all(|index| index.fields.is_some()).then(|| {
            let mut union: Vec<String> = Vec::new();
            for field in filled
                .iter()
                .flat_map(|index| index.fields.iter().flatten())
            {
                if !union.contains(field) {
                    union.push(field.clone());
                }
            }
            union
        });
        shape_for_agent(
            &mut response,
            &AgentShape {
                keep_score: filled
                    .iter()
                    .any(|index| names_score(index.fields.as_deref())),
                projected,
                count_only: window.limit == 0,
                lead: Some("_index_source"),
            },
        );
        cap_response_bytes(
            &mut response,
            bounds.byte_allowance(state.max_response_bytes),
        );
        Ok(response)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn response_with(hits: usize) -> JsonValue {
        let hits: Vec<JsonValue> = (0..hits)
            .map(|n| json!({"id": format!("d{n:03}"), "body": "x".repeat(100)}))
            .collect();
        json!({
            "hits": hits,
            "hits_returned": hits.len(),
            "total_hits": 5_000,
            "limit": 100,
        })
    }

    /// A response inside the allowance is left exactly as it was.
    ///
    /// The trim has to be invisible in the ordinary case: a `_truncated` flag on a complete
    /// response would teach an agent to distrust every result it reads.
    #[test]
    fn a_response_that_fits_is_untouched() {
        let mut response = response_with(3);
        let before = response.clone();
        cap_response_bytes(&mut response, 1024 * 1024);
        assert_eq!(response, before);
        assert!(response.get("_truncated").is_none());
        assert!(response.get("_omitted_hits").is_none());
    }

    /// What is dropped is accounted for, and what matched is not restated.
    #[test]
    fn an_oversized_response_is_trimmed_and_says_so() {
        let mut response = response_with(50);
        cap_response_bytes(&mut response, 1_000);

        let kept = response["hits"].as_array().expect("hits").len();
        assert!(kept > 0 && kept < 50, "kept {kept} of 50");
        assert_eq!(response["_truncated"], json!(true));
        assert_eq!(response["_omitted_hits"].as_u64(), Some((50 - kept) as u64));
        // `total_hits` counts what matched, which trimming does not change.
        assert_eq!(response["total_hits"].as_u64(), Some(5_000));
        let warning = response["_warning"].as_str().unwrap_or_default();
        assert!(
            warning.contains("Narrow the query"),
            "the trim should say what to do about it: {response}"
        );
        assert!(
            warning.contains("1000 bytes"),
            "the trim should name the bound it hit, so an operator knows which knob: {warning}"
        );

        // Within the allowance it was given, give or take the closing bracket.
        let size = serde_json::to_vec(&response).expect("serialize").len();
        assert!(
            size < 1_000 + 600,
            "trimmed to {size} bytes against an allowance of 1000"
        );
    }

    /// The hits kept are the front of the order, not a sample of it.
    #[test]
    fn a_trim_keeps_the_highest_ranked_hits() {
        let mut response = response_with(20);
        cap_response_bytes(&mut response, 800);
        let ids: Vec<String> = response["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .filter_map(|hit| hit["id"].as_str().map(str::to_string))
            .collect();
        assert!(ids.len() > 1 && ids.len() < 20, "kept {}", ids.len());
        let expected: Vec<String> = (0..ids.len()).map(|n| format!("d{n:03}")).collect();
        assert_eq!(ids, expected, "the trim did not keep a prefix of the order");
    }

    /// One hit survives an allowance too small for any hit at all.
    ///
    /// A response trimmed to nothing reads exactly like a query that matched nothing, and those
    /// two must not look alike — so the caller gets one hit, the flag, and the count.
    #[test]
    fn a_single_oversized_hit_is_still_returned() {
        let mut response = response_with(5);
        cap_response_bytes(&mut response, 1);
        assert_eq!(response["hits"].as_array().expect("hits").len(), 1);
        assert_eq!(response["_truncated"], json!(true));
        assert_eq!(response["_omitted_hits"].as_u64(), Some(4));
    }

    /// A response with no hits has nothing to trim, which is what keeps the trim's advice and
    /// the zero-results advice from ever contending for `_warning`.
    #[test]
    fn an_empty_response_is_never_reported_as_trimmed() {
        let mut response = response_with(0);
        cap_response_bytes(&mut response, 1);
        assert!(response.get("_truncated").is_none());
        assert_eq!(response["hits"], json!([]));
    }

    /// A table is trimmed as hits are: from the end, under `rows`, and said.
    #[test]
    fn a_table_is_trimmed_by_its_rows() {
        let mut response = response_with(50);
        shape_for_agent(&mut response, &shape(Some(&["id", "body"]), false));
        cap_response_bytes(&mut response, 1_000);
        let rows = response["rows"].as_array().expect("rows");
        assert!(!rows.is_empty() && rows.len() < 50, "kept {}", rows.len());
        assert_eq!(rows[0][0], json!("d000"));
        assert_eq!(response["_truncated"], json!(true));
        assert_eq!(
            response["_omitted_hits"].as_u64(),
            Some((50 - rows.len()) as u64)
        );
    }

    fn shape(fields: Option<&[&str]>, keep_score: bool) -> AgentShape {
        AgentShape {
            projected: fields.map(|f| f.iter().map(|s| s.to_string()).collect()),
            keep_score,
            count_only: false,
            lead: None,
        }
    }

    /// An engine answer as the router returns it, for the shaping tests.
    fn engine_answer(hits: Vec<JsonValue>) -> JsonValue {
        json!({
            "hits": hits,
            "hits_returned": 2,
            "total_hits": 7,
            "limit": 2,
            "offset": 0,
            "took_ms": 3,
            "stats": {"shards": {"total": 4, "responded": 4, "failed": 0},
                      "timings_ms": {"parse": 0}, "fetched_docs": 2},
        })
    }

    /// With a projection: the field names once, then one array per hit in the order asked; the
    /// engine's account of itself gone, and what explains the answer kept.
    #[test]
    fn a_projected_answer_is_a_table_without_the_engine_account() {
        let mut response = engine_answer(vec![
            json!({"path": "a.rs", "line_from": 3, "_score": 4.249905586242676}),
            json!({"path": "b.rs", "line_from": 9, "_score": 1.1}),
        ]);
        response["errors"] = json!(["Shard 1: unreachable"]);
        shape_for_agent(&mut response, &shape(Some(&["path", "line_from"]), false));
        assert_eq!(
            response,
            json!({
                "total_hits": 7,
                "limit": 2,
                "offset": 0,
                "errors": ["Shard 1: unreachable"],
                "columns": ["path", "line_from"],
                "rows": [["a.rs", 3], ["b.rs", 9]],
            })
        );
    }

    /// `_score` named among the fields stays, at three significant digits, in the place asked.
    #[test]
    fn a_score_asked_for_is_a_rounded_column() {
        let mut response = engine_answer(vec![
            json!({"path": "a.rs", "_score": 4.249905586242676}),
            json!({"path": "b.rs", "_score": 0.0031234}),
        ]);
        shape_for_agent(&mut response, &shape(Some(&["path", "_score"]), true));
        assert_eq!(response["columns"], json!(["path", "_score"]));
        assert_eq!(response["rows"], json!([["a.rs", 4.25], ["b.rs", 0.00312]]));
    }

    #[test]
    fn a_score_rounds_to_three_significant_digits() {
        for (score, rounded) in [
            (4.249905586242676, 4.25),
            (0.6125780344009399, 0.613),
            (23.38597869873047, 23.4),
            (1.0, 1.0),
            (0.0, 0.0),
            (0.00031234, 0.000312),
        ] {
            assert_eq!(round_score(score), rounded, "{score}");
        }
    }

    /// Whole documents stay objects — they differ in what they hold — and still lose `_score`
    /// and the engine's account.
    #[test]
    fn an_unprojected_answer_keeps_its_documents() {
        let mut response = engine_answer(vec![
            json!({"id": "1", "title": "x", "_score": 2.0}),
            json!({"id": "2", "body": "y", "_score": 1.0}),
        ]);
        shape_for_agent(&mut response, &shape(None, false));
        assert_eq!(
            response,
            json!({"total_hits": 7, "limit": 2, "offset": 0,
                   "hits": [{"id": "1", "title": "x"}, {"id": "2", "body": "y"}]})
        );
    }

    /// Metadata a hit gained follows the fields asked for, and a hit without it holds `null`.
    /// A grep's lines come as `[line, text]`, the element third where the field is an array.
    #[test]
    fn metadata_is_a_column_and_grep_lines_are_pairs() {
        let mut response = engine_answer(vec![
            json!({"path": "a.rs", "_grep": {"field": "text", "lines": [
                {"line": 4, "text": "fn spawn(", "ranges": [[3, 8]]}]}}),
            json!({"path": "b.rs", "_grep": {"field": "text", "lines": [
                {"line": 1, "text": "x", "ranges": [[0, 1]], "element": 2}], "lines_total": 31}}),
            json!({"path": "c.rs", "_truncated_arrays": {"calls": 900}}),
        ]);
        shape_for_agent(&mut response, &shape(Some(&["path"]), false));
        assert_eq!(
            response["columns"],
            json!(["path", "_grep", "_truncated_arrays"])
        );
        assert_eq!(
            response["rows"],
            json!([
                ["a.rs", [[4, "fn spawn("]], null],
                ["b.rs", {"lines": [[1, "x", 2]], "lines_total": 31}, null],
                ["c.rs", null, {"calls": 900}],
            ])
        );
    }

    /// The window stays as it was honoured; an empty page still names its columns; a count has no
    /// hits to shape at all.
    #[test]
    fn windows_empty_pages_and_counts() {
        let mut paged = engine_answer(vec![]);
        paged["offset"] = json!(20);
        shape_for_agent(&mut paged, &shape(Some(&["path", "_score"]), true));
        assert_eq!(
            paged,
            json!({"total_hits": 7, "limit": 2, "offset": 20,
                   "columns": ["path", "_score"], "rows": []})
        );

        let mut counted = engine_answer(vec![]);
        counted["limit"] = json!(0);
        let mut count_only = shape(Some(&["path"]), false);
        count_only.count_only = true;
        shape_for_agent(&mut counted, &count_only);
        assert_eq!(counted, json!({"total_hits": 7, "limit": 0, "offset": 0}));
    }

    /// A federated table leads with the index each row came from.
    #[test]
    fn a_federated_table_leads_with_the_source_index() {
        let mut response = engine_answer(vec![
            json!({"title": "x", "_index_source": "books"}),
            json!({"title": "y", "_index_source": "papers"}),
        ]);
        let mut federated = shape(Some(&["title"]), false);
        federated.lead = Some("_index_source");
        shape_for_agent(&mut response, &federated);
        assert_eq!(response["columns"], json!(["_index_source", "title"]));
        assert_eq!(response["rows"], json!([["books", "x"], ["papers", "y"]]));
    }

    /// Each index's own characters, fields and note, told apart in the one answer.
    #[test]
    fn a_federated_answer_says_what_each_index_filled_in() {
        let books = AnswerShape {
            fields: Some(vec!["title".to_string()]),
            chars: Some(3),
            note: Some("Editions.".to_string()),
            ..AnswerShape::default()
        };
        let names = ["books".to_string(), "news".to_string()];
        let filled = [
            fill(&books, None, None, false),
            fill(&AnswerShape::default(), None, None, false),
        ];
        let answer = || {
            json!({"hits": [
                {"title": "abcdef", "_index_source": "books"},
                {"title": "abcdef", "_index_source": "news"},
            ]})
        };
        let mut response = answer();
        cap_strings_by_index(&mut response, &names, &filled);
        assert_eq!(response["hits"][0]["title"], "abc");
        assert_eq!(response["hits"][1]["title"], "abcdef");

        let told = |limit_filled, shapes: [AnswerShape; 2]| {
            let mut response = answer();
            let answered = names.iter().zip(&filled).zip(shapes);
            describe_filled(
                &mut response,
                limit_filled,
                answered.map(|((name, filled), shape)| (name.as_str(), filled, shape)),
            );
            response
        };
        let response = told(true, [books.clone(), AnswerShape::default()]);
        assert_eq!(
            response[DEFAULTS_APPLIED],
            json!({"*": ["limit"], "books": ["fields", "chars"]})
        );
        assert_eq!(response["notes"], json!({"books": "Editions."}));
        assert!(response.get("note").is_none());

        let response = told(false, [books.clone(), books]);
        assert_eq!(response["note"], "Editions.");
        assert!(response.get("notes").is_none());
    }
}
