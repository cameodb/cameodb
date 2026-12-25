//! The tool catalogue and the dispatcher that runs a call against the backend.

pub mod limits;
pub(crate) mod schema;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value as JsonValue, json};

use crate::{
    authz::{McpAuthzRef, McpCapability, tool_capability},
    backend::{McpBackend, McpIndexSearchRequest, McpSearchBounds, ToolError},
    texts::McpTexts,
    tools::limits::{checked_array_limit, checked_search_window},
    tools::schema::{
        DescribeIndexArgs, GetCatalogStatsArgs, ListIndexesArgs, MAX_QUERIES, ResolvedSearch,
        SearchAcrossIndexesArgs, SearchCall, SearchIndexArgs, ToolLimits, ValidateQueryArgs,
        describe_index_input_schema, get_catalog_stats_input_schema, list_indexes_input_schema,
        search_across_indexes_input_schema, search_index_input_schema, validate_query_input_schema,
    },
};

#[derive(Debug, Deserialize)]
pub(crate) struct ToolCallParams {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) arguments: JsonValue,
}

/// A tool's arguments, as the struct that tool accepts.
///
/// An absent `arguments` and an explicit `null` both mean the call carried none, which for a
/// tool whose parameters are all optional is a call in its own right: `validate_query` with
/// nothing supplied is how an agent asks for the query reference.
fn decode_args<T: DeserializeOwned>(tool: &str, arguments: JsonValue) -> Result<T, ToolError> {
    let arguments = if arguments.is_null() {
        json!({})
    } else {
        arguments
    };
    serde_json::from_value(arguments)
        .map_err(|err| ToolError::caller(format!("Invalid {tool} arguments: {err}")))
}

/// Refuse a window — `offset + limit`, counted against the host's default where `limit` is
/// absent — past what the schema advertises.
///
/// Both numbers come from the same place — the host, through
/// [`McpBackend::max_search_limit`] — so a caller cannot be refused for exceeding a bound the
/// catalogue did not show it. Checked here as well as by the host because the schema is this
/// crate's promise about what a call may carry, and a promise nothing enforces describes
/// nothing. The rule itself lives in [`checked_search_window`], shared with the host's own
/// surfaces, so a caller cannot get a different answer by asking a different way.
fn check_window(
    limit: Option<usize>,
    offset: Option<usize>,
    default_search_limit: usize,
    max_search_limit: usize,
) -> Result<(), ToolError> {
    checked_search_window(limit, offset, default_search_limit, max_search_limit)
        .map(|_| ())
        .map_err(ToolError::caller)
}

/// Refuse an `array` past what the schema advertises, counted against the host's default where
/// the call names none. The same promise [`check_window`] keeps for `limit`, through the rule
/// the host's own surfaces share.
fn check_array<S: McpBackend>(backend: &S, array: Option<usize>) -> Result<(), ToolError> {
    checked_array_limit(
        array,
        backend.default_array_limit(),
        backend.max_array_limit(),
    )
    .map(|_| ())
    .map_err(ToolError::caller)
}

/// Refuse an index list that is empty, too long, or names an index twice.
///
/// Each of the three would otherwise be answered rather than refused, and the answer would
/// read as a result. An empty list returns no hits and no errors, which is indistinguishable
/// from a query that matched nothing; a repeated name is searched once per mention and its
/// documents counted once per mention, so `total_hits` comes back larger than the index.
fn check_index_list(
    indexes: &[McpIndexSearchRequest],
    max_federated_indexes: usize,
) -> Result<(), ToolError> {
    if indexes.is_empty() {
        return Err(ToolError::caller(
            "no index was named; `indexes` needs at least one entry, or an empty result would \
             read as a query that matched nothing",
        ));
    }
    if indexes.len() > max_federated_indexes {
        return Err(ToolError::caller(format!(
            "{} indexes named; at most {max_federated_indexes} may be searched at once, and \
             `list_indexes` describes the whole catalogue in one call",
            indexes.len()
        )));
    }
    for (position, request) in indexes.iter().enumerate() {
        if let Some(earlier) = indexes[..position]
            .iter()
            .find(|seen| seen.index == request.index)
        {
            return Err(ToolError::caller(format!(
                "index '{}' is named twice; each mention is searched and counted separately, so \
                 the totals would exceed what the index holds",
                earlier.index
            )));
        }
    }
    Ok(())
}

