//! Describing the catalogue: what indexes exist, what is in them, and whether a query fits.

use futures::future::BoxFuture;
use serde_json::Value as JsonValue;

use cameodb_mcp::{McpAuthzRef, ToolError};

use crate::answer_shapes::AnswerShape;
use crate::authz::retain_visible_indexes;
use crate::cluster_coordinator::OperationType;
use crate::mcp::diagnostics::{analyze_query, cameodb_syntax_reference, left_open, tool_error};
use crate::mcp::schema::{
    absent_index_reason, catalogue_entry, enrich_index_entry, enrich_index_entry_owned,
    extract_field_info, extract_field_names, index_schema, select_fields, without_hints,
};
use crate::node::ClientOp;
use crate::state::AppState;

/// Every index of the cluster, each node's part of it added up: what `search_index` reaches. This
/// node's own listing left out an index only its peers held, and counted a part of the documents.
async fn catalogue(state: &AppState, include_data_size: bool) -> Result<JsonValue, ToolError> {
    state
        .router
        .route_and_handle(
            ClientOp::ListClusterIndexes { include_data_size },
            None,
            OperationType::Read,
        )
        .await
        .map_err(tool_error)
}

/// What to say of a listing some nodes gave no part of; `None` when every one did.
fn missing_nodes(listing: &JsonValue) -> Option<String> {
    let nodes = |key: &str| listing[key].as_u64().unwrap_or(0);
    let failed = nodes("nodes_failed");
    (failed > 0).then(|| {
        format!(
            "{failed} of {} nodes did not answer: an index only they hold is missing here, and \
             counts are without theirs.",
            failed + nodes("nodes_contacted")
        )
    })
}

pub(super) fn describe_index(
    state: AppState,
    index: String,
    paths_under: Option<String>,
    fields: Option<Vec<String>>,
) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
    Box::pin(async move {
        let listing = catalogue(&state, false).await?;
        let missing = missing_nodes(&listing);

        // The listing entry *is* the description. It used to be half of one — statistics here,
        // field definitions from a second `GetConfig`, stitched together by this function in a
        // shape neither endpoint used — which is how the tools came to describe every index as
        // having no fields at all while the bundled client, stitching differently, looked right.
        let entry = listing
            .get("indexes")
            .and_then(|value| value.as_array())
            .and_then(|indexes| {
                indexes
                    .iter()
                    .find(|item| item.get("name").and_then(|v| v.as_str()) == Some(index.as_str()))
            })
            .cloned()
            .ok_or_else(|| {
                let missing = missing.as_ref().map(|said| format!(". {said}"));
                ToolError::caller(format!(
                    "Index '{index}' not found{}",
                    missing.unwrap_or_default()
                ))
            })?;

        // One part of a json field listed in full, in place of the capped listing the entry
        // carries for it.
        let entry = match paths_under {
            Some(under) => {
                let read = state
                    .router
                    .handle_client_op(ClientOp::GetConfig {
                        index: index.clone(),
                        paths_under: Some(under),
                    })
                    .await
                    .map_err(tool_error)?;
                with_listing_under(entry, &read)
            }
            None => entry,
        };

        // Some fields only, with the hints their types and tokenizers need: on a wide index that
        // is a fraction of the whole description, for a caller that knows what it is looking for.
        let entry = match fields {
            Some(names) if !names.is_empty() => {
                select_fields(entry, &names).map_err(ToolError::caller)?
            }
            _ => entry,
        };

        let mut entry = with_answer_shape(
            enrich_index_entry(entry),
            &state.system_store.shapes().of(&index),
        );
        if let Some(missing) = missing {
            entry["_warning"] = JsonValue::from(missing);
        }
        Ok(entry)
    })
}

/// `entry` with what the operator set for the index: the settings a search takes where its call
/// names none, as `answer_defaults`, the `note`, and no hints where they are turned off.
fn with_answer_shape(mut entry: JsonValue, shape: &AnswerShape) -> JsonValue {
    if shape.hints == Some(false) {
        without_hints(&mut entry);
    }
    if let Some(note) = shape.note() {
        entry["note"] = JsonValue::from(note);
    }
    let defaults = AnswerShape {
        note: None,
        hints: shape.hints.filter(|hints| !hints),
        ..shape.clone()
    };
    if defaults != AnswerShape::default() {
        entry["answer_defaults"] = serde_json::to_value(defaults).unwrap_or_default();
    }
    entry
}

