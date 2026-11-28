//! The indexes themselves: their schemas, their configuration, and the list of them.

use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use tracing::info;

use crate::authz::Authz;
use crate::cluster_coordinator::OperationType;
use crate::http_server::error::AppError;
use crate::node::ClientOp;
use crate::state::AppState;
use storage::IndexSchema;

/// Validate an index name.
///
/// Rejects names that could escape the `shard_path/indices/` directory via path
/// traversal (`..`, `/`, `\`), empty names, names exceeding 255 bytes, and names
/// that don't start with an alphanumeric character. Called from the authorize
/// middleware on every route that carries an `{index}` segment, so the strict
/// check that `PUT /_config` always had is now the one every path gets.
pub(crate) fn validate_index_name(index: &str) -> Result<(), AppError> {
    if index.is_empty() {
        return Err(AppError::bad_request("index name must not be empty"));
    }
    if index.len() > 255 {
        return Err(AppError::bad_request(
            "index name must not exceed 255 characters",
        ));
    }
    if !index.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Err(AppError::bad_request(
            "index name must start with an alphanumeric character",
        ));
    }
    if index.contains("..") {
        return Err(AppError::bad_request("index name must not contain '..'"));
    }
    if index.contains('/') || index.contains('\\') {
        return Err(AppError::bad_request(
            "index name must not contain path separators",
        ));
    }
    if !index
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
    {
        return Err(AppError::bad_request(
            "index name contains invalid characters (allowed: a-z, A-Z, 0-9, _, -, .)",
        ));
    }
    Ok(())
}

/// Schema update request payload for maintenance API
#[derive(Debug, Deserialize)]
pub struct SchemaUpdatePayload {
    /// Map of field_name -> indexed (true/false)
    #[serde(default)]
    pub field_updates: std::collections::HashMap<String, bool>,
    /// The fields an unqualified term searches, in priority order. `[]` clears the declaration,
    /// so every text field is searched again; absent leaves it as it is.
    #[serde(default)]
    pub default_fields: Option<Vec<String>>,
}

/// Query parameters for `GET /api/{index}/_config`.
#[derive(Debug, Deserialize, Default)]
pub struct GetConfigQuery {
    /// A json field, or a path inside one, whose paths the read lists in place of the capped
    /// listing of every json field: `?paths_under=data.package`.
    #[serde(default)]
    pub paths_under: Option<String>,
}

/// Query parameters for the list indexes endpoint
#[derive(Debug, Deserialize, Default)]
pub struct ListIndexesQuery {
    /// Whether to include data size information (default: false)
    #[serde(default)]
    pub data_size: Option<bool>,
}

impl ListIndexesQuery {
    /// Helper to get the data_size flag with a default of false
    pub fn include_data_size(&self) -> bool {
        self.data_size.unwrap_or(false)
    }
}

/// Handler for listing all indexes across the cluster
///
/// Same filtering as [`list_indexes_handler`], and it has to reach further: the cluster
/// listing repeats every index name under each node it contacted.
pub(super) async fn list_cluster_indexes_handler(
    State(state): State<AppState>,
    Query(params): Query<ListIndexesQuery>,
    authz: Option<Extension<Authz>>,
) -> Result<Json<JsonValue>, AppError> {
    info!("List cluster indexes request");

    let client_op = ClientOp::ListClusterIndexes {
        include_data_size: params.include_data_size(),
    };

    let mut result = state
        .router
        .route_and_handle(client_op, None, OperationType::Read)
        .await
        .map_err(AppError::from_route)?;
    if let Some(Extension(authz)) = authz {
        crate::authz::filter_index_listing(&mut result, &authz);
    }
    Ok(Json(result))
}

