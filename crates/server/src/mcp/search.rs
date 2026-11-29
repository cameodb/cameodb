//! The two search tools, and the merge that makes a federated one answerable.

use futures::{StreamExt, future::BoxFuture, stream};
use serde_json::{Map as JsonMap, Value as JsonValue};

use cameodb_mcp::{McpIndexSearchRequest, McpSearchBounds, ToolError};

use crate::cluster_coordinator::OperationType;
use crate::mcp::diagnostics::{
    WholeValueClause, approximate_sort_note, names_a_missing_field, narrowed_default_fields_note,
    paged_past_the_end, refuse_if_clauses_discarded, short_page_note, sort_kinds_note,
    string_value_clauses, tool_error, whole_value_advice, with_field_suggestions,
    without_string_value_quotes, zero_results_advice,
};
use crate::mcp::schema::{extract_field_info, index_schema};
use crate::node::{
    APPROXIMATE_SORT_FIELD, ClientOp, NARROWED_DEFAULT_FIELDS, SORT_KINDS_FIELD, SearchWindow,
    order_hit_blocks, strip_sort_keys,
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
/// `total_hits` is left alone: it counts what matched, which trimming does not change. What
/// changes is `hits_returned`, and `_omitted_hits` says how many were dropped here — dropped
/// from the end, so what remains is still the front of the same order.
///
/// One hit always survives, even one larger than the whole allowance. A response trimmed to
/// nothing reads exactly like a query that matched nothing, and the two must not look alike.
fn cap_response_bytes(response: &mut JsonValue, max_bytes: usize) {
    let Some(object) = response.as_object_mut() else {
        return;
    };
    let Some(JsonValue::Array(hits)) = object.remove("hits") else {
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
    object.insert("hits".to_string(), JsonValue::Array(hits));
    object.insert("hits_returned".to_string(), JsonValue::from(kept));

    if omitted > 0 {
        object.insert("_truncated".to_string(), JsonValue::Bool(true));
        object.insert("_omitted_hits".to_string(), JsonValue::from(omitted));
        // The same key the zero-results advice uses, and they cannot both apply: a response
        // with no hits has nothing to trim.
        object.insert(
            "_warning".to_string(),
            JsonValue::String(format!(
                "{omitted} of the hits for this query were left out: the full response would \
                 have exceeded the largest single message this node sends ({max_bytes} bytes). \
                 The ones returned are the highest ranked, in order. Narrow the query — add a \
                 field, a phrase or an `AND` clause — or ask for fewer fields with `return`, \
                 rather than reading these as the whole result."
            )),
        );
    }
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

        // Merge MCP-provided values with parsed values (MCP takes precedence for limit/fields)
        let window = effective_window(
            &state,
            bounds.limit.or(inline.limit),
            bounds.offset.or(inline.offset),
        )?;
        let array_limit = effective_array_limit(&state, bounds.array.or(inline.array))?;
        let match_elements = state.match_elements(bounds.matches.or(inline.matches));
        let final_fields = index.fields.or(inline.fields);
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

        let result = state
            .router
            .route_and_handle(
                ClientOp::Search {
                    spent_ms: None,
                    wait_ms: None,
                    index: index.index,
                    query: cleaned_query,
                    limit: Some(window.limit),
                    offset: Some(window.offset),
                    fields: final_fields,
                    sort: final_sort,
                    array_limit: Some(array_limit),
                    match_elements,
                    metrics,
                    grep,
                },
                None,
                OperationType::Read,
            )
            .await;

        match result {
            Ok(mut response) => {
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
                cap_response_bytes(&mut response, state.max_response_bytes);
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
                "search_across_indexes does not take min(...) or max(...) clauses: its rows \
                 come from different indexes. Call search_index on one index for '{query}'."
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
        let window = effective_window(
            &state,
            bounds.limit.or(inline.limit),
            bounds.offset.or(inline.offset),
        )?;
        // One cap for every index, as one window is: the argument, else the inline clause, else
        // this node's default.
        let array_limit = effective_array_limit(&state, bounds.array.or(inline.array))?;
        let match_elements = state.match_elements(bounds.matches.or(inline.matches));
        let requested_limit = window.limit;
        let requested_offset = window.offset;

        // Determine the global sort spec (if any) for the final merge.
        // Per-index sort takes precedence; fall back to query-parsed sort.
        let global_sort: Option<storage::SortSpec> = indexes
            .iter()
            .find_map(|req| req.sort.clone())
            .map(to_storage_sort)
            .or_else(|| parsed_sort.clone());

        // Read before the requests move into the futures below, for the "did anything at
        // all answer" test after the merge.
        let index_count = indexes.len();

        // Each index is searched concurrently with the others, up to
        // `MAX_CONCURRENT_INDEX_SEARCHES` at a time — the rest start as those finish.
        let searches = indexes
            .into_iter()
            .enumerate()
            .map(|(named_at, index_request)| {
                let McpIndexSearchRequest {
                    index,
                    fields,
                    sort,
                    metrics: _,
                    grep: _,
                } = index_request;
                let index_name = index.clone();
                let state = state.clone();
                let cleaned_query = cleaned_query.clone();
                let parsed_fields = parsed_fields.clone();
                let parsed_sort = parsed_sort.clone();

                async move {
                    // Merge MCP-provided fields/sort with parsed values
                    let final_fields = fields.or(parsed_fields);
                    let storage_sort = sort.map(to_storage_sort).or(parsed_sort);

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
                    let result = state
                        .router
                        .route_and_handle_keeping_sort_keys(
                            ClientOp::Search {
                                spent_ms: None,
                                wait_ms: None,
                                index: index.clone(),
                                query: cleaned_query,
                                limit: Some(window.fetch_count()),
                                offset: None,
                                fields: final_fields,
                                sort: storage_sort,
                                array_limit: Some(array_limit),
                                match_elements,
                                metrics: None,
                                grep: None,
                            },
                            None,
                            OperationType::Read,
                        )
                        .await;

                    (named_at, index_name, result)
                }
            });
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

        while let Some((named_at, index_name, result)) = search_futures.next().await {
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
        if !errors.is_empty() && errors.len() == index_count {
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

        cap_response_bytes(&mut response, state.max_response_bytes);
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
        assert_eq!(response["hits_returned"].as_u64(), Some(kept as u64));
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
        assert_eq!(response["hits_returned"].as_u64(), Some(0));
    }
}