/// The MCP index catalogue, filtered to what the caller may see.
///
/// The tool dispatcher refuses a *named* index outside the caller's scope; this is the
/// enumeration half, and it is also what `get_catalog_stats` and `list_resources` are
/// built on, so filtering here covers all three.
pub(super) fn list_indexes(
    state: AppState,
    authz: McpAuthzRef,
) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
    Box::pin(async move {
        let started = std::time::Instant::now();
        let mut listing = catalogue(&state, false).await?;
        retain_visible_indexes(&mut listing, authz.as_ref());

        // One request. Each entry already describes its fields, so the schema read this used to
        // make per index — concurrently, but still one round trip each — is gone.
        //
        // What is kept is narrower than what arrives, deliberately. The listing is where an agent
        // starts, and a full description of every index is most of its context spent before it
        // has chosen one. Types, flags and hints are one `describe_index` away, on the index that
        // turned out to matter.
        let entries: Vec<JsonValue> = listing
            .get("indexes")
            .and_then(|value| value.as_array())
            .map(|indexes| indexes.iter().map(catalogue_entry).collect())
            .unwrap_or_default();

        let total_indexes = entries.len();

        let nodes = listing["nodes"].as_array().map_or(&[][..], Vec::as_slice);
        let total_shards: u64 = nodes
            .iter()
            .filter_map(|node| node["total_shards"].as_u64())
            .sum();

        let mut response = serde_json::json!({
            "indexes": entries,
            "total_indexes": total_indexes,
            "node_id": state.node_id,
            "node_name": state.node_name,
            "total_shards": total_shards,
            "took_ms": started.elapsed().as_millis() as u64,
        });
        if let Some(missing) = missing_nodes(&listing) {
            response["_warning"] = JsonValue::from(missing);
        }
        Ok(response)
    })
}

