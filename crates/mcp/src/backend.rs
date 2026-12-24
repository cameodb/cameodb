//! The operations MCP exposes, and the records it hands back to the host.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::Value as JsonValue;

use crate::{authz::McpAuthzRef, texts::McpTexts};

/// Sort specification for search results
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortSpec {
    /// Field name to sort by
    pub field: String,
    /// Sort order (default: Asc)
    #[serde(default)]
    pub order: SortOrder,
}

/// What a search measures over every document the query matches: the lowest value of each field
/// in `min`, the highest of each in `max` (ROADMAP K3), and the most frequent values of each in
/// `values`, `top` of them, with counts (ROADMAP A10).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct McpMetrics {
    #[serde(default)]
    pub min: Vec<String>,
    #[serde(default)]
    pub max: Vec<String>,
    #[serde(default)]
    pub values: Vec<String>,
    #[serde(default)]
    pub top: Option<usize>,
}

/// A regex over one field's stored text, as `search_index` takes it (ROADMAP Y6).
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct McpGrep {
    pub field: String,
    pub pattern: String,
    #[serde(default)]
    pub case_sensitive: bool,
}

/// Sort order direction
#[derive(Debug, Clone, Copy, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

/// One index named in a federated search, with what to return from it and how to order it.
///
/// Accepts either the name on its own or an object naming it, because most entries in a
/// federated search want nothing but the name and `{"index": "docs"}` is three times the
/// characters to say so.
///
/// Arrives from a client, so the object form refuses fields it does not know: the schema
/// advertising it says `additionalProperties: false`, and a struct that quietly ignored the rest
/// would make that advertisement false. A misspelled `feilds` is then a named error rather than
/// a projection silently not applied.
#[derive(Debug, Clone)]
pub struct McpIndexSearchRequest {
    pub index: String,
    pub fields: Option<Vec<String>>,
    pub sort: Option<SortSpec>,
    /// The extremes `search_index` was asked for. Not taken per index by `search_across_indexes`,
    /// whose rows come from different indexes: always `None` there.
    pub metrics: Option<McpMetrics>,
    /// The grep `search_index` was asked for; `None` on `search_across_indexes`, as `metrics`.
    pub grep: Option<McpGrep>,
}

/// Written by hand rather than derived from an untagged enum.
///
/// An untagged enum buffers the input and reports only that it matched no variant, which would
/// turn "unknown field `feilds`" into "data did not match any variant" and lose the one thing
/// that makes a misspelling correctable. Dispatching on what actually arrived — a string, or a
/// map — keeps the object form's own errors intact.
impl<'de> Deserialize<'de> for McpIndexSearchRequest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Named {
            index: String,
            #[serde(default)]
            fields: Option<Vec<String>>,
            #[serde(default)]
            sort: Option<SortSpec>,
        }

        struct EitherForm;

        impl<'de> serde::de::Visitor<'de> for EitherForm {
            type Value = McpIndexSearchRequest;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an index name, or an object naming one")
            }

            fn visit_str<E>(self, index: &str) -> Result<Self::Value, E> {
                Ok(McpIndexSearchRequest {
                    index: index.to_string(),
                    fields: None,
                    sort: None,
                    metrics: None,
                    grep: None,
                })
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let named = Named::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(McpIndexSearchRequest {
                    index: named.index,
                    fields: named.fields,
                    sort: named.sort,
                    metrics: None,
                    grep: None,
                })
            }
        }

        deserializer.deserialize_any(EitherForm)
    }
}

/// How much of an answer a search call asked for: how many hits, from where, how many elements
/// of each array in them, and whether a cut array leads with the elements the query matched.
///
/// One value rather than three arguments because all three are `Option<usize>` and sit side by
/// side — `limit` and `offset` mean opposite things, and `array` is a third number of the same
/// type, so a positional call is one transposition away from paging by the array cap. `None` in
/// each is "the call did not say", which the host resolves against its own defaults.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct McpSearchBounds {
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub array: Option<usize>,
    pub matches: Option<bool>,
    /// Most characters kept of each string in a hit; `None` keeps them whole.
    pub chars: Option<usize>,
    /// How many searches share the one answer this search is part of — `search_index` with a
    /// list of `queries` — so that together they stay within the bytes one answer may take.
    /// `None` or 1 is a search answered alone.
    pub batch: Option<usize>,
}

impl McpSearchBounds {
    /// This search's share of `max_bytes`, the most one answer may take.
    pub fn byte_allowance(&self, max_bytes: usize) -> usize {
        max_bytes / self.batch.unwrap_or(1).max(1)
    }
}

