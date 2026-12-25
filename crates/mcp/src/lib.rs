//! CameoDB's MCP server: the protocol, the tool catalogue and the guidance that travels with it.
//!
//! The crate holds no CameoDB behaviour. A host implements [`McpBackend`] and [`McpAuthz`] and
//! mounts [`mcp_router`]; everything here is protocol and description, which is why it can
//! depend on nothing of the server's.
//!
//! Layered so each module answers to exactly one thing above it:
//!
//! - `transport` owns HTTP — routes, headers, sessions, status codes.
//! - `rpc` owns the JSON-RPC envelope and dispatch, and knows nothing of HTTP.
//! - `tools` owns the catalogue: what each tool accepts, and running one against the backend.
//! - `backend` and `authz` are the host's side of the boundary.
//! - [`syntax`] and `guidance` are the description: query syntax rendered from one table, and
//!   the prose an agent is given. [`texts`] names each piece of it and takes the host's own in its
//!   place.
//!
//! [`syntax`] is public because the server crate renders the same tables into its own responses,
//! and [`texts`] because it is where an edited text is checked. Nothing else needs to be.

pub mod syntax;

mod authz;
mod backend;
mod guidance;
mod protocol;
mod rpc;
mod session;
pub mod texts;
mod tools;
mod transport;

pub use authz::{McpAuthz, McpAuthzRef, McpCapability, McpUnrestricted, tool_capability};
pub use backend::{
    McpBackend, McpIndexSearchRequest, McpMetrics, McpSearchBounds, RateLimitVerdict, SortOrder,
    SortSpec, ToolCall, ToolError,
};
pub use protocol::{MCP_PROTOCOL_VERSION_HEADER, MCP_SESSION_ID_HEADER};
pub use session::McpShutdownHandle;
// The bounds the tool schemas advertise, and the check that enforces them. Public because the
// host applies the same rule to the window a search runs with, which is not always the
// argument a client sent — importing both is what keeps the advertised bound and the enforced
// one from becoming two spellings.
pub use tools::limits::{checked_array_limit, checked_search_window};
pub use tools::schema::{
    DEFAULT_ARRAY_LIMIT, DEFAULT_MAX_ARRAY_LIMIT, DEFAULT_MAX_FEDERATED_INDEXES,
    DEFAULT_MAX_SEARCH_LIMIT, MAX_VALUES_TOP,
};
pub use transport::{McpTransportConfig, mcp_router};
