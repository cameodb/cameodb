//! What each tool accepts, stated twice: once as the JSON Schema a client reads, once as the
//! struct the dispatcher deserializes into. They sit together so the pair can be held to each
//! other rather than drifting in separate files, which the tests below do for every tool: the
//! advertised properties are the accepted fields, and an argument is optional in the schema
//! exactly when it is optional in the struct.
//!
//! Both halves are closed. Each struct refuses a field it does not know and each schema says
//! `additionalProperties: false`, so a client is told in advance what a caller learns from the
//! error. The reason to be strict is that every argument here changes what a search returns:
//! a `limit` that arrives as `limt` would otherwise be dropped, and the caller would read ten
//! results as though they were all of them.

use serde::Deserialize;
use serde_json::{Value as JsonValue, json};

use crate::backend::{McpIndexSearchRequest, SortSpec};

/// The largest `limit` a search tool accepts when the host names no other number.
///
/// A limit is a promise to hold that many hits in memory, merge them and serialize them, so an
/// unbounded one is a caller choosing how much work the node does for a single request. What
/// the ceiling should be is a deployment question — how much the node can afford — so the host
/// answers it through [`McpBackend::max_search_limit`](crate::McpBackend::max_search_limit) and
/// this is only the answer for a host that does not.
///
/// Whatever the number is, both search schemas advertise it as `maximum` and the dispatcher
/// enforces it, so a client is never refused for exceeding a bound it was not shown.
pub const DEFAULT_MAX_SEARCH_LIMIT: usize = 10_000;

/// The `limit` a search runs with when the call names none.
///
/// The number the schema descriptions have always quoted to callers ("If omitted, defaults to
/// 10"). It is a constant here because `offset` is bounded against `offset + limit`, so the
/// dispatcher has to know what an omitted `limit` will become — see
/// [`McpBackend::default_search_limit`](crate::McpBackend::default_search_limit), which a host
/// overrides when its own default differs.
pub const DEFAULT_SEARCH_LIMIT: usize = 10;

/// The most indexes one federated search may name when the host names no other number.
///
/// Each name is a full scatter-gather across that index's shards, so the argument is a
/// multiplier on everything the call costs. A caller that wants the whole catalogue is asking
/// a different question — `list_indexes` answers it in one request.
///
/// How wide a fan-out a deployment can afford is the same kind of question as how many hits it
/// can afford, so the host owns the number through
/// [`McpBackend::max_federated_indexes`](crate::McpBackend::max_federated_indexes) and this is
/// only the answer for a host that does not.
pub const DEFAULT_MAX_FEDERATED_INDEXES: usize = 20;

/// The most elements of each array a search hit may be asked to keep, when the host names no
/// other number.
///
/// The other dimension of a response's size. `limit` bounds how many hits come back; a single
/// hit can still carry a field of a few hundred thousand network addresses, megabytes on its
/// own. A hundred thousand short strings is a couple of megabytes per field — past it, a
/// caller wants an export, not a search. The host owns the number through
/// [`McpBackend::max_array_limit`](crate::McpBackend::max_array_limit).
pub const DEFAULT_MAX_ARRAY_LIMIT: usize = 100_000;

/// The most elements of each array a search hit keeps when the call names no `array`.
///
/// Finite on purpose: the data that prompted the cap — threat intelligence, with whole subnets
/// of addresses in one field — is the normal case for this database, not an outlier. A hit
/// that lost elements says so in `_truncated_arrays`, so the default is never silent.
pub const DEFAULT_ARRAY_LIMIT: usize = 1_000;

/// The bounds the tool schemas advertise and the dispatcher enforces.
///
/// Carried as one value rather than separate arguments because they are read from the host in
/// the same breath and all are `usize`. Two positional numbers of the same type can be passed
/// the wrong way round, and nothing would report it: the catalogue would simply advertise a
/// federated cap of ten thousand and a search ceiling of twenty, both of them enforced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolLimits {
    /// The largest `limit` a search tool may be asked for.
    pub max_search_limit: usize,
    /// The most indexes one federated search may name.
    pub max_federated_indexes: usize,
    /// The largest `array` a search tool may be asked for.
    pub max_array_limit: usize,
}

/// The bounds for a host that configures neither.
///
/// Written out rather than derived: a derived `Default` would leave both at zero, which is the
/// one value each of them refuses.
impl Default for ToolLimits {
    fn default() -> Self {
        Self {
            max_search_limit: DEFAULT_MAX_SEARCH_LIMIT,
            max_federated_indexes: DEFAULT_MAX_FEDERATED_INDEXES,
            max_array_limit: DEFAULT_MAX_ARRAY_LIMIT,
        }
    }
}