pub(crate) async fn call_tool<S>(
    backend: &S,
    params: ToolCallParams,
    authz: &McpAuthzRef,
) -> Result<JsonValue, ToolError>
where
    S: McpBackend,
{
    // Capability before arguments: an unknown tool and a forbidden one both stop here, so a
    // tool that was never classified cannot be reached by naming it.
    let Some(required) = tool_capability(&params.name) else {
        return Err(ToolError::caller(format!(
            "Unsupported MCP tool: {}",
            params.name
        )));
    };
    if !authz.has(required) {
        return Err(ToolError::caller(format!(
            "tool '{}' requires the '{}' capability, which this key does not hold",
            params.name,
            required.as_str()
        )));
    }

    match params.name.as_str() {
        "search_index" => {
            let args: SearchIndexArgs = decode_args("search_index", params.arguments)?;
            let call = args.into_searches().map_err(ToolError::caller)?;
            // Every search is checked before any runs: a list with one refused entry is a
            // call the caller has to correct, and running the rest first would spend the
            // work and still fail it.
            let searches = match &call {
                SearchCall::One(search) => std::slice::from_ref(search.as_ref()),
                SearchCall::Many(searches) => searches.as_slice(),
            };
            for search in searches {
                check_window(
                    search.bounds.limit,
                    search.bounds.offset,
                    backend.default_search_limit(),
                    backend.max_search_limit(),
                )?;
                check_array(backend, search.bounds.array)?;
                check_index(authz, &search.request.index, required)?;
            }
            match call {
                SearchCall::One(search) => {
                    let search = *search;
                    backend
                        .search_index(search.request, search.query, search.bounds)
                        .await
                }
                SearchCall::Many(searches) => Ok(search_many(backend, searches).await),
            }
        }
        "search_across_indexes" => {
            let args: SearchAcrossIndexesArgs =
                decode_args("search_across_indexes", params.arguments)?;
            check_window(
                args.limit,
                args.offset,
                backend.default_search_limit(),
                backend.max_search_limit(),
            )?;
            check_array(backend, args.array)?;
            check_index_list(&args.indexes, backend.max_federated_indexes())?;
            // Refuse the whole call rather than quietly dropping the indexes this key may
            // not read: partial results that look complete are worse than an error.
            for request in &args.indexes {
                check_index(authz, &request.index, required)?;
            }
            backend
                .search_across_indexes(
                    args.indexes,
                    args.query,
                    McpSearchBounds {
                        limit: args.limit,
                        offset: args.offset,
                        array: args.array,
                        matches: args.matches,
                        chars: args.chars,
                        batch: None,
                    },
                )
                .await
        }
        "describe_index" => {
            let args: DescribeIndexArgs = decode_args("describe_index", params.arguments)?;
            check_index(authz, &args.index, required)?;
            backend
                .describe_index(args.index, args.paths_under, args.fields)
                .await
        }
        "list_indexes" => {
            let ListIndexesArgs {} = decode_args("list_indexes", params.arguments)?;
            backend.list_indexes(authz.clone()).await
        }
        "validate_query" => {
            let args: ValidateQueryArgs = decode_args("validate_query", params.arguments)?;
            // Validation reports an index's field names, so it is a read of that index.
            if let Some(index) = &args.index {
                check_index(authz, index, required)?;
            }
            backend
                .validate_query(args.index, args.partial_field, args.query)
                .await
        }
        "get_catalog_stats" => {
            let GetCatalogStatsArgs {} = decode_args("get_catalog_stats", params.arguments)?;
            // Aggregates across the catalogue, which the backend filters to the caller's scope.
            backend.get_catalog_stats(authz.clone()).await
        }
        // Unreachable: `tool_capability` above rejects anything not in this match.
        other => Err(ToolError::caller(format!("Unsupported MCP tool: {other}"))),
    }
}

/// The searches of one `search_index` call, run concurrently and answered as `results` in the
/// order they were given.
///
/// Each answer is what the search alone would have returned, with its `query` first so an
/// answer names the search it belongs to. A search that fails has `{query, error}` in its place
/// rather than failing the call: the others ran, and their answers are what the caller asked
/// for. An error on the host is masked as it is for a whole call.
async fn search_many<S: McpBackend>(backend: &S, searches: Vec<ResolvedSearch>) -> JsonValue {
    let mut answers = futures::future::join_all(searches.into_iter().map(|search| async move {
        let query = search.query.clone();
        let answer = backend
            .search_index(search.request, search.query, search.bounds)
            .await;
        let mut entry = serde_json::Map::new();
        entry.insert("query".to_string(), JsonValue::String(query));
        match answer {
            Ok(JsonValue::Object(fields)) => {
                for (key, value) in fields {
                    entry.entry(key).or_insert(value);
                }
            }
            Ok(other) => {
                entry.insert("result".to_string(), other);
            }
            Err(error) => {
                if let ToolError::Internal(detail) = &error {
                    tracing::warn!(error = %detail, "a search in a batched search_index call failed");
                }
                entry.insert(
                    "error".to_string(),
                    JsonValue::String(error.into_response_text()),
                );
            }
        }
        JsonValue::Object(entry)
    }))
    .await;
    say_each_note_once(&mut answers);
    serde_json::json!({ "results": answers })
}

/// Keep an index's `note` on the first answer that carries it: the searches of one call are read
/// together, and most are of one index.
fn say_each_note_once(answers: &mut [JsonValue]) {
    let mut said: Vec<JsonValue> = Vec::new();
    for answer in answers {
        let Some(answer) = answer.as_object_mut() else {
            continue;
        };
        match answer.get("note") {
            Some(note) if said.contains(note) => {
                answer.shift_remove("note");
            }
            Some(note) => said.push(note.clone()),
            None => {}
        }
    }
}

/// The tools this caller could actually call.
///
/// Advertising a tool that [`call_tool`] will refuse invites an agent to plan around it and
/// then fail mid-task. A tool with no row in the capability table is not advertised either —
/// the deny default applies to the catalogue as much as to the call.
pub(crate) fn visible_tools(
    authz: &McpAuthzRef,
    limits: ToolLimits,
    texts: &McpTexts,
) -> Vec<JsonValue> {
    mcp_tools(limits, texts)
        .into_iter()
        .filter(|tool| {
            tool.get("name")
                .and_then(|name| name.as_str())
                .and_then(tool_capability)
                .is_some_and(|capability| authz.has(capability))
        })
        .collect()
}