/// Handler for creating/updating index configuration/schema
pub(super) async fn create_config_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<crate::authz::Authz>>,
    Json(body): Json<JsonValue>,
) -> Result<Json<JsonValue>, AppError> {
    validate_index_name(&index)?;
    // Read here rather than by the extractor, whose refusal of a declaration it cannot read is a
    // `422` in plain text: a field of the wrong shape, an unknown key in a ghost or an unknown
    // ghost function is a request to fix, answered `400` with the reason, as every other refusal
    // of a schema is.
    let mut schema: IndexSchema = serde_json::from_value(body)
        .map_err(|err| AppError::bad_request(format!("the schema could not be read: {err}")))?;

    // Ownership is decided by who is calling, never by what they sent. `tenant` is a
    // deserialized field, so a body can carry one — naming another tenant, or `null` to escape
    // a quota entirely. Overwritten here, before the op is built, so nothing downstream has to
    // wonder whether this value came from a key or from a request body. Whether it is then
    // *used* is the cluster's decision (`change_schema_cluster`): it keeps the existing stamp
    // on a re-declaration and takes this one only when the index is new to the cluster.
    schema.tenant = crate::http_server::tenant_of(authz);
    // Checked here rather than in the engine so that an over-long description is a 400 naming
    // the offender, instead of a write that half-succeeds across shards.
    schema
        .validate_descriptions()
        .map_err(AppError::bad_request)?;
    info!("Create config request - index: {}", index);

    // Decided once for the whole cluster and applied on every node — see
    // `change_schema_cluster`. The coordinator says who to reach and this task reaches them,
    // as a cluster-wide delete does.
    let targets = state
        .coordinator
        .ask(crate::cluster_coordinator::GetDeleteTargets)
        .await
        .map_err(|e| AppError::from(anyhow::anyhow!("Failed to reach the cluster: {}", e)))?;
    let status = state
        .coordinator
        .ask(crate::cluster_coordinator::GetStatus)
        .await
        .ok();
    let result = crate::cluster_coordinator::change_schema_cluster(targets, status, index, schema)
        .await
        .map_err(AppError::from_route)?;
    // A change the built index cannot take while it holds documents: refused, nothing written.
    if result.get("acknowledged").and_then(|v| v.as_bool()) == Some(false) {
        let reason = result
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("Schema change refused");
        return Err(AppError {
            error: anyhow::anyhow!("{}", reason),
            status: Some(StatusCode::CONFLICT),
            retry_after_secs: None,
            shed: false,
            quiet: false,
            code: None,
        });
    }
    Ok(Json(result))
}

/// Handler for retrieving index configuration/schema
pub(super) async fn get_config_handler(
    Path(index): Path<String>,
    Query(params): Query<GetConfigQuery>,
    State(state): State<AppState>,
) -> Result<Json<JsonValue>, AppError> {
    info!("Get config request - index: {}", index);

    let client_op = ClientOp::GetConfig {
        index,
        paths_under: params.paths_under,
    };

    let result = state
        .router
        .route_and_handle(client_op, None, OperationType::Read)
        .await
        .map_err(AppError::from_route)?;
    Ok(Json(result))
}

/// Handler for listing all available indexes
///
/// Filtered to the caller's scope: a key restricted to named indexes is already refused when
/// it addresses another one, so enumeration is the only way left to learn the names.
pub(super) async fn list_indexes_handler(
    State(state): State<AppState>,
    Query(params): Query<ListIndexesQuery>,
    authz: Option<Extension<Authz>>,
) -> Result<Json<JsonValue>, AppError> {
    info!("List indexes request");

    let client_op = ClientOp::ListIndexes {
        include_data_size: params.include_data_size(),
    };

    let mut result = state
        .router
        .route_and_handle(client_op, None, OperationType::Read)
        .await
        .map_err(AppError::from_route)?;
    if let Some(Extension(authz)) = authz {
        crate::authz::filter_index_listing(&mut result, &authz);
    }
    Ok(Json(result))
}