impl ToolLimits {
    /// This host's bounds, asked once and carried together.
    ///
    /// A free constructor rather than a trait method with a default body, so that the pair can
    /// never disagree with the two methods it is built from. A host overriding a composite
    /// `tool_limits()` while also overriding one of the halves is a contradiction this cannot
    /// express.
    pub(crate) fn of<S: crate::backend::McpBackend>(backend: &S) -> Self {
        Self {
            max_search_limit: backend.max_search_limit(),
            max_federated_indexes: backend.max_federated_indexes(),
            max_array_limit: backend.max_array_limit(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchIndexArgs {
    pub(crate) index: String,
    pub(crate) query: String,
    #[serde(default)]
    pub(crate) limit: Option<usize>,
    /// How many ordered hits to skip before the first one returned (paging offset).
    #[serde(default)]
    pub(crate) offset: Option<usize>,
    #[serde(default)]
    pub(crate) fields: Option<Vec<String>>,
    /// Most elements kept of each array in a hit.
    #[serde(default)]
    pub(crate) array: Option<usize>,
    /// Whether an array the cap cuts leads with the elements the query matched.
    #[serde(default)]
    pub(crate) matches: Option<bool>,
    /// The same structured sort the federated tool takes per index.
    ///
    /// One index is the common case, so this is where a sort is most often wanted; the
    /// federated tool having it and this one not is an asymmetry a caller reads as "sorting a
    /// single index is done some other way".
    #[serde(default)]
    pub(crate) sort: Option<SortSpec>,
    /// Fields whose lowest and highest value over the matches the answer carries as `metrics`.
    #[serde(default)]
    pub(crate) metrics: Option<crate::backend::McpMetrics>,
    /// A regex over one field's stored text; the hits carry their matching lines.
    #[serde(default)]
    pub(crate) grep: Option<crate::backend::McpGrep>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchAcrossIndexesArgs {
    pub(crate) indexes: Vec<McpIndexSearchRequest>,
    pub(crate) query: String,
    #[serde(default)]
    pub(crate) limit: Option<usize>,
    /// How many ordered hits to skip before the first one returned (paging offset).
    #[serde(default)]
    pub(crate) offset: Option<usize>,
    /// Most elements kept of each array in a hit, the same for every index searched.
    #[serde(default)]
    pub(crate) array: Option<usize>,
    /// Whether an array the cap cuts leads with the elements the query matched.
    #[serde(default)]
    pub(crate) matches: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DescribeIndexArgs {
    pub(crate) index: String,
    #[serde(default)]
    pub(crate) paths_under: Option<String>,
    /// Describe only these fields, with the hints their types and tokenizers need.
    #[serde(default)]
    pub(crate) fields: Option<Vec<String>>,
}

/// `list_indexes` takes nothing, and says so by refusing everything.
///
/// A tool with no parameters still decodes its arguments, because the alternative is to ignore
/// them: a call carrying `{"index": "docs"}` would then return the whole catalogue and read as
/// though the filter had been applied.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListIndexesArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ValidateQueryArgs {
    #[serde(default)]
    pub(crate) index: Option<String>,
    #[serde(default)]
    pub(crate) partial_field: Option<String>,
    #[serde(default)]
    pub(crate) query: Option<String>,
}

/// `get_catalog_stats` takes nothing, for the same reason `list_indexes` does.
///
/// It answers about the catalogue. One index's statistics are part of describing that index, and
/// a tool that answered both would be two tools sharing a name — and eventually disagreeing.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetCatalogStatsArgs {}

/// The sort object both search tools take.
///
/// Written once because the two tools must describe it identically — they decode it into the
/// same struct, and the drift tests compare each schema with that struct.
fn sort_schema() -> JsonValue {
    json!({
        "type": "object",
        "description": "Sort results by a field. Exact on a field carrying a fast column, and on a path inside a json field that `describe_index` reports `paths_sortable` (`cells.amount`); approximate on a text or string field without one; refused with a 400 naming the field for any other type or an unknown name.",
        "properties": {
            "field": {
                "type": "string",
                "description": "Field name to sort by, or a path inside a json field: `cells.amount`. `describe_index` reports which fields carry a fast column as `sortable`, and a json field whose paths sort as `paths_sortable`."
            },
            "order": {
                "type": "string",
                "enum": ["asc", "desc"],
                "description": "Sort order. Defaults to asc."
            }
        },
        "required": ["field"],
        "additionalProperties": false
    })
}

/// The `metrics` property of `search_index`: the extremes of fields over everything matched.
fn metrics_schema() -> JsonValue {
    let list = |side: &str| {
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": format!("Fields whose {side} value over every matching document to return.")
        })
    };
    json!({
        "type": "object",
        "description": "The lowest and highest value of fields over every document the query matches — not just the page — returned as `metrics: {\"min\": {field: value}, \"max\": {field: value}}`. Combine with `limit: 0` for the range alone. Exact for i64, u64 and f64; a date comes back as RFC 3339. Applies to numeric and date fields that `describe_index` reports `sortable`; any other field is refused with a 400 naming it. A field no matching document holds is null, which is not 0.",
        "properties": {
            "min": list("lowest"),
            "max": list("highest")
        },
        "additionalProperties": false
    })
}

/// The `grep` property of `search_index`: a regex over one field's stored text (ROADMAP Y6).
fn grep_schema() -> JsonValue {
    json!({
        "type": "object",
        "description": "A regular expression over one field's stored text — what searching code mostly is: `fn\\s+\\w+_reload\\(` across a repository. The hits are the query's documents whose text the pattern matches; each carries `_grep`, its matching lines as `[line, text]` — `line` counted from 1 in the field's text, not in any file it came from (where a document records the line its text starts at, L, the file line is L + line - 1); the element's position third when the field is an array — at most 20, and past them `{lines, lines_total}`. The answer's `grep` says how many candidates were found and verified, and `partial: true` when more were found than a search verifies — then the hits and `total_hits` are of the verified ones; narrow the query. The field needs a trigram column (`describe_index` shows a `trigram` ghost of it); a pattern needs a literal of three characters or more, unless the rest of the query is narrow. Rust regex syntax, matched anywhere in the text, `^` and `$` at line ends.",
        "properties": {
            "field": { "type": "string", "description": "The field whose stored text is searched." },
            "pattern": { "type": "string", "description": "The regular expression." },
            "case_sensitive": { "type": "boolean", "description": "Defaults to false: case is ignored." }
        },
        "required": ["field", "pattern"],
        "additionalProperties": false
    })
}

/// The `array` property both search schemas carry, bounded by the host's maximum.
fn array_schema(max_array_limit: usize) -> JsonValue {
    json!({
        "type": "integer",
        "minimum": 0,
        "maximum": max_array_limit,
        "description": format!(
            "Most elements kept of each array in a hit, up to {max_array_limit}; the first ones, in stored order, at any depth, unless `matches` leads a cut array with the elements the query matched. A hit that lost elements carries `_truncated_arrays`, naming each shortened array by its path with the length it had. Pass 0 for the lengths without the elements. If omitted, the node's configured default applies, which is 1000 unless an operator changed it."
        )
    })
}

/// The `matches` property both search schemas carry.
fn matches_schema() -> JsonValue {
    json!({
        "type": "boolean",
        "description": "Whether an array that `array` cuts leads with the elements the query matched: those first, in stored order, then the rest of the cap from the others. The hit then carries `_matched_elements`, naming each such array by its path with the stored positions of the elements that lead it — with `array` 0, the positions alone. An array that is not cut keeps its stored order. If omitted, the node's configured default applies, which is on unless an operator changed it."
    })
}

pub(crate) fn search_index_input_schema(limits: ToolLimits) -> JsonValue {
    let ToolLimits {
        max_search_limit,
        max_array_limit,
        ..
    } = limits;
    json!({
        "type": "object",
        "properties": {
            "index": {
                "type": "string",
                "description": "Name of the CameoDB index to search."
            },
            "query": {
                "type": "string",
                "description": "Search query string. Supports field:value, phrases, AND/OR/NOT, ranges, and inline 'return'/'limit'/'offset'/'sort'/'array'/'matches'/'grep' modifiers. Use 'limit 0' for count-only queries. Inline sort: 'sort field:asc' or 'sort field:desc'; inline paging: 'limit 10 offset 20'. An argument wins over the same modifier written inline."
            },
            "limit": {
                "type": "integer",
                "minimum": 0,
                "maximum": max_search_limit,
                "description": format!(
                    "Maximum number of results to return, up to {max_search_limit}. Pass 0 for count-only mode (returns total_hits without document data). If omitted, the node's configured default applies, which is 10 unless an operator changed it."
                )
            },
            "offset": {
                "type": "integer",
                "minimum": 0,
                "description": format!(
                    "How many hits to skip before the first one returned. With `limit` as the page size, page N is `offset = N * limit`. There are more results when `offset` plus the hits returned is below `total_hits`, and an offset at or past `total_hits` returns an empty page with a `_warning` saying so rather than an error. The engine fetches offset + limit hits, so `offset + limit` must not exceed {max_search_limit} — a deep page costs what a large limit costs. Sorting is what makes a page mean anything: without a `sort` the order is by relevance, which is stable for one query against unchanged data but not across writes. Defaults to 0."
                )
            },
            "fields": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Field names to include in results (field projection), returned as `columns` and `rows` in the exact order specified. Name `_score` for the relevance score; metadata such as `_grep` and `_truncated_arrays` is added as a column whenever a hit carries it."
            },
            "array": array_schema(max_array_limit),
            "matches": matches_schema(),
            "sort": sort_schema(),
            "metrics": metrics_schema(),
            "grep": grep_schema()
        },
        "required": ["index", "query"],
        "additionalProperties": false
    })
}

pub(crate) fn search_across_indexes_input_schema(limits: ToolLimits) -> JsonValue {
    let ToolLimits {
        max_search_limit,
        max_federated_indexes,
        max_array_limit,
    } = limits;
    json!({
        "type": "object",
        "properties": {
            "indexes": {
                "type": "array",
                "minItems": 1,
                "maxItems": max_federated_indexes,
                "description": format!(
                    "The indexes to search, at least one and at most {max_federated_indexes}. An entry is either a bare index name, or an object naming one with a field projection and a sort of its own. Naming the same index twice is refused rather than searched twice."
                ),
                "items": {
                    "oneOf": [
                        {
                            "type": "string",
                            "description": "The name of an index to search with no per-index options."
                        },
                        {
                            "type": "object",
                            "properties": {
                                "index": {
                                    "type": "string",
                                    "description": "Name of the CameoDB index."
                                },
                                "fields": {
                                    "type": "array",
                                    "items": { "type": "string" },
                                    "description": "Fields to include from this index, in the exact order specified. Name `_score` for the relevance score. When every index has fields, the answer is one table: `columns`, then `rows`."
                                },
                                "sort": sort_schema()
                            },
                            "required": ["index"],
                            "additionalProperties": false
                        }
                    ]
                }
            },
            "query": {
                "type": "string",
                "description": "Search query applied to all specified indexes."
            },
            "limit": {
                "type": "integer",
                "minimum": 0,
                "maximum": max_search_limit,
                "description": format!(
                    "Maximum total results across all indexes, up to {max_search_limit}. Pass 0 for count-only mode (returns total_hits without document data). If omitted, the node's configured default applies, which is 10 unless an operator changed it."
                )
            },
            "offset": {
                "type": "integer",
                "minimum": 0,
                "description": format!(
                    "How many hits to skip before the first one returned, applied once after merging across every index — so page N of a federated search is page N of the combined order, not of each index separately. With `limit` as the page size, page N is `offset = N * limit`. Each index is asked for offset + limit hits, so `offset + limit` must not exceed {max_search_limit}. Defaults to 0."
                )
            },
            "array": array_schema(max_array_limit),
            "matches": matches_schema()
        },
        "required": ["indexes", "query"],
        "additionalProperties": false
    })
}

pub(crate) fn describe_index_input_schema() -> JsonValue {
    json!({
        "type": "object",
        "properties": {
            "index": {
                "type": "string",
                "description": "Name of the CameoDB index."
            },
            "paths_under": {
                "type": "string",
                "description": "A json field, or a path inside one — `data` or `data.package` — whose paths to list in full: that path and every path beneath it, with the types found at each, as `paths_seen` on the field. For a json field whose listing came back `paths_seen_truncated`; its `paths_seen_top` names the top-level keys to list this way."
            },
            "fields": {
                "type": "array",
                "items": { "type": "string" },
                "description": "Describe only these fields, as `list_indexes` names them, with the query and tokenizer hints their types need: a fraction of the whole description on a wide index. A name the index does not have is refused with the names it resembles. Omit for every field."
            }
        },
        "required": ["index"],
        "additionalProperties": false
    })
}

pub(crate) fn list_indexes_input_schema() -> JsonValue {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

pub(crate) fn validate_query_input_schema() -> JsonValue {
    json!({
        "type": "object",
        "properties": {
            "index": {
                "type": "string",
                "description": "Index name for schema-aware field validation. Optional."
            },
            "partial_field": {
                "type": "string",
                "description": "Partial field name for autocomplete suggestions."
            },
            "query": {
                "type": "string",
                "description": "Query string to validate and analyze."
            }
        },
        "additionalProperties": false
    })
}

pub(crate) fn get_catalog_stats_input_schema() -> JsonValue {
    json!({
        "type": "object",
        "properties": {},
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde::de::DeserializeOwned;
    use serde_json::Map as JsonMap;

    use super::*;
    use crate::backend::SortSpec;

    /// A schema and the struct it feeds, paired so the two can be compared.
    ///
    /// The struct is erased behind its field set and a decode function because the tools take
    /// different argument types and a table of them cannot be typed; `contract` below is the
    /// one place the type is still known.
    struct Contract {
        label: &'static str,
        schema: JsonValue,
        accepted: BTreeSet<String>,
        decode: Box<dyn Fn(JsonValue) -> Result<(), String>>,
    }

    fn contract<T: DeserializeOwned + 'static>(label: &'static str, schema: JsonValue) -> Contract {
        Contract {
            label,
            schema,
            accepted: accepted_fields::<T>(),
            decode: Box::new(|value| {
                serde_json::from_value::<T>(value)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            }),
        }
    }

    /// The field names a struct accepts, read out of the error it raises when offered one it
    /// does not.
    ///
    /// `deny_unknown_fields` makes serde name every field it knows in that message, which is
    /// the only runtime view of a struct's field set — there is nothing to ask instead. If the
    /// wording ever changes, the extraction yields a set that matches no schema and the
    /// comparisons below fail, which is the direction for this to break in.
    fn accepted_fields<T: DeserializeOwned>() -> BTreeSet<String> {
        let refusal = serde_json::from_value::<T>(json!({"__not_a_field__": null}))
            .err()
            .map(|err| err.to_string())
            .unwrap_or_else(|| panic!("an unknown field was accepted; deny_unknown_fields?"));
        // Every name in the message is backticked. The first is the field just offered.
        refusal
            .split('`')
            .skip(3)
            .step_by(2)
            .map(str::to_string)
            .collect()
    }

    fn advertised_properties(schema: &JsonValue) -> BTreeSet<String> {
        schema["properties"]
            .as_object()
            .expect("a schema describes its properties")
            .keys()
            .cloned()
            .collect()
    }

    fn required_properties(schema: &JsonValue) -> Vec<String> {
        schema
            .get("required")
            .and_then(JsonValue::as_array)
            .map(|names| {
                names
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The smallest value the schema accepts for a property, built from its declared type.
    ///
    /// Synthesised rather than written out so the samples cannot become a third statement of
    /// what a tool accepts, drifting from the two this file already holds.
    fn sample(schema: &JsonValue) -> JsonValue {
        // A closed set of values is the only thing the struct will take, so take from it.
        if let Some(permitted) = schema.get("enum").and_then(JsonValue::as_array)
            && let Some(first) = permitted.first()
        {
            return first.clone();
        }
        match schema.get("type").and_then(JsonValue::as_str) {
            Some("string") => json!("x"),
            Some("integer") | Some("number") => json!(1),
            Some("boolean") => json!(true),
            Some("array") => json!([]),
            Some("object") => required_only(schema),
            other => panic!("no sample for schema type {other:?}"),
        }
    }

    /// An object carrying every property the schema requires and none that it does not.
    fn required_only(schema: &JsonValue) -> JsonValue {
        let mut object = JsonMap::new();
        for name in required_properties(schema) {
            object.insert(name.clone(), sample(&schema["properties"][&name]));
        }
        JsonValue::Object(object)
    }

    /// Every advertised schema with the struct that decodes calls against it, including the
    /// two nested objects inside the federated search — a client reads those the same way and
    /// they can drift the same way.
    fn contracts() -> Vec<Contract> {
        let federated = search_across_indexes_input_schema(ToolLimits::default());
        // The object branch of the entry's `oneOf`. A bare name has no properties to compare;
        // the object form is the half that has to agree with the struct.
        let per_index = federated["properties"]["indexes"]["items"]["oneOf"][1].clone();
        let sort = per_index["properties"]["sort"].clone();

        vec![
            contract::<SearchIndexArgs>(
                "search_index",
                search_index_input_schema(ToolLimits::default()),
            ),
            contract::<SearchAcrossIndexesArgs>("search_across_indexes", federated),
            contract::<McpIndexSearchRequest>("search_across_indexes.indexes[]", per_index),
            contract::<SortSpec>("search_across_indexes.indexes[].sort", sort),
            contract::<DescribeIndexArgs>("describe_index", describe_index_input_schema()),
            contract::<ListIndexesArgs>("list_indexes", list_indexes_input_schema()),
            contract::<ValidateQueryArgs>("validate_query", validate_query_input_schema()),
            contract::<GetCatalogStatsArgs>("get_catalog_stats", get_catalog_stats_input_schema()),
        ]
    }

    #[test]
    fn a_schema_advertises_exactly_the_arguments_its_struct_accepts() {
        for Contract {
            label,
            schema,
            accepted,
            ..
        } in contracts()
        {
            assert_eq!(
                advertised_properties(&schema),
                accepted,
                "{label}: the advertised arguments and the accepted ones differ, so a client \
                 either reads about one it cannot send or sends one it was never told about"
            );
        }
    }

    /// The advertised bounds are the enforced ones.
    ///
    /// A `maximum` a client reads and a maximum the dispatcher applies are the same drift as a
    /// property and a struct field: the schema is where a caller learns what it may ask for, so
    /// a number written into it by hand is a promise nothing keeps. The ceiling is checked
    /// against a value no constant here could supply, since it is the host's to choose.
    #[test]
    fn a_schema_advertises_the_bounds_that_are_enforced() {
        // Neither number is a constant in this crate: both are the host's to choose, so a test
        // that used the defaults could not tell a bound that follows configuration from one
        // compiled in here.
        let hosts_own = ToolLimits {
            max_search_limit: 4_242,
            max_federated_indexes: 7,
            max_array_limit: 313,
        };
        for (label, schema) in [
            ("search_index", search_index_input_schema(hosts_own)),
            (
                "search_across_indexes",
                search_across_indexes_input_schema(hosts_own),
            ),
        ] {
            assert_eq!(
                schema["properties"]["limit"]["maximum"],
                json!(hosts_own.max_search_limit),
                "{label} advertises a limit bound that is not the host's"
            );
            assert!(
                schema["properties"]["limit"]["description"]
                    .as_str()
                    .is_some_and(|text| text.contains(&hosts_own.max_search_limit.to_string())),
                "{label} describes a limit bound that is not the host's: {schema}"
            );
            assert_eq!(
                schema["properties"]["array"]["maximum"],
                json!(hosts_own.max_array_limit),
                "{label} advertises an array bound that is not the host's"
            );
        }

        let indexes = &search_across_indexes_input_schema(hosts_own)["properties"]["indexes"];
        assert_eq!(
            indexes["minItems"],
            json!(1),
            "an empty index list must be refused by the schema as well as the dispatcher"
        );
        assert_eq!(
            indexes["maxItems"],
            json!(hosts_own.max_federated_indexes),
            "the advertised fan-out bound is not the host's"
        );
        assert!(
            indexes["description"]
                .as_str()
                .is_some_and(|text| text.contains(&hosts_own.max_federated_indexes.to_string())),
            "the described fan-out bound is not the host's: {indexes}"
        );
    }

    #[test]
    fn a_schema_closes_itself_the_way_its_struct_does() {
        for Contract { label, schema, .. } in contracts() {
            assert_eq!(
                schema.get("additionalProperties"),
                Some(&JsonValue::Bool(false)),
                "{label} does not advertise itself as closed, so a client is not told that a \
                 misspelled argument will be refused rather than ignored"
            );
        }
    }

    #[test]
    fn a_schema_requires_exactly_what_its_struct_cannot_do_without() {
        for Contract {
            label,
            schema,
            decode,
            ..
        } in contracts()
        {
            let minimal = required_only(&schema);
            assert!(
                decode(minimal.clone()).is_ok(),
                "{label}: the schema's required arguments alone do not decode: {:?}",
                decode(minimal.clone())
            );

            for name in required_properties(&schema) {
                let mut without = minimal.clone();
                without.as_object_mut().unwrap().remove(&name);
                assert!(
                    decode(without).is_err(),
                    "{label}: '{name}' is advertised as required but the struct does without it"
                );
            }

            let required = required_properties(&schema);
            for name in advertised_properties(&schema) {
                if required.contains(&name) {
                    continue;
                }
                let mut with = minimal.clone();
                with.as_object_mut()
                    .unwrap()
                    .insert(name.clone(), sample(&schema["properties"][&name]));
                assert!(
                    decode(with).is_ok(),
                    "{label}: '{name}' is advertised as optional, but sending it as the type \
                     the schema declares is refused"
                );
            }
        }
    }
}