/// Which index or indexes a call is about, read from its raw arguments.
///
/// One reader for every tool rather than a match over the per-tool argument structs, because
/// the field name is a convention the tool schemas already keep: `index` for the tools that
/// name one, `indexes` for the federated search that names several. A tool added later is
/// described by this without anyone remembering to edit it — and if it followed neither
/// convention the answer is `None`, which is the honest result rather than a wrong one.
///
/// A search in `queries` may name an index of its own, and the call's is only for those that do
/// not. Each index searched is named once.
pub(crate) fn tool_subject(arguments: &JsonValue) -> Option<String> {
    fn own(entry: &JsonValue) -> Option<&str> {
        entry.get("index").and_then(JsonValue::as_str)
    }
    let call = own(arguments);
    let named: Vec<Option<&str>> = match (searches_of(arguments), arguments.get("indexes")) {
        (Some(JsonValue::Array(entries)), _) if !entries.is_empty() => entries
            .iter()
            // Past the bound the call is refused, and the record of it stays a line.
            .take(MAX_QUERIES)
            .map(|entry| own(entry).or(call))
            .collect(),
        (Some(entry @ JsonValue::Object(_)), _) => vec![own(entry).or(call)],
        (_, Some(JsonValue::Array(entries))) if call.is_none() => entries
            .iter()
            // `search_across_indexes` accepts both a bare name and an object naming one.
            .map(|entry| entry.as_str().or_else(|| own(entry)))
            .collect(),
        _ => vec![call],
    };
    let mut names: Vec<&str> = Vec::new();
    for name in named.into_iter().flatten() {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    (!names.is_empty()).then(|| names.join(","))
}

/// The query text of a call, as sent: a string as it is, several searches as their JSON.
pub(crate) fn tool_query(arguments: &JsonValue) -> Option<String> {
    searches_of(arguments).map(|given| match given {
        JsonValue::String(query) => query.clone(),
        several => several.to_string(),
    })
}

/// What a call asks to search: `query` and `queries` are one argument written two ways, and either
/// takes a query string, an entry object or a list of them. A `null` is not given, as decoding
/// reads it.
fn searches_of(arguments: &JsonValue) -> Option<&JsonValue> {
    ["queries", "query"]
        .iter()
        .filter_map(|name| arguments.get(*name))
        .find(|given| !given.is_null())
}

/// How much work this call is asking for, read from its raw arguments.
///
/// The rate limiter charges one unit per call, which prices a federated search over twenty
/// indexes the same as a single lookup — so a per-key budget counts calls rather than work,
/// and one authorized call buys as many searches as the caller cares to name.
///
/// Read from the raw arguments for the same reason [`tool_subject`] is: this is asked before
/// the arguments are decoded, so that a refusal costs a hash lookup rather than a search, and
/// so that a rate-limited caller learns nothing from the shape of the refusal about which
/// tools it would otherwise be allowed.
///
/// Capped at the host's federated bound, because a longer list is refused when it is decoded:
/// charging for fan-out that cannot happen would let a malformed call empty a caller's budget.
///
/// A `search_index` call carrying a list of `queries` is that many searches, charged the same
/// way and capped at [`MAX_QUERIES`] for the same reason.
pub(crate) fn tool_cost(arguments: &JsonValue, max_federated_indexes: usize) -> u32 {
    if let Some(entries) = arguments.get("indexes").and_then(JsonValue::as_array) {
        return entries.len().clamp(1, max_federated_indexes) as u32;
    }
    match searches_of(arguments).and_then(JsonValue::as_array) {
        Some(entries) => entries.len().clamp(1, MAX_QUERIES) as u32,
        None => 1,
    }
}

/// Refuse a tool call that names an index the caller may not reach, or may not use this way.
///
/// Two questions, deliberately asked in one place. Scope — may this key touch the index at all
/// — and authority *on* that index, which a host may reduce below the key's general role. The
/// capability check at dispatch cannot answer the second: it runs before any argument is
/// decoded, so it does not yet know which index is in play.
///
/// Every tool that names an index passes through here, which is what makes that guarantee
/// checkable rather than a convention each new tool has to remember.
fn check_index(authz: &McpAuthzRef, index: &str, required: McpCapability) -> Result<(), ToolError> {
    if !authz.allows_index(index) {
        return Err(ToolError::caller(format!(
            "this key is not permitted on index '{index}'"
        )));
    }
    if !authz.has_on(required, index) {
        return Err(ToolError::caller(format!(
            "this key does not hold the '{}' capability on index '{index}'",
            required.as_str()
        )));
    }
    Ok(())
}

/// What `search_index` does, plus the query reference: `{{syntax}}`, filled in from
/// [`crate::syntax`].
///
/// Filled in rather than written out so this cannot drift from the reference `validate_query`
/// returns or from the per-field hints on a schema. Kept to the shortest form that is still
/// actionable, because a tool description sits in the caller's context for the whole session.
const SEARCH_INDEX_DESCRIPTION: &str = "Full-text search over one CameoDB index.\n\n\
     `total_hits` counts every match. With `fields`, the hits come as a table: `columns` names \
     the fields in the order given, then any metadata a hit carries, and `rows` holds one array \
     per hit in that order, `null` where a hit lacks one. Without `fields`, `hits` holds whole \
     documents. Hits are in rank order; `_score` comes back only when named in `fields`, to \
     three significant digits. Each array in a hit keeps at most `array` elements; a hit that \
     lost elements names them in `_truncated_arrays` with their original lengths, and a cut \
     array leads with the elements the query matched, their stored positions in \
     `_matched_elements`. `chars` keeps the head of each long string, and a hit that lost \
     characters names them in `_truncated_strings`. An index may have a `fields`, `limit` or \
     `chars` of its own for a call that names none: `defaults_applied` then says which were \
     used, and yours replaces it — `fields: [\"*\"]` for whole documents. `note` is the \
     operator's word on the index. A query the engine cannot fully interpret \
     fails rather than returning partial results, and the error names the clause it could not \
     use.\n\n\
     Several searches go in one call as `queries`, answered as `results`.\n\n\
     Call `describe_index` for an index's fields and their types before constructing a query \
     against unfamiliar data.\n\n{{syntax}}";

/// What `search_across_indexes` adds over `search_index`. The syntax is identical, so it is not repeated.
fn search_across_indexes_description() -> String {
    "Full-text search over several CameoDB indexes at once, executed concurrently and merged.\n\n\
     Each hit carries `_index_source` naming the index it came from — the first column when \
     every index is given `fields`, and the answer is then one table across them. Per-index `fields` and \
     `sort` parameters override the equivalent inline modifiers, as they do on `search_index`. \
     One query string is applied to every index, so a field that exists in only some of them \
     will not match in the rest. `defaults_applied` and `notes` are by index, `*` being all \
     of them.\n\n     Query syntax is the same as `search_index`; see that tool's description, or the \
     `cameodb://syntax` resource for the full reference."
        .to_string()
}

/// The descriptions that are prose rather than rendered from the syntax tables.
///
/// Constants so that the catalogue below reads as a list of tools rather than as a wall
/// of text with six tools hidden in it.
const DESCRIBE_INDEX_DESCRIPTION: &str = "Describe one CameoDB index: its schema, its statistics, and how to query it. Its document count is the count in the search index as of its last commit, so a document deleted since then is still counted. Returns a 'fields' array giving each field's type, tokenizer, 'description' where one was written, and what a query can do with it: 'searchable', 'sortable' (exact order), 'returned' (whether hits carry it), 'default_search' and 'shadow', each written only where it differs from 'field_defaults', with a 'ghost' object on a ghost field; 'query_hints', whose 'types' names the operators (phrases, ranges, IN set, boost, slop) each type present supports and whose 'caveats' says once per operator what changes its result; and a 'tokenizer_hints' array saying how each tokenizer matches a value — a string field's 'raw' matches the whole value, case included. A ghost field is a search column filled from another field, the 'source' its 'ghost' object names, for every document or those its 'when' condition selects, and transformed first by its 'fn' where it names one (`extension` of a path, `host` of a URL): query it like any text field, with the value the function makes, but no hit carries it, so project, sort and pivot on the source. Call this before constructing a query against unfamiliar data; `fields` describes only the ones named. Where an operator set them, 'answer_defaults' gives the `fields`, `limit` and `chars` a search here uses when its call names none, and 'note' what to know of the index; `hints: false` there means the hints are left out, and `validate_query` has the syntax.\n\nORCHESTRATION TIP: Review the returned fields to identify potential pivot fields (like foreign keys, user IDs, or hashes) before running your search.";

const LIST_INDEXES_DESCRIPTION: &str = "List every CameoDB index this key can see. Each entry carries the index name, its 'description' where an operator wrote one, its document count, and its 'field_names' — enough to choose which index holds the answer. A document count is as of the index's last commit, so it can be ahead of what a search can retrieve. Field types, the 'searchable'/'sortable'/'returned'/'shadow' flags and the query and tokenizer hints come from `describe_index` on the one you pick. Use this as the first discovery step: a new index appears here with no configuration.";

const VALIDATE_QUERY_DESCRIPTION: &str = "Validate a CameoDB search query before running it. With both an index and a query, the query is parsed by the same parser a search uses, so the answer is what that search would actually do: whether it parses, where it fails if not, the rewritten form the engine will run, and which clauses match nothing. Fields the query names are checked against the index: each recognised one gets the operators its type supports, and an unknown one gets up to ten similar field names with their types. The index's full field list is not repeated here — that is `describe_index`.\n\nREADING THE RESULT: `query_analysis.parses` is false when the query is malformed — `syntax_errors` then says where. It is null when the index has no documents yet, meaning the query could not be checked rather than that it passed. `query_analysis.discarded_clauses` lists clauses that parse but can never match, which is how a search silently answers a narrower question than it was asked. `normalized_query` is what the engine actually runs after rewriting. `field_hints` names each referenced field's hint, and `hints` carries each hint's text once. `suggestions` holds the corrections for unknown fields.\n\nUSAGE:\n1. Call with no arguments for the complete query syntax reference and operator-by-field-type compatibility matrix — the `cameodb://syntax` resource, for a client that does not read resources.\n2. Supply BOTH index and query for the real parse. A query alone gets only a structural check, which passes things like `title:` and `title:[2020 TO` that do not parse.\n3. Supply an index and a partial_field for autocomplete matches on field names.\n\nORCHESTRATION TIP: Use this tool when `search_index` returns a syntax error, before attempting to guess the correct format. An unknown-field error from `search_index` already carries its corrections.";

const CATALOG_STATS_DESCRIPTION: &str = "Totals across every CameoDB index this key can see: how many indexes, documents, fields, and bytes. Document totals are counts as of each index's last commit. For one index, call `describe_index`, which reports its statistics alongside its schema.";

/// One entry in the catalogue: a read, described, with its schemas.
///
/// The display name is given once and lands twice. A client on the revision that added
/// `annotations.title` looks there; the top-level `title` came later, and a client on that looks
/// there. Writing the string in one place is what keeps the two from drifting into different
/// names for the same tool.
///
/// The hints are the same for every tool here because every tool here is a read. `readOnlyHint`
/// says so, and `openWorldHint: false` says the domain is closed: these tools reach nothing but
/// the indexes of the node's cluster. That the documents inside them arrive from elsewhere does not open
/// the world the tool interacts with, any more than it does for a memory tool — the spec's own
/// example of a closed one.
///
/// `destructiveHint` and `idempotentHint` are deliberately absent. The spec scopes both to tools
/// whose `readOnlyHint` is false, so on a read they are bytes in every catalogue listing that no
/// client should act on. The test below requires them the moment a tool stops being a read.
///
/// `outputSchema` is absent for a different reason: advertising one obliges the server to return
/// structured results conforming to it, and this server returns results as a text block only —
/// see [`crate::rpc`] for why. A schema advertised without the structured results it describes is
/// a promise to a client that validates it that cannot be kept, so the honest catalogue omits it.
fn read_only_tool(
    name: &str,
    title: &str,
    description: JsonValue,
    input_schema: JsonValue,
) -> JsonValue {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": input_schema,
        "annotations": {
            "title": title,
            "readOnlyHint": true,
            "openWorldHint": false
        }
    })
}

