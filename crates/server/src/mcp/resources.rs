//! The `cameodb://` resource URIs, which are the browsing form of the same catalogue.

use cameodb_mcp::{McpAuthzRef, ToolError};
use futures::future::BoxFuture;
use serde_json::Value as JsonValue;

use crate::mcp::discovery::{describe_index, index_stats, list_indexes};
use crate::state::AppState;

/// The home of the full query syntax reference (ROADMAP A2): one resource, where every client
/// that reads resources finds it. `validate_query` with no arguments returns the same document
/// for a client that does not.
pub(super) const SYNTAX_URI: &str = "cameodb://syntax";

fn resource_descriptor(uri: String, name: String, description: String) -> JsonValue {
    serde_json::json!({
        "uri": uri,
        "name": name,
        "description": description,
        "mimeType": "application/json",
    })
}

pub(super) fn list_resources(
    state: AppState,
    authz: McpAuthzRef,
) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
    Box::pin(async move {
        // Every per-index resource URI below is derived from this listing, so a scoped
        // caller is never handed a URI it would be refused for.
        let listing = list_indexes(state.clone(), authz).await?;
        let indexes = listing
            .get("indexes")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();

        let mut resources = vec![
            resource_descriptor(
                SYNTAX_URI.to_string(),
                "CameoDB Query Syntax".to_string(),
                "The full query syntax reference: operators, the operator-by-field-type matrix, \
                 tokenizers, sorting, metrics, grep and the inline modifiers."
                    .to_string(),
            ),
            resource_descriptor(
                "cameodb://indexes".to_string(),
                "CameoDB Index Catalog".to_string(),
                "Every CameoDB index, with its description, document count and field names. \
                 Per-index schema is at cameodb://indexes/{index}."
                    .to_string(),
            ),
        ];

        for item in indexes {
            let index_name = item
                .get("index")
                .and_then(|value| value.as_str())
                .ok_or_else(|| ToolError::internal("Index entry missing index name"))?
                .to_string();

            resources.push(resource_descriptor(
                format!("cameodb://indexes/{index_name}"),
                format!("Index {index_name}"),
                format!("Metadata resource for CameoDB index '{index_name}'."),
            ));
            resources.push(resource_descriptor(
                format!("cameodb://indexes/{index_name}/schema"),
                format!("Index {index_name} Schema"),
                format!("Schema resource for CameoDB index '{index_name}'."),
            ));
            resources.push(resource_descriptor(
                format!("cameodb://indexes/{index_name}/stats"),
                format!("Index {index_name} Statistics"),
                format!("Statistics resource for CameoDB index '{index_name}'."),
            ));
        }

        Ok(JsonValue::Array(resources))
    })
}

/// A resource URI names an index, so this is the one place the mcp crate cannot check
/// the scope for us: only the host knows that `cameodb://indexes/payroll/schema` is a
/// read of `payroll`.
pub(super) fn read_resource(
    state: AppState,
    uri: String,
    authz: McpAuthzRef,
) -> BoxFuture<'static, Result<JsonValue, ToolError>> {
    Box::pin(async move {
        // The reference names no index, so no scope applies: every caller may read it.
        if uri == SYNTAX_URI {
            return Ok(cameodb_mcp::syntax::reference_json());
        }
        if uri == "cameodb://indexes" {
            return list_indexes(state.clone(), authz).await;
        }

        let resource = uri
            .strip_prefix("cameodb://indexes/")
            .ok_or_else(|| ToolError::caller(format!("Unsupported resource URI: {uri}")))?;

        let index_name = resource
            .strip_suffix("/schema")
            .or_else(|| resource.strip_suffix("/stats"))
            .unwrap_or(resource);
        if !authz.allows_index(index_name) {
            return Err(ToolError::caller(format!(
                "this key is not permitted on index '{index_name}'"
            )));
        }

        if let Some(index_name) = resource.strip_suffix("/schema") {
            // This asked for a `schema` key that `describe_index` had already removed, so the
            // resource answered `null` for every index while still paying for the lookup. The
            // description carries the fields directly now, and the schema is what they are.
            let details = describe_index(state.clone(), index_name.to_string(), None, None).await?;
            // `field_defaults` travels with `fields`: a field leaves off a flag at its default,
            // so the fields alone would read as having no flags at all.
            return Ok(serde_json::json!({
                "name": details.get("name").cloned().unwrap_or(JsonValue::Null),
                "description": details.get("description").cloned().unwrap_or(JsonValue::Null),
                "field_count": details.get("field_count").cloned().unwrap_or(JsonValue::Null),
                "field_defaults": details.get("field_defaults").cloned().unwrap_or(JsonValue::Null),
                "fields": details.get("fields").cloned().unwrap_or(JsonValue::Array(Vec::new())),
                "query_hints": details
                    .get("query_hints")
                    .cloned()
                    .unwrap_or(JsonValue::Null),
            }));
        }

        if let Some(index_name) = resource.strip_suffix("/stats") {
            return index_stats(state.clone(), Some(index_name.to_string()), authz).await;
        }

        describe_index(state.clone(), resource.to_string(), None, None).await
    })
}