/// Why an operation failed, classified by whose problem it is.
///
/// A `String` cannot carry this, and the difference decides what the caller is told: a refusal
/// the caller can act on is handed to them, while a fault on the host is masked the way HTTP
/// masks a `500` — the caller learns the call failed, and the detail goes to the log where the
/// operator reads it. The host knows which it raised; the verdict, not the message text, is
/// what says so.
#[derive(Debug)]
pub enum ToolError {
    /// The caller's problem, written for the caller: bad arguments, a name that does not
    /// resolve, a bound they exceeded. Passed into the response unchanged.
    Caller(String),
    /// The host's problem: a shard that did not answer, a store that failed, a peer's fault
    /// forwarded home. The detail is logged for the operator; the caller gets a generic
    /// refusal.
    Internal(String),
}

/// What an internal failure is answered with — the same mask the HTTP surface puts on a `500`.
pub(crate) const INTERNAL_ERROR_TEXT: &str = "Internal server error";

impl ToolError {
    /// A failure the caller can act on.
    pub fn caller(message: impl Into<String>) -> Self {
        Self::Caller(message.into())
    }

    /// A failure the caller can neither fix nor usefully be told about.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    /// The full text, whoever it was written for. The audit record and the log get this —
    /// the mask is for the caller, not for the record of what happened.
    pub fn detail(&self) -> &str {
        match self {
            Self::Caller(message) | Self::Internal(message) => message,
        }
    }

    /// What the caller is answered with. `Caller` passes its text through; `Internal` is
    /// masked, because the detail would leak the node's internals to an agent that cannot
    /// act on it.
    pub fn into_response_text(self) -> String {
        match self {
            Self::Caller(message) => message,
            Self::Internal(_) => INTERNAL_ERROR_TEXT.to_string(),
        }
    }
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.detail())
    }
}

impl std::error::Error for ToolError {}