/// The catalogue as this host sends it: its bounds, and its texts filled in.
pub(crate) fn mcp_tools(limits: ToolLimits, texts: &McpTexts) -> Vec<JsonValue> {
    let mut tools = tool_templates(limits);
    for tool in &mut tools {
        texts.render_tool(tool, limits);
    }
    tools
}

/// The catalogue with each description a template, as [`crate::texts`] names and fills them.
pub(crate) fn tool_templates(limits: ToolLimits) -> Vec<JsonValue> {
    vec![
        read_only_tool(
            "search_index",
            "Search Index",
            SEARCH_INDEX_DESCRIPTION.into(),
            search_index_input_schema(limits),
        ),
        read_only_tool(
            "search_across_indexes",
            "Federated Search",
            search_across_indexes_description().into(),
            search_across_indexes_input_schema(limits),
        ),
        read_only_tool(
            "describe_index",
            "Describe Index",
            DESCRIBE_INDEX_DESCRIPTION.into(),
            describe_index_input_schema(),
        ),
        read_only_tool(
            "list_indexes",
            "List Indexes",
            LIST_INDEXES_DESCRIPTION.into(),
            list_indexes_input_schema(),
        ),
        read_only_tool(
            "validate_query",
            "Validate Query",
            VALIDATE_QUERY_DESCRIPTION.into(),
            validate_query_input_schema(),
        ),
        read_only_tool(
            "get_catalog_stats",
            "Catalog Statistics",
            CATALOG_STATS_DESCRIPTION.into(),
            get_catalog_stats_input_schema(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::authz::{
        McpAuthz, McpCapability,
        testing::{NoCapabilities, Scoped},
    };
    use crate::backend::INTERNAL_ERROR_TEXT;
    use crate::backend::testing::{StubBackend, StubFailure};
    use crate::tools::schema::{DEFAULT_MAX_FEDERATED_INDEXES, DEFAULT_MAX_SEARCH_LIMIT};

    fn advertised_tool_names() -> Vec<String> {
        mcp_tools(ToolLimits::default(), &McpTexts::default())
            .iter()
            .filter_map(|tool| tool.get("name").and_then(|name| name.as_str()))
            .map(str::to_string)
            .collect()
    }

    /// The audit record of a call names every index it searches, once, and carries every query: a
    /// batch may name an index per entry, and was recorded under the call's own with no query.
    #[test]
    fn a_batch_is_named_by_every_index_and_query_in_it() {
        let subject = |arguments| tool_subject(&arguments);
        let named = |names: &str| Some(names.to_string());
        assert_eq!(subject(json!({"index": "a", "query": "x"})), named("a"));
        for given in ["queries", "query"] {
            let entries = json!(["x", {"index": "b", "query": "y"}, {"index": "b", "query": "z"}]);
            assert_eq!(subject(json!({"index": "a", given: entries})), named("a,b"));
        }
        // The call's index is only for the entries that name none.
        let entries = json!([{"index": "b", "query": "y"}, {"index": "c", "query": "z"}]);
        assert_eq!(
            subject(json!({"index": "a", "queries": entries})),
            named("b,c")
        );
        let one = json!({"index": "b", "query": "y"});
        assert_eq!(subject(json!({"index": "a", "query": one})), named("b"));
        let across = json!({"indexes": ["a", {"index": "b"}], "query": "x"});
        assert_eq!(subject(across), named("a,b"));
        assert_eq!(subject(json!({"index": "a", "queries": []})), named("a"));
        assert_eq!(subject(json!({"query": "x"})), None);

        let text = |arguments| tool_query(&arguments);
        assert_eq!(text(json!({"query": "title:x"})), named("title:x"));
        let batch = json!({"index": "a", "queries": ["x", {"index": "b", "query": "y"}]});
        assert_eq!(text(batch), named(r#"["x",{"index":"b","query":"y"}]"#));
        assert_eq!(text(json!({"index": "a"})), None);

        // A `null` is not given, and does not hide a batch from what the call is charged.
        let hidden = json!({"index": "a", "queries": null, "query": ["x", "y"]});
        assert_eq!(tool_cost(&hidden, 20), 2);
    }

    #[test]
    fn every_advertised_tool_has_a_capability() {
        // The guarantee the table cannot make for itself. A tool added to `mcp_tools`
        // without a row fails here rather than becoming uncallable at runtime — and, more
        // importantly, a *write* tool added later cannot quietly inherit `Read`.
        let unclassified: Vec<String> = advertised_tool_names()
            .into_iter()
            .filter(|name| tool_capability(name).is_none())
            .collect();
        assert!(
            unclassified.is_empty(),
            "advertised but unclassified tools: {unclassified:?}"
        );
    }

    #[test]
    fn the_current_tools_are_all_reads() {
        for name in advertised_tool_names() {
            assert_eq!(
                tool_capability(&name),
                Some(McpCapability::Read),
                "{name} is not a read; it needs its own row and a look at what else changed"
            );
        }
    }

    /// Every tool carries its display name in both places a client looks for one.
    ///
    /// `annotations.title` is where the revision that introduced it put the name; the top-level
    /// `title` came later. A client on either finds a name, and neither finds a different one.
    #[test]
    fn a_tool_names_itself_the_same_way_twice() {
        for tool in mcp_tools(ToolLimits::default(), &McpTexts::default()) {
            let name = tool["name"].as_str().unwrap_or("?");
            let title = tool["title"].as_str().unwrap_or_default();
            assert!(!title.is_empty(), "{name} has no display name");
            assert_eq!(
                tool["annotations"]["title"].as_str(),
                Some(title),
                "{name} gives two different display names"
            );
        }
    }

    /// A description carries no run of spaces the source indentation put there.
    ///
    /// A `\` at the end of a line in a Rust string swallows the newline *and* the indentation
    /// that follows; a `\n` written into the string does not — it keeps every space after it, and
    /// two descriptions shipped nine and five of them after each paragraph break. Harmless to
    /// read and not harmless to send: a tool description sits in the caller's context for the
    /// whole session, and this is the one class of defect in it that no reviewer notices, because
    /// the source looks exactly right.
    ///
    /// The syntax reference is a padded two-column table, so runs of spaces are how it lines up.
    /// The check is therefore on prose: a run of two or more spaces that is not part of a line
    /// the table indents.
    #[test]
    fn no_description_leaks_the_indentation_of_its_source() {
        for tool in mcp_tools(ToolLimits::default(), &McpTexts::default()) {
            let name = tool["name"].as_str().unwrap_or("?").to_string();
            let description = tool["description"].as_str().unwrap_or_default();

            for (number, line) in description.lines().enumerate() {
                // The rendered reference indents its rows by two spaces and pads its first
                // column; those lines are the table, and their runs are deliberate.
                if line.starts_with("  ") {
                    continue;
                }
                assert!(
                    !line.contains("  "),
                    "{name}'s description has a run of spaces from its source indentation on \
                     line {}: {line:?}",
                    number + 1
                );
            }
        }
    }

    /// The hints a read does not need are absent, and become required if a tool stops being one.
    /// The hints a read does not need are absent, and become required if a tool stops being one.
    ///
    /// The spec scopes `destructiveHint` and `idempotentHint` to tools whose `readOnlyHint` is
    /// false, so on a read they are bytes in every catalogue listing that no client should act
    /// on. Emitting them anyway would also be the easy way to get them wrong later: a write tool
    /// inheriting `destructiveHint: false` from a template is worse than one that has to state
    /// it. This is the other half of the deny default in the capability table.
    #[test]
    fn a_tool_that_is_not_a_read_must_say_what_it_does() {
        for tool in mcp_tools(ToolLimits::default(), &McpTexts::default()) {
            let name = tool["name"].as_str().unwrap_or("?");
            let annotations = &tool["annotations"];
            // The domain is the cluster's own indexes, whatever is ingested into them.
            assert_eq!(
                annotations["openWorldHint"],
                json!(false),
                "{name} claims an open world; these tools reach nothing but the indexes here"
            );

            if annotations["readOnlyHint"] == json!(true) {
                for hint in ["destructiveHint", "idempotentHint"] {
                    assert!(
                        annotations.get(hint).is_none(),
                        "{name} is a read and carries '{hint}', which the spec reads only on \
                         tools that are not"
                    );
                }
                continue;
            }

            for hint in ["destructiveHint", "idempotentHint"] {
                assert!(
                    annotations
                        .get(hint)
                        .is_some_and(|value| value.is_boolean()),
                    "{name} is not a read, so it has to state '{hint}' rather than leave a \
                     client to assume the default"
                );
            }
        }
    }

    #[test]
    fn a_named_index_outside_the_scope_is_refused() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        assert!(check_index(&authz, "docs", McpCapability::Read).is_ok());
        let err = check_index(&authz, "payroll", McpCapability::Read).unwrap_err();
        assert!(err.detail().contains("payroll"), "{err}");
    }

    /// A caller inside the scope can still be refused *on that index*.
    ///
    /// The capability check at dispatch runs before any argument is decoded, so it cannot know
    /// which index is in play and answers about the key in general. A host that reduces a key's
    /// authority on one index is invisible to it — which is the whole failure this test exists
    /// to rule out, since a tool asking `has` and `allows_index` separately would let the call
    /// through.
    #[test]
    fn a_capability_withheld_on_one_index_is_refused_there() {
        /// Reachable everywhere and writable everywhere *except* `audit`.
        struct SubtractedOnAudit;
        impl McpAuthz for SubtractedOnAudit {
            fn key_id(&self) -> Option<String> {
                Some("k".to_string())
            }
            fn allows_index(&self, _index: &str) -> bool {
                true
            }
            fn has(&self, _capability: McpCapability) -> bool {
                true
            }
            fn has_on(&self, capability: McpCapability, index: &str) -> bool {
                !(index == "audit" && capability == McpCapability::Write)
            }
        }

        let authz: McpAuthzRef = Arc::new(SubtractedOnAudit);
        assert!(
            check_index(&authz, "audit", McpCapability::Read).is_ok(),
            "the subtraction takes write, not read"
        );
        assert!(
            check_index(&authz, "docs", McpCapability::Write).is_ok(),
            "the subtraction is scoped to one index, not to the key"
        );

        let err = check_index(&authz, "audit", McpCapability::Write).unwrap_err();
        assert!(err.detail().contains("audit"), "{err}");
        assert!(
            err.detail().contains("write"),
            "the refusal has to name the capability that was withheld: {err}"
        );
    }

    /// A tool whose parameters are all optional is callable with none of them.
    ///
    /// `validate_query`'s own description tells an agent to do exactly this for the syntax
    /// reference, and a client that omits `arguments` sends no key at all rather than an empty
    /// object — so both spellings of "nothing" have to arrive as a call.
    #[tokio::test]
    async fn a_tool_that_needs_no_arguments_is_callable_without_them() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        for tool in ["list_indexes", "validate_query", "get_catalog_stats"] {
            for arguments in [JsonValue::Null, json!({})] {
                let params = ToolCallParams {
                    name: tool.to_string(),
                    arguments: arguments.clone(),
                };
                let outcome = call_tool(&StubBackend::default(), params, &authz).await;
                assert!(outcome.is_ok(), "{tool} with {arguments}: {outcome:?}");
            }
        }
    }

    /// An argument the tool does not know is an error, not a silence.
    ///
    /// Every argument these tools take changes what comes back, so ignoring one that was
    /// misspelled answers a different question than the one asked — and answers it without
    /// saying so.
    #[tokio::test]
    async fn an_argument_the_tool_does_not_take_is_refused_by_name() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        for (tool, arguments) in [
            (
                "search_index",
                json!({"index": "docs", "query": "a", "limt": 5}),
            ),
            (
                "search_across_indexes",
                json!({"indexes": [{"index": "docs", "feilds": ["title"]}], "query": "a"}),
            ),
            ("describe_index", json!({"index": "docs", "verbose": true})),
            ("list_indexes", json!({"index": "docs"})),
            ("validate_query", json!({"quer": "a"})),
            ("get_catalog_stats", json!({"indexes": ["docs"]})),
        ] {
            let params = ToolCallParams {
                name: tool.to_string(),
                arguments,
            };
            let err = call_tool(&StubBackend::default(), params, &authz)
                .await
                .expect_err("{tool} accepted an argument it does not take");
            assert!(
                err.detail().contains("unknown field"),
                "{tool} did not name the field it refused: {err}"
            );
        }
    }

    /// A limit past the advertised maximum is refused, by whichever door it arrives at.
    #[tokio::test]
    async fn a_limit_above_the_maximum_is_refused() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        let over = DEFAULT_MAX_SEARCH_LIMIT + 1;
        for (tool, arguments) in [
            (
                "search_index",
                json!({"index": "docs", "query": "a", "limit": over}),
            ),
            (
                "search_across_indexes",
                json!({"indexes": [{"index": "docs"}], "query": "a", "limit": over}),
            ),
        ] {
            let params = ToolCallParams {
                name: tool.to_string(),
                arguments,
            };
            let err = call_tool(&StubBackend::default(), params, &authz)
                .await
                .expect_err("an over-large limit was accepted");
            assert!(
                err.detail().contains(&DEFAULT_MAX_SEARCH_LIMIT.to_string()),
                "{tool}: the refusal does not say what the maximum is: {err}"
            );
        }

        // And the largest permitted value is permitted, so the bound is not off by one.
        let params = ToolCallParams {
            name: "search_index".to_string(),
            arguments: json!({"index": "docs", "query": "a", "limit": DEFAULT_MAX_SEARCH_LIMIT}),
        };
        assert!(
            call_tool(&StubBackend::default(), params, &authz)
                .await
                .is_ok()
        );
    }

    /// The array bound is advertised and enforced as one number, on both search tools, the
    /// way the hit ceiling is.
    #[tokio::test]
    async fn an_array_past_the_hosts_maximum_is_refused_on_both_search_tools() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        let backend = StubBackend::array_capped(50);

        for tool in visible_tools(&authz, ToolLimits::of(&backend), &McpTexts::default()) {
            let name = tool["name"].as_str().unwrap_or("?");
            if !name.starts_with("search") {
                continue;
            }
            assert_eq!(
                tool["inputSchema"]["properties"]["array"]["maximum"],
                json!(50),
                "{name} advertises an array bound the host did not set"
            );
        }

        for (tool, over, at) in [
            (
                "search_index",
                json!({"index": "docs", "query": "a", "array": 51}),
                json!({"index": "docs", "query": "a", "array": 50}),
            ),
            (
                "search_across_indexes",
                json!({"indexes": ["docs"], "query": "a", "array": 51}),
                json!({"indexes": ["docs"], "query": "a", "array": 50}),
            ),
        ] {
            let params = ToolCallParams {
                name: tool.to_string(),
                arguments: over,
            };
            let err = call_tool(&backend, params, &authz)
                .await
                .expect_err("an array past the maximum was accepted");
            assert!(
                err.detail().contains("51") && err.detail().contains("50"),
                "{tool}: the refusal does not name both numbers: {err}"
            );

            let params = ToolCallParams {
                name: tool.to_string(),
                arguments: at,
            };
            assert!(
                call_tool(&backend, params, &authz).await.is_ok(),
                "{tool}: the maximum itself was refused"
            );
        }
    }

    /// A list of `queries` is answered as `results`, one per search in order with its query
    /// first; a failing search leaves an `error` in its place, masked when it is the host's.
    /// Every entry is checked before any runs, so one refused entry refuses the call.
    #[tokio::test]
    async fn queries_are_answered_as_results_in_order() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        let search = |arguments: JsonValue| ToolCallParams {
            name: "search_index".to_string(),
            arguments,
        };
        let answer = call_tool(
            &StubBackend::default(),
            search(json!({"index": "docs", "queries": ["a", {"query": "b"}]})),
            &authz,
        )
        .await
        .expect("answered");
        assert_eq!(answer, json!({"results": [{"query": "a"}, {"query": "b"}]}));

        for (failure, shown) in [
            (StubFailure::Caller("bad clause"), "bad clause"),
            (StubFailure::Internal("shard 3 down"), INTERNAL_ERROR_TEXT),
        ] {
            let answer = call_tool(
                &StubBackend::failing(failure),
                search(json!({"index": "docs", "queries": ["a"]})),
                &authz,
            )
            .await
            .expect("a failing search does not fail the call");
            assert_eq!(answer, json!({"results": [{"query": "a", "error": shown}]}));
        }

        // An entry naming an index this key may not read refuses the whole call.
        let err = call_tool(
            &StubBackend::default(),
            search(json!({"index": "docs", "queries": ["a", {"query": "b", "index": "secret"}]})),
            &authz,
        )
        .await
        .expect_err("an entry outside the key's scope was searched");
        assert!(err.detail().contains("secret"), "{err}");

        assert_eq!(
            tool_cost(&json!({"index": "docs", "queries": ["a", "b", "c"]}), 20),
            3
        );
        assert_eq!(tool_cost(&json!({"index": "docs", "query": "a"}), 20), 1);
    }

    /// A host that lowers the ceiling lowers both halves of it.
    ///
    /// The number a client reads in `tools/list` and the number a call is measured against come
    /// from the same place, so a caller cannot be refused for exceeding a bound the catalogue
    /// did not show it — which is the whole reason the host supplies it rather than this crate
    /// holding a constant.
    #[tokio::test]
    async fn a_host_that_lowers_the_ceiling_lowers_what_is_advertised_too() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        let backend = StubBackend::capped(25);

        for tool in visible_tools(&authz, ToolLimits::of(&backend), &McpTexts::default()) {
            let name = tool["name"].as_str().unwrap_or("?");
            if !name.starts_with("search") {
                continue;
            }
            assert_eq!(
                tool["inputSchema"]["properties"]["limit"]["maximum"],
                json!(25),
                "{name} advertises a ceiling the host did not set"
            );
        }

        let params = ToolCallParams {
            name: "search_index".to_string(),
            arguments: json!({"index": "docs", "query": "a", "limit": 26}),
        };
        let err = call_tool(&backend, params, &authz)
            .await
            .expect_err("the host's lowered ceiling was not enforced");
        assert!(
            err.detail().contains("25"),
            "the refusal quotes another number: {err}"
        );

        // And the default is not silently in force underneath it.
        let params = ToolCallParams {
            name: "search_index".to_string(),
            arguments: json!({"index": "docs", "query": "a", "limit": DEFAULT_MAX_SEARCH_LIMIT}),
        };
        assert!(
            call_tool(&backend, params, &authz).await.is_err(),
            "the crate default was applied instead of the host's ceiling"
        );
    }

    /// An index list that cannot be answered coherently is refused rather than answered.
    ///
    /// Each of these was previously a result: nothing for an empty list, and doubled totals for
    /// a repeated name — both of which read as facts about the data.
    #[tokio::test]
    async fn an_index_list_that_makes_no_sense_is_refused() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        let too_many: Vec<JsonValue> = (0..=DEFAULT_MAX_FEDERATED_INDEXES)
            .map(|n| json!({"index": format!("docs{n}")}))
            .collect();

        for (case, indexes, expected) in [
            ("empty", json!([]), "at least one"),
            (
                "duplicate",
                json!([{"index": "docs"}, {"index": "docs"}]),
                "twice",
            ),
            (
                "too many",
                JsonValue::Array(too_many),
                &*DEFAULT_MAX_FEDERATED_INDEXES.to_string(),
            ),
        ] {
            let params = ToolCallParams {
                name: "search_across_indexes".to_string(),
                arguments: json!({"indexes": indexes, "query": "a"}),
            };
            match call_tool(&StubBackend::default(), params, &authz).await {
                Ok(result) => panic!("{case} was accepted, returning {result}"),
                Err(err) => assert!(
                    err.detail().contains(expected),
                    "{case}: the refusal does not say why: {err}"
                ),
            }
        }
    }

    /// An entry may be the name on its own, and a misspelling inside the object form is still
    /// refused by name.
    ///
    /// The bare form is what most entries want — a federated search usually names indexes and
    /// nothing else. What it must not cost is the object form's error quality: "data did not
    /// match any variant" tells a caller nothing it can correct.
    #[tokio::test]
    async fn an_index_entry_may_be_a_bare_name() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));

        let params = ToolCallParams {
            name: "search_across_indexes".to_string(),
            arguments: json!({"indexes": ["docs"], "query": "a"}),
        };
        assert!(
            call_tool(&StubBackend::default(), params, &authz)
                .await
                .is_ok(),
            "a bare index name was refused"
        );

        // Mixed with the object form, and the scope check still sees both names.
        let params = ToolCallParams {
            name: "search_across_indexes".to_string(),
            arguments: json!({"indexes": ["docs", {"index": "payroll"}], "query": "a"}),
        };
        let err = call_tool(&StubBackend::default(), params, &authz)
            .await
            .expect_err("an index outside the scope was accepted");
        assert!(err.detail().contains("payroll"), "{err}");

        // Duplicate detection reads through both forms, since one name twice is one name twice
        // however it was written.
        let params = ToolCallParams {
            name: "search_across_indexes".to_string(),
            arguments: json!({"indexes": ["docs", {"index": "docs"}], "query": "a"}),
        };
        let err = call_tool(&StubBackend::default(), params, &authz)
            .await
            .expect_err("the same index named twice in two forms was accepted");
        assert!(err.detail().contains("twice"), "{err}");

        // And the object form still names what it refused.
        let params = ToolCallParams {
            name: "search_across_indexes".to_string(),
            arguments: json!({"indexes": [{"index": "docs", "feilds": ["title"]}], "query": "a"}),
        };
        let err = call_tool(&StubBackend::default(), params, &authz)
            .await
            .expect_err("a misspelled projection was accepted");
        assert!(
            err.detail().contains("feilds"),
            "the bare-name form cost the object form its error: {err}"
        );
    }

    /// A federated search is charged for every index it names, and nothing is charged for less
    /// than one call.
    #[test]
    fn a_call_costs_what_it_fans_out_to() {
        let cost = |arguments| tool_cost(&arguments, DEFAULT_MAX_FEDERATED_INDEXES);
        assert_eq!(cost(json!({"index": "docs", "query": "a"})), 1);
        assert_eq!(cost(json!({})), 1);
        assert_eq!(
            cost(json!({"indexes": [{"index": "a"}, {"index": "b"}, {"index": "c"}]})),
            3
        );
        // A bare name is the same fan-out as an object naming one.
        assert_eq!(cost(json!({"indexes": ["a", "b"]})), 2);
        // An empty list is refused when decoded; it is still one call to refuse.
        assert_eq!(cost(json!({"indexes": []})), 1);
        // Charging for fan-out that the dispatcher will refuse would let a malformed call
        // empty a caller's budget.
        let absurd: Vec<JsonValue> = (0..10_000).map(|_| json!({"index": "a"})).collect();
        assert_eq!(
            cost(json!({"indexes": absurd.clone()})),
            DEFAULT_MAX_FEDERATED_INDEXES as u32
        );
        // And the cap that clamps it is the host's, not this crate's — otherwise a node that
        // narrowed its fan-out would still charge for twenty.
        assert_eq!(tool_cost(&json!({"indexes": absurd}), 3), 3);
    }

    /// A host that narrows the fan-out narrows both halves of it, for the same reason the
    /// search ceiling has to: the bound a caller reads in `tools/list` is the bound its call is
    /// measured against.
    #[tokio::test]
    async fn a_host_that_narrows_the_fan_out_narrows_what_is_advertised_too() {
        let authz: McpAuthzRef = Arc::new(Scoped("docs"));
        let backend = StubBackend::narrowed(3);

        let federated = visible_tools(&authz, ToolLimits::of(&backend), &McpTexts::default())
            .into_iter()
            .find(|tool| tool["name"] == json!("search_across_indexes"))
            .expect("the federated tool is not advertised");
        assert_eq!(
            federated["inputSchema"]["properties"]["indexes"]["maxItems"],
            json!(3),
            "the advertised fan-out bound is not the host's"
        );

        let params = ToolCallParams {
            name: "search_across_indexes".to_string(),
            arguments: json!({
                "indexes": ["a", "b", "c", "d"],
                "query": "x",
            }),
        };
        let err = call_tool(&backend, params, &authz)
            .await
            .expect_err("the host's narrowed fan-out was not enforced");
        assert!(
            err.detail().contains('3'),
            "the refusal quotes another number: {err}"
        );

        // And the crate default is not silently in force underneath it.
        let within_default: Vec<JsonValue> = (0..5).map(|n| json!(format!("docs{n}"))).collect();
        let params = ToolCallParams {
            name: "search_across_indexes".to_string(),
            arguments: json!({"indexes": within_default, "query": "x"}),
        };
        assert!(
            call_tool(&backend, params, &authz).await.is_err(),
            "the crate default was applied instead of the host's fan-out bound"
        );
    }

    #[test]
    fn the_catalogue_only_advertises_tools_the_caller_could_call() {
        let reader: McpAuthzRef = Arc::new(Scoped("docs"));
        assert_eq!(
            visible_tools(&reader, ToolLimits::default(), &McpTexts::default()).len(),
            mcp_tools(ToolLimits::default(), &McpTexts::default()).len()
        );

        // Nothing held, nothing offered. Advertising a tool that the dispatcher will refuse
        // invites an agent to plan around it and fail mid-task.
        let nobody: McpAuthzRef = Arc::new(NoCapabilities);
        assert!(visible_tools(&nobody, ToolLimits::default(), &McpTexts::default()).is_empty());
    }

    /// The searches of one call are read together, so an index says its note once.
    #[test]
    fn a_note_is_on_the_first_answer_that_has_it() {
        let mut answers = vec![
            json!({"query": "a", "note": "Editions."}),
            json!({"query": "b", "note": "Editions."}),
            json!({"query": "c", "note": "News."}),
            json!({"query": "d", "error": "no"}),
        ];
        say_each_note_once(&mut answers);
        assert_eq!(answers[0]["note"], "Editions.");
        assert_eq!(answers[1], json!({"query": "b"}));
        assert_eq!(answers[2]["note"], "News.");
    }
}