/// `PATCH /api/{index}/_schema`: fields' `indexed` flags and the default search fields.
///
/// The edit is made to the schema itself — never read out through the `GetConfig` response
/// shape and written back, which erased every property that shape does not carry,
/// `routing_field_name` among them — and applied on every node as one change at one version
/// (`patch_schema_cluster`).
pub(super) async fn update_schema_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    Json(payload): Json<SchemaUpdatePayload>,
) -> Result<Json<JsonValue>, AppError> {
    info!(
        index = %index,
        field_count = payload.field_updates.len(),
        "Schema update request"
    );

    if payload.field_updates.is_empty() && payload.default_fields.is_none() {
        return Err(AppError::bad_request(
            "Nothing to update. Provide `field_updates` as a map of field name to the desired \
             `indexed` flag, and/or `default_fields` as the list of fields an unqualified term \
             searches (`[]` to clear it).",
        ));
    }

    // Made to the schema the cluster holds and applied on every node, as `PUT /_config` is —
    // see `patch_schema_cluster`. The first edit is made to the schema found here; the change
    // confirms the cluster still holds it before anything is written.
    let found = state
        .router
        .route_and_handle(
            ClientOp::FindSchemaInCluster {
                index: index.clone(),
            },
            None,
            OperationType::Read,
        )
        .await
        .map_err(AppError::from_route)?;
    if found.is_null() {
        return Err(AppError::index_not_found(format!(
            "index '{}' does not exist",
            index
        )));
    }
    let base: IndexSchema = serde_json::from_value(found)
        .map_err(|e| AppError::from(anyhow::anyhow!("Failed to read the schema found: {e}")))?;
    let targets = state
        .coordinator
        .ask(crate::cluster_coordinator::GetDeleteTargets)
        .await
        .map_err(|e| AppError::from(anyhow::anyhow!("Failed to reach the cluster: {}", e)))?;
    let status = state
        .coordinator
        .ask(crate::cluster_coordinator::GetStatus)
        .await
        .ok();
    let edit = crate::cluster_coordinator::FieldEdit {
        field_updates: payload.field_updates.into_iter().collect(),
        default_fields: payload.default_fields,
    };
    let result = crate::cluster_coordinator::patch_schema_cluster(
        targets,
        status,
        index.clone(),
        base,
        edit,
    )
    .await
    .map_err(AppError::from_route)?;

    // A refusal is reported rather than raised, because which HTTP status it deserves is this
    // layer's question. Nothing was written in that case: an unknown field, or another change
    // holding the index — a flag that cannot take effect yet is applied and noted, not refused.
    if result.get("acknowledged").and_then(|v| v.as_bool()) == Some(false) {
        let reason = result
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("Schema update refused");
        return Err(AppError {
            error: anyhow::anyhow!("{}", reason),
            status: Some(StatusCode::CONFLICT),
            retry_after_secs: None,
            shed: false,
            quiet: false,
            code: None,
        });
    }

    info!(
        index = %index,
        updated_fields = ?result.get("updated_fields"),
        "Schema updated successfully"
    );

    Ok(Json(result))
}