/// The operations MCP exposes, implemented by the host.
///
/// Methods that **name** their index take no caller: the tool dispatcher has the name in
/// hand and refuses a disallowed one before dispatching, so the check happens once rather than in
/// every implementation. Methods that **enumerate** indexes, or that resolve a name from a
/// URI, take an [`McpAuthzRef`] — only the implementation knows which part of its response
/// is a list of index names.
pub trait McpBackend: Clone + Send + Sync + 'static {
    fn search_index(
        &self,
        index: McpIndexSearchRequest,
        query: String,
        bounds: McpSearchBounds,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>>;

    fn search_across_indexes(
        &self,
        indexes: Vec<McpIndexSearchRequest>,
        query: String,
        bounds: McpSearchBounds,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>>;

    /// `paths_under` lists one part of a json field's paths in full, and `fields` describes only
    /// the named fields — see `DescribeIndexArgs`.
    fn describe_index(
        &self,
        index: String,
        paths_under: Option<String>,
        fields: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>>;

    fn list_indexes(&self, authz: McpAuthzRef) -> BoxFuture<'_, Result<JsonValue, ToolError>>;

    fn validate_query(
        &self,
        index: Option<String>,
        partial_field: Option<String>,
        query: Option<String>,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>>;

    /// Totals across the whole catalogue, scoped to what this caller may see.
    ///
    /// Takes no index. One index's statistics are part of describing it, and answering the same
    /// question from two tools is how the two come to disagree.
    fn get_catalog_stats(&self, authz: McpAuthzRef) -> BoxFuture<'_, Result<JsonValue, ToolError>>;

    fn list_resources(&self, authz: McpAuthzRef) -> BoxFuture<'_, Result<JsonValue, ToolError>>;

    fn read_resource(
        &self,
        uri: String,
        authz: McpAuthzRef,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>>;

    /// The largest `limit` a search tool may be asked for.
    ///
    /// A deployment question rather than a protocol one — it is the node that has to build,
    /// merge and serialize that many hits — so the host owns the number and this crate only
    /// carries it. Read once per `tools/list` to render the `maximum` each search schema
    /// advertises, and again per call to enforce it, so a client is never refused for
    /// exceeding a bound it was not shown.
    ///
    /// The default is [`DEFAULT_MAX_SEARCH_LIMIT`](crate::DEFAULT_MAX_SEARCH_LIMIT), which
    /// leaves a host that configures nothing bounded rather than unbounded.
    fn max_search_limit(&self) -> usize {
        crate::tools::schema::DEFAULT_MAX_SEARCH_LIMIT
    }

    /// The most indexes one federated search may name.
    ///
    /// The host's for the same reason [`Self::max_search_limit`] is: each name is a
    /// scatter-gather across that index's shards, so the number is a multiplier on what one
    /// request costs the node, and only the node knows what it can afford. Advertised as the
    /// `maxItems` of the federated schema and enforced by the dispatcher, so the bound a
    /// caller is shown is the bound it is held to.
    ///
    /// The default is
    /// [`DEFAULT_MAX_FEDERATED_INDEXES`](crate::DEFAULT_MAX_FEDERATED_INDEXES).
    fn max_federated_indexes(&self) -> usize {
        crate::tools::schema::DEFAULT_MAX_FEDERATED_INDEXES
    }

    /// The `limit` a search runs with when the call names none.
    ///
    /// Needed here, and not only by the host, because `offset` is bounded against
    /// `offset + limit` — so a call that omits `limit` still has one, and a check that read the
    /// omission as zero would pass a window the node then exceeds by exactly this number. The
    /// host owns the value for the same reason it owns [`Self::max_search_limit`].
    ///
    /// The default matches the schema descriptions, which tell a caller that an omitted `limit`
    /// means ten.
    fn default_search_limit(&self) -> usize {
        crate::tools::schema::DEFAULT_SEARCH_LIMIT
    }

    /// The largest `array` a search tool may be asked for.
    ///
    /// The host's for the reason [`Self::max_search_limit`] is: `limit` bounds how many hits a
    /// response holds and this bounds how large one hit can be, and only the node knows what
    /// it can afford to send. Advertised as each search schema's `array` maximum and enforced
    /// by the dispatcher.
    ///
    /// The default is [`DEFAULT_MAX_ARRAY_LIMIT`](crate::DEFAULT_MAX_ARRAY_LIMIT).
    fn max_array_limit(&self) -> usize {
        crate::tools::schema::DEFAULT_MAX_ARRAY_LIMIT
    }

    /// The `array` a search runs with when the call names none.
    ///
    /// Needed here so the dispatcher can check the value a call will actually run with, as it
    /// does for `limit`. The default matches the schema descriptions.
    fn default_array_limit(&self) -> usize {
        crate::tools::schema::DEFAULT_ARRAY_LIMIT
    }

    /// The guidance this host sends in place of the compiled-in texts — see [`crate::texts`].
    ///
    /// Asked on every `initialize`, `tools/list` and `prompts/get`, so an edited text reaches
    /// the next client to ask. The default edits none.
    fn texts(&self) -> Arc<McpTexts> {
        Arc::default()
    }

    /// May this caller invoke another tool right now, at this cost?
    ///
    /// Asked once per `tools/call`, before the tool runs and before its arguments are
    /// interpreted, so a refused call costs a hash lookup rather than a search.
    ///
    /// `cost` is how many units of work the call is asking for: the number of indexes a
    /// federated search names, and one for everything else. A budget charged per call rather
    /// than per unit counts requests instead of work, which prices a twenty-index fan-out the
    /// same as a single lookup.
    ///
    /// The policy lives in the host for the same reason authorization does: this crate
    /// speaks MCP and must not acquire opinions about how a deployment is configured. It
    /// asks the question; the host answers it. The default allows everything, so a host that
    /// configures no limits — and every existing implementation of this trait — is unchanged.
    fn check_tool_rate(&self, _authz: McpAuthzRef, _tool: &str, _cost: u32) -> RateLimitVerdict {
        RateLimitVerdict::Allow
    }

    /// A tool call happened. Keep a record of it, or do not.
    ///
    /// Called once per `tools/call` after the outcome is known, including the calls that
    /// were refused — a refusal is the record most worth having.
    ///
    /// This exists because the HTTP layer cannot see through `POST /mcp`: from outside, a
    /// thousand searches across a hundred indexes are a thousand identical lines. Which tool
    /// and which index are visible only here, which is the same reason [`crate::McpAuthz`] and
    /// [`check_tool_rate`](McpBackend::check_tool_rate) are here. What is *kept* — whether
    /// query text is retained at all, where the record goes — stays entirely with the host.
    /// The default keeps nothing, so every existing implementation is unchanged.
    fn record_tool_call(&self, _authz: McpAuthzRef, _call: ToolCall<'_>) {}
}

/// What a tool call did, for [`McpBackend::record_tool_call`].
///
/// Borrowed rather than owned: on a host that keeps no record this must cost nothing, and a
/// struct of `String`s would allocate on every call to build something immediately dropped.
#[derive(Debug, Clone, Copy)]
pub struct ToolCall<'a> {
    pub tool: &'a str,
    /// The index the call named, when it named one. `search_across_indexes`, and a `search_index`
    /// of several `queries`, name more than one and they arrive comma-joined — the record is for a human reading a trail, not for a parser.
    pub index: Option<&'a str>,
    /// The query text as sent, several `queries` as their JSON. Passed regardless of whether the host will keep it; deciding
    /// that is the host's business, and this crate holds no policy about PII.
    pub query: Option<&'a str>,
    /// `None` when the tool ran. Otherwise why it did not — a refusal or a failure.
    pub error: Option<&'a str>,
}

/// The host's answer to [`McpBackend::check_tool_rate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitVerdict {
    Allow,
    /// Refused. `retry_after_secs` is what the caller is told to wait — an agent that gets a
    /// number can back off correctly, where one that gets "too many requests" will usually
    /// retry immediately and make it worse.
    Deny {
        retry_after_secs: u64,
    },
}

/// A backend for the tests in this crate.
#[cfg(test)]
pub(crate) mod testing {
    use futures::future::BoxFuture;
    use serde_json::{Value as JsonValue, json};

    use super::{McpBackend, McpIndexSearchRequest, McpSearchBounds, ToolError};
    use crate::authz::McpAuthzRef;

    /// Answers every operation with an empty object — or with the failure it was built with.
    ///
    /// The dispatcher tests are about the JSON-RPC envelope — which messages get a reply, what
    /// an error carries — so what a tool *returns* is deliberately uninteresting here.
    ///
    /// The bounds are settable because they are what a host supplies that this crate both
    /// advertises and enforces: a stub fixed at the defaults could not tell a bound that
    /// follows the host from a constant compiled in here.
    #[derive(Clone, Default)]
    pub(crate) struct StubBackend {
        max_search_limit: Option<usize>,
        max_federated_indexes: Option<usize>,
        max_array_limit: Option<usize>,
        failure: Option<StubFailure>,
    }

    /// Every operation fails the same way, so the tests can check what the envelope does with
    /// each kind of error without standing up a host that can produce one.
    #[derive(Clone)]
    pub(crate) enum StubFailure {
        Caller(&'static str),
        Internal(&'static str),
    }

    impl StubBackend {
        /// A host whose ceiling is not the default one.
        pub(crate) fn capped(max_search_limit: usize) -> Self {
            Self {
                max_search_limit: Some(max_search_limit),
                ..Self::default()
            }
        }

        /// A host whose fan-out bound is not the default one.
        pub(crate) fn narrowed(max_federated_indexes: usize) -> Self {
            Self {
                max_federated_indexes: Some(max_federated_indexes),
                ..Self::default()
            }
        }

        /// A host whose array bound is not the default one.
        pub(crate) fn array_capped(max_array_limit: usize) -> Self {
            Self {
                max_array_limit: Some(max_array_limit),
                ..Self::default()
            }
        }

        /// A host that fails every operation the same way.
        pub(crate) fn failing(failure: StubFailure) -> Self {
            Self {
                failure: Some(failure),
                ..Self::default()
            }
        }

        fn outcome(&self) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
            let failure = self.failure.clone();
            Box::pin(async move {
                match failure {
                    Some(StubFailure::Caller(message)) => Err(ToolError::caller(message)),
                    Some(StubFailure::Internal(message)) => Err(ToolError::internal(message)),
                    None => Ok(json!({})),
                }
            })
        }
    }

    impl McpBackend for StubBackend {
        fn max_federated_indexes(&self) -> usize {
            self.max_federated_indexes
                .unwrap_or(crate::tools::schema::DEFAULT_MAX_FEDERATED_INDEXES)
        }

        fn max_search_limit(&self) -> usize {
            self.max_search_limit
                .unwrap_or(crate::tools::schema::DEFAULT_MAX_SEARCH_LIMIT)
        }

        fn max_array_limit(&self) -> usize {
            self.max_array_limit
                .unwrap_or(crate::tools::schema::DEFAULT_MAX_ARRAY_LIMIT)
        }

        fn search_index(
            &self,
            _index: McpIndexSearchRequest,
            _query: String,
            _bounds: McpSearchBounds,
        ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
            self.outcome()
        }

        fn search_across_indexes(
            &self,
            _indexes: Vec<McpIndexSearchRequest>,
            _query: String,
            _bounds: McpSearchBounds,
        ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
            self.outcome()
        }

        fn describe_index(
            &self,
            _index: String,
            _paths_under: Option<String>,
            _fields: Option<Vec<String>>,
        ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
            self.outcome()
        }

        fn list_indexes(&self, _authz: McpAuthzRef) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
            self.outcome()
        }

        fn validate_query(
            &self,
            _index: Option<String>,
            _partial_field: Option<String>,
            _query: Option<String>,
        ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
            self.outcome()
        }

        fn get_catalog_stats(
            &self,
            _authz: McpAuthzRef,
        ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
            self.outcome()
        }

        fn list_resources(
            &self,
            _authz: McpAuthzRef,
        ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
            self.outcome()
        }

        fn read_resource(
            &self,
            _uri: String,
            _authz: McpAuthzRef,
        ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
            self.outcome()
        }
    }
}
