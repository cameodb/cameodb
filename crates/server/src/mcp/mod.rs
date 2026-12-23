//! The MCP tools: what CameoDB answers when an agent calls one.
//!
//! The mcp crate owns the protocol and the catalogue; this owns the answers. A trait impl cannot
//! be split across modules, so [`McpBackend`] here is ten delegating methods and the work lives in
//! a module per group of operations — which also makes each one callable, and testable, without
//! going through the trait.

mod diagnostics;
mod discovery;
mod governance;
mod resources;
mod schema;
mod search;
mod shapes;

use cameodb_mcp::{
    McpAuthzRef, McpBackend, McpIndexSearchRequest, McpSearchBounds, RateLimitVerdict, ToolCall,
    ToolError,
};
use futures::future::BoxFuture;
use serde_json::Value as JsonValue;

use crate::state::AppState;

pub(crate) use shapes::shape_warnings;

/// Every MCP tool, implemented against the same router the HTTP API uses.
///
/// The mcp crate owns the protocol and the catalogue; this owns what the tools actually answer.
/// The difference between the two surfaces lives here rather than in the engine: the HTTP API
/// answers a client that can read a status code and an empty body, while a tool answers an agent
/// that acts on the text — so a search naming an index the node does not have is refused here and
/// still returns 200 with no hits over HTTP, and a dropped clause fails a tool call rather than
/// returning results for a query nobody wrote.
impl McpBackend for AppState {
    fn search_index(
        &self,
        index: McpIndexSearchRequest,
        query: String,
        bounds: McpSearchBounds,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
        search::search_index(self.clone(), index, query, bounds)
    }

    fn search_across_indexes(
        &self,
        indexes: Vec<McpIndexSearchRequest>,
        query: String,
        bounds: McpSearchBounds,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
        search::search_across_indexes(self.clone(), indexes, query, bounds)
    }

    fn describe_index(
        &self,
        index: String,
        paths_under: Option<String>,
        fields: Option<Vec<String>>,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
        discovery::describe_index(self.clone(), index, paths_under, fields)
    }

    fn list_indexes(&self, authz: McpAuthzRef) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
        discovery::list_indexes(self.clone(), authz)
    }

    fn validate_query(
        &self,
        index: Option<String>,
        partial_field: Option<String>,
        query: Option<String>,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
        discovery::validate_query(self.clone(), index, partial_field, query)
    }

    fn get_catalog_stats(&self, authz: McpAuthzRef) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
        discovery::index_stats(self.clone(), None, authz)
    }

    fn list_resources(&self, authz: McpAuthzRef) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
        resources::list_resources(self.clone(), authz)
    }

    fn read_resource(
        &self,
        uri: String,
        authz: McpAuthzRef,
    ) -> BoxFuture<'_, Result<JsonValue, ToolError>> {
        resources::read_resource(self.clone(), uri, authz)
    }

    fn max_search_limit(&self) -> usize {
        self.max_search_limit
    }

    /// This node's `[security.limits] max_federated_indexes`.
    fn max_federated_indexes(&self) -> usize {
        self.max_federated_indexes
    }

    /// This node's `[search] default_search_limit`, which is what an omitted `limit` becomes.
    ///
    /// The dispatcher bounds `offset + limit` and so needs the number a missing `limit` resolves
    /// to. Answered from the node's own configuration rather than left at the crate default, so
    /// an operator who raised the default does not open a gap of that size above the ceiling.
    fn default_search_limit(&self) -> usize {
        self.router.default_search_limit()
    }

    /// This node's `[security.limits] max_array_limit`.
    fn max_array_limit(&self) -> usize {
        self.max_array_limit
    }

    /// This node's `[search] default_array_limit`, which is what an omitted `array` becomes.
    fn default_array_limit(&self) -> usize {
        self.default_array_limit
    }

    /// The texts edited through `/_mcp/texts`.
    fn texts(&self) -> std::sync::Arc<cameodb_mcp::texts::McpTexts> {
        self.system_store.texts()
    }

    fn check_tool_rate(&self, authz: McpAuthzRef, tool: &str, cost: u32) -> RateLimitVerdict {
        governance::check_tool_rate(self, authz, tool, cost)
    }

    fn record_tool_call(&self, authz: McpAuthzRef, call: ToolCall<'_>) {
        governance::record_tool_call(self, authz, call)
    }
}