/// Handler for deleting an index and all its data
pub(super) async fn delete_index_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    Query(params): Query<DeleteIndexParams>,
) -> Result<Json<JsonValue>, AppError> {
    info!(
        "Delete index request - index: {}, delete_schema: {:?}",
        index, params.delete_schema
    );

    // Require the index to exist before deleting. A name that was never created cannot have
    // passed `validate_index_name`, so this also rejects traversal attempts.
    //
    // **Asked of the cluster, not of this node.** The check used to be a local `GetConfig`,
    // which answers only for the schemas this node happens to hold — so deleting through a node
    // that did not hold the index answered `404` and the cluster-wide delete never ran, leaving
    // the index alive on every node that did hold it. Deleting it then meant finding those nodes
    // and asking each one.
    //
    // That was always wrong and is now ordinary rather than rare: a node holds a schema only if
    // a document routed to it or it adopted one from a peer, so "in the cluster, not on this
    // node" is the normal state of an index whose data landed elsewhere.
    //
    // Absent on *some* nodes is not absent: `DeleteIndexCluster` deletes where the index is and
    // no-ops where it is not, which is success. Only a name no node has is a `404`.
    //
    // `FindSchemaInCluster` asks that and nothing else: this node's store, then its peers only
    // if this node holds nothing, and no peers at all when clustering is off. The first version
    // of this check read the cluster catalogue instead, which gathers per-shard statistics and
    // a schema for every index on every node — the whole catalogue assembled to look up one
    // name, on a node that usually knew the answer without leaving the process. It also could
    // not tell "no node holds this" from "one node did not answer", and read the second as the
    // first: a `404` for an index that exists on a node that was briefly unreachable, followed
    // by no delete at all. That case now arrives here as an error and leaves as a `503`.
    let found = state
        .router
        .route_and_handle(
            ClientOp::FindSchemaInCluster {
                index: index.clone(),
            },
            None,
            OperationType::Read,
        )
        .await
        // Classified by the error's verdict rather than by reading its text for "not found",
        // which could not tell a missing index from a shard that failed to answer — and would
        // have told the caller their index was gone when the lookup itself broke.
        .map_err(AppError::from_route)?;

    // Worded for either mode. "not found on any node in the cluster" was accurate on a
    // clustered node and a puzzle on a standalone one, which has no cluster to have looked in;
    // and the reassurance it was carrying — that the whole cluster was canvassed, not just this
    // node — is already given by this not being a 503.
    if found.is_null() {
        return Err(AppError::index_not_found(format!(
            "index '{}' does not exist",
            index
        )));
    }

    // Use cluster coordinator for proper cluster-wide index deletion
    let delete_msg = crate::cluster_coordinator::DeleteIndexCluster {
        index: index.clone(),
        delete_schema: params.delete_schema.unwrap_or(false),
    };

    // The coordinator says who to reach and this task reaches them: the delete does not run
    // inside the coordinator's mailbox (see `delete_index_cluster`). A coordinator that does not
    // answer is a fault of this node.
    let targets = state
        .coordinator
        .ask(crate::cluster_coordinator::GetDeleteTargets)
        .await
        .map_err(|e| {
            AppError::from(anyhow::anyhow!(
                "Failed to delete index across cluster: {}",
                e
            ))
        })?;

    // Its own error when it produced one, classified by its verdict — so a delete that could
    // not reach every node answers `503` and invites the retry that will finish it, rather
    // than the `500` that says the request was hopeless.
    let result = crate::cluster_coordinator::delete_index_cluster(targets, delete_msg)
        .await
        .map_err(AppError::from_route)?;

    Ok(Json(result))
}

#[derive(Deserialize, Default)]
pub(super) struct DeleteIndexParams {
    delete_schema: Option<bool>,
}

#[cfg(test)]
mod index_name_validation_tests {
    use super::validate_index_name;

    #[test]
    fn valid_names() {
        assert!(validate_index_name("my-index").is_ok());
        assert!(validate_index_name("index_123").is_ok());
        assert!(validate_index_name("a").is_ok());
        assert!(validate_index_name("camelCase").is_ok());
        assert!(validate_index_name("dots.are.ok").is_ok());
    }

    #[test]
    fn rejects_empty() {
        assert!(validate_index_name("").is_err());
    }

    #[test]
    fn rejects_too_long() {
        let long = "a".repeat(256);
        assert!(validate_index_name(&long).is_err());
    }

    #[test]
    fn rejects_non_alphanumeric_start() {
        assert!(validate_index_name("_bad").is_err());
        assert!(validate_index_name("-bad").is_err());
        assert!(validate_index_name(".bad").is_err());
    }

    #[test]
    fn rejects_path_traversal() {
        assert!(validate_index_name("..").is_err());
        assert!(validate_index_name("../etc").is_err());
        assert!(validate_index_name("a..b").is_err());
        assert!(validate_index_name("..%2f..%2fetc").is_err());
    }

    #[test]
    fn rejects_path_separators() {
        assert!(validate_index_name("a/b").is_err());
        assert!(validate_index_name("a\\b").is_err());
        assert!(validate_index_name("/etc").is_err());
    }

    #[test]
    fn rejects_special_chars() {
        assert!(validate_index_name("a b").is_err());
        assert!(validate_index_name("a;b").is_err());
        assert!(validate_index_name("a&b").is_err());
        assert!(validate_index_name("a|b").is_err());
    }
}