pub(super) fn validate_query(
    state: AppState,
    index: Option<String>,
    partial_field: Option<String>,
    query: Option<String>,
) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
    Box::pin(async move {
        // The index's schema, named — not the catalogue. This wants field definitions and
        // nothing else, and reaching them through `describe_index` meant gathering statistics for
        // every index in the deployment and discarding all of them to validate one query.
        let index_details = if let Some(index_name) = index.clone() {
            let schema = index_schema(&state, &index_name).await;
            // A schema that could not be read is the one case where the catalogue's answer
            // mattered: an index that is not there must be refused, in the same words
            // `describe_index` refuses it, rather than described as having no fields.
            if schema.is_null()
                && let Some(reason) = absent_index_reason(&state, &index_name).await
            {
                return Err(ToolError::caller(reason));
            }
            // Already the one description shape, fields and all — nothing to stitch.
            Some(schema)
        } else {
            None
        };

        let mut field_infos = index_details
            .as_ref()
            .map(extract_field_info)
            .unwrap_or_default();
        // A json field too wide for one listing is listed again around each path the query
        // names, so a path can still be checked against what the index holds.
        if let (Some(index_name), Some(query_text)) = (index.as_ref(), query.as_ref()) {
            complete_json_listings(&state, index_name, query_text, &mut field_infos).await;
        }

        // Field suggestions from partial input
        let field_suggestions = partial_field
            .as_ref()
            .map(|partial| {
                let partial_lower = partial.to_lowercase();
                field_infos
                    .iter()
                    .filter(|info| {
                        let name_lower = info.name.to_lowercase();
                        name_lower.starts_with(&partial_lower)
                            || name_lower.contains(&partial_lower)
                    })
                    .map(|info| {
                        serde_json::json!({
                            "name": info.name,
                            "type": info.field_type,
                            "sortable": info.sortable,
                            "shadow": info.is_shadow,
                            "searchable": info.searchable,
                            "queryable": info.is_queryable(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        // Query analysis with structural validation. The schema is read for the
        // verdict — resolving field names, scoring corrections — and not echoed back:
        // a field list here is a copy of `describe_index`'s answer, and on a wide
        // index it is most of an agent's context bought for nothing the analysis did
        // not already say.
        let mut query_analysis = query
            .as_ref()
            .map(|query_text| analyze_query(query_text, &field_infos));

        // The parser's own verdict, which is the only thing here that can answer the question the
        // tool is recommended for: a query that balances and still does not parse. It needs an
        // index, because resolving a field name does, so it runs only when one was named — the
        // structural analysis above is what remains when one was not.
        if let (Some(index_name), Some(query_text), Some(analysis)) =
            (index.as_ref(), query.as_ref(), query_analysis.as_mut())
        {
            let parsed = state
                .router
                .handle_client_op(ClientOp::ValidateQuery {
                    index: index_name.clone(),
                    query: query_text.clone(),
                })
                .await
                .map_err(tool_error)?;

            merge_parser_verdict(analysis, &parsed);
        }
        if let (Some(query_text), Some(analysis)) = (query.as_ref(), query_analysis.as_mut())
            && analysis.get("parses").is_none_or(JsonValue::is_null)
            && let Some(warnings) = analysis["warnings"].as_array_mut()
        {
            warnings.extend(left_open(query_text).into_iter().map(JsonValue::from));
        }

        let bare_call = index.is_none() && partial_field.is_none() && query.is_none();
        let mut response = serde_json::json!({
            "index": index,
            "field_suggestions": field_suggestions,
            "query_analysis": query_analysis,
        });
        // The reference is the answer to a bare call, not baggage on every validation —
        // the same text is already resident in `search_index`'s description.
        if bare_call && let Some(obj) = response.as_object_mut() {
            obj.insert("syntax_reference".to_string(), cameodb_syntax_reference());
        }
        // An index named without a query is a schema read arriving at the wrong tool:
        // answer it with the pointer rather than with a copy of the schema.
        if index.is_some()
            && query.is_none()
            && partial_field.is_none()
            && let Some(obj) = response.as_object_mut()
        {
            obj.insert(
                "note".to_string(),
                JsonValue::String(
                    "No query to validate. `describe_index` lists this index's fields, types \
                     and per-type query hints."
                        .to_string(),
                ),
            );
        }
        Ok(response)
    })
}

/// Fold the engine's parse of a query into the structural analysis of it.
///
/// Kept as a merge rather than a replacement because the two see different things. The parser is
/// authoritative on whether the query runs and on what the engine will actually execute; the
/// structural pass is what produces the "did you mean" suggestions, which need the schema's field
/// names and the parser never offers.
///
/// `parses` is the field worth reading first: it is the answer the tool previously could not give
/// at all, and it is `null` rather than `true` when the index has no documents to check against —
/// an unchecked query must not read as a passing one.
fn merge_parser_verdict(analysis: &mut JsonValue, parsed: &JsonValue) {
    let Some(object) = analysis.as_object_mut() else {
        return;
    };

    let syntax_errors = parsed
        .get("syntax_errors")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let parses = match parsed.get("valid") {
        // `valid` folds in discarded clauses, which are reported separately here; what this
        // field claims is narrower and answerable on its own.
        Some(JsonValue::Null) | None => JsonValue::Null,
        Some(_) => JsonValue::Bool(
            syntax_errors
                .as_array()
                .is_none_or(|errors| errors.is_empty()),
        ),
    };

    object.insert("parses".to_string(), parses);
    object.insert("syntax_errors".to_string(), syntax_errors.clone());

    if let Some(normalized) = parsed.get("normalized_query") {
        object.insert("normalized_query".to_string(), normalized.clone());
    }
    if let Some(discarded) = parsed.get("discarded") {
        object.insert("discarded_clauses".to_string(), discarded.clone());
    }
    if let Some(note) = parsed.get("note") {
        object.insert("note".to_string(), note.clone());
    }

    // A syntax error is the finding, not a footnote: it is why the search the agent was about to
    // run would have failed, and the structural warnings above it all passed.
    if let Some(JsonValue::Array(warnings)) = object.get_mut("warnings")
        && let Some(errors) = syntax_errors.as_array()
    {
        for error in errors {
            if let Some(text) = error.as_str() {
                warnings.push(JsonValue::String(format!(
                    "Query does not parse: {text}. The clause it names was dropped, so a search \
                     with this query would answer a different question."
                )));
            }
        }
    }
}

/// Statistics for one index, or totals across the catalogue.
///
/// Both cases live here because the `cameodb://indexes/{index}/stats` resource asks for one index
/// while the tool asks for the catalogue. The tool takes no index argument: naming one would be
/// asking `describe_index`'s question through a tool called `get_catalog_stats`.
pub(super) fn index_stats(
    state: AppState,
    index: Option<String>,
    authz: McpAuthzRef,
) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
    Box::pin(async move {
        if let Some(index_name) = index {
            let details = describe_index(state.clone(), index_name.clone(), None, None).await?;
            let field_names = extract_field_names(&details);

            return Ok(serde_json::json!({
                "scope": "single_index",
                "index": index_name,
                "field_count": field_names.len(),
                "field_names": field_names,
                "stats": details,
            }));
        }

        // Its own listing rather than `list_indexes` above, for one reason: the sizes.
        // `total_size_bytes` is emitted only when the listing is asked for data sizes, which
        // the shared listing does not do — an aggregate built on it can only ever sum a key
        // that is absent. An explicit statistics request is the one place the redb size
        // computation is worth paying for.
        let mut listing = catalogue(&state, true).await?;
        // Already scoped: the aggregate is over the indexes this caller can see, so
        // the totals it reports do not count documents it cannot read.
        retain_visible_indexes(&mut listing, authz.as_ref());

        // Each entry already describes its fields, so the schema read this made per index is
        // gone along with the stitching that combined the two.
        let mut indexes: Vec<JsonValue> = listing
            .get("indexes")
            .and_then(|value| value.as_array())
            .map(|entries| entries.iter().map(enrich_index_entry_owned).collect())
            .unwrap_or_default();

        indexes.sort_by(|left, right| {
            left.get("name")
                .and_then(|v| v.as_str())
                .cmp(&right.get("name").and_then(|v| v.as_str()))
        });

        let mut total_documents = 0u64;
        let mut total_size_bytes = 0u64;
        let mut total_fields = 0usize;

        for item in &indexes {
            total_documents += item
                .get("document_count")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            total_size_bytes += item
                .get("total_size_bytes")
                .and_then(|value| value.as_u64())
                .unwrap_or(0);
            total_fields += item
                .get("field_count")
                .and_then(|value| value.as_u64())
                .unwrap_or(0) as usize;
        }

        let mut response = serde_json::json!({
            "scope": "all_indexes",
            "total_indexes": indexes.len(),
            "total_documents": total_documents,
            "total_size_bytes": total_size_bytes,
            "total_fields": total_fields,
            "indexes": indexes,
        });
        if let Some(missing) = missing_nodes(&listing) {
            response["_warning"] = JsonValue::from(missing);
        }
        Ok(response)
    })
}

/// `entry` with the json field a `paths_under` read lists carrying that listing: its
/// `paths_seen`, `paths_seen_truncated` and `paths_seen_under`, in place of what it had.
fn with_listing_under(mut entry: JsonValue, read: &JsonValue) -> JsonValue {
    const LISTING: [&str; 4] = [
        "paths_seen",
        "paths_seen_truncated",
        "paths_seen_top",
        "paths_seen_under",
    ];
    let Some(listed) = read
        .get("fields")
        .and_then(JsonValue::as_array)
        .and_then(|fields| {
            fields
                .iter()
                .find(|field| field.get("paths_seen_under").is_some())
        })
    else {
        return entry;
    };
    let name = listed.get("name").cloned();
    if let Some(field) = entry
        .get_mut("fields")
        .and_then(JsonValue::as_array_mut)
        .and_then(|fields| {
            fields
                .iter_mut()
                .find(|field| field.get("name") == name.as_ref())
        })
        .and_then(JsonValue::as_object_mut)
    {
        for key in LISTING {
            field.remove(key);
            if let Some(value) = listed.get(key) {
                field.insert(key.to_string(), value.clone());
            }
        }
        // Nothing beneath the path: an empty listing says so, where no key would read as a
        // field with no listing at all.
        field
            .entry("paths_seen")
            .or_insert_with(|| serde_json::json!({}));
    }
    entry
}

/// For each path the query names inside a json field whose listing was cut and does not hold it,
/// the listing under that path, else under its nearest parent that holds anything, merged into
/// the field's `paths_seen` and marked complete there when it was not cut itself. With nothing
/// under any parent, the field's top-level keys stand in, which settles that the path's first key
/// is not among them.
async fn complete_json_listings(
    state: &AppState,
    index: &str,
    query: &str,
    field_infos: &mut [crate::mcp::schema::FieldInfo],
) {
    for name in crate::mcp::diagnostics::fields_named_with_sort(query) {
        let Some(info) = field_infos.iter_mut().find(|info| {
            info.field_type == "json"
                && name
                    .strip_prefix(info.name.as_str())
                    .is_some_and(|rest| rest.starts_with('.'))
        }) else {
            continue;
        };
        let path = name[info.name.len() + 1..].to_string();
        if info.listing_covers(&path)
            || info
                .paths_seen
                .as_ref()
                .is_some_and(|seen| seen.contains(&path))
        {
            continue;
        }
        let mut found = false;
        for prefix in json_path_and_parents(&path) {
            let read = state
                .router
                .handle_client_op(ClientOp::GetConfig {
                    index: index.to_string(),
                    paths_under: Some(format!("{}.{prefix}", info.name)),
                })
                .await;
            let Ok(read) = read else {
                break;
            };
            let Some(listed) =
                read.get("fields")
                    .and_then(JsonValue::as_array)
                    .and_then(|fields| {
                        fields.iter().find(|field| {
                            field.get("name").and_then(JsonValue::as_str)
                                == Some(info.name.as_str())
                        })
                    })
            else {
                continue;
            };
            let Some(paths) = listed.get("paths_seen").and_then(JsonValue::as_object) else {
                continue;
            };
            if paths.is_empty() {
                continue;
            }
            let seen = info.paths_seen.get_or_insert_with(Vec::new);
            for known in paths.keys() {
                if !seen.contains(known) {
                    seen.push(known.clone());
                }
            }
            let cut = listed
                .get("paths_seen_truncated")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            if !cut {
                info.complete_under.push(prefix.to_string());
            }
            found = true;
            break;
        }
        // Nothing under any parent: the path's first key is not one the field holds, if the keys
        // the field holds are all listed.
        if !found
            && let Some(top) = info.paths_top.clone()
            && top.len() < storage::MAX_JSON_PATHS_LISTED
        {
            let seen = info.paths_seen.get_or_insert_with(Vec::new);
            for key in top {
                if !seen.contains(&key) {
                    seen.push(key);
                }
            }
            info.complete_under.push(path);
        }
    }
}

/// A path written as a query writes it, then each of its parents, deepest first: `a.b\.c.d` is
/// `a.b\.c.d`, `a.b\.c`, `a`. A dot escaped inside a key is no boundary.
fn json_path_and_parents(path: &str) -> Vec<&str> {
    let mut cuts: Vec<usize> = Vec::new();
    let mut escaped = false;
    for (at, ch) in path.char_indices() {
        match ch {
            '\\' if !escaped => escaped = true,
            '.' if !escaped => cuts.push(at),
            _ => escaped = false,
        }
        if ch != '\\' {
            escaped = false;
        }
    }
    let mut prefixes = vec![path];
    prefixes.extend(cuts.iter().rev().map(|&at| &path[..at]));
    prefixes
}

#[cfg(test)]
mod tests {
    use super::json_path_and_parents;

    #[test]
    fn a_path_and_its_parents_deepest_first() {
        assert_eq!(
            json_path_and_parents("package.sdist.size"),
            ["package.sdist.size", "package.sdist", "package"]
        );
        assert_eq!(
            json_path_and_parents(r"k8s\.node.name"),
            [r"k8s\.node.name", r"k8s\.node"]
        );
        assert_eq!(json_path_and_parents("deps"), ["deps"]);
    }
}
