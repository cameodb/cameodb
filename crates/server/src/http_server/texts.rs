//! `/_mcp/texts` — what an agent reads, listed, edited and put back (Z3).
//!
//! The texts are the MCP crate's by name ([`cameodb_mcp::texts`]); an edit is kept by
//! [`crate::system_store`] and applied on every node, as an index's descriptions are. The route
//! table asks for `node-admin`: a text reaches every caller of the node, whatever index its key
//! may read.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};

use crate::authz::Authz;
use crate::http_server::error::AppError;
use crate::http_server::tenants::{audited_json, if_match};
use crate::state::AppState;
use crate::system_store::{TextChange, TextError};

/// `PUT /_mcp/texts/{name}`: the new text, or the revision to put back.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TextBody {
    text: Option<String>,
    restore: Option<u64>,
}

/// `GET /_mcp/texts` — every text by name, which are edited, and the placeholders one may use.
pub(super) async fn list_texts_handler(State(state): State<AppState>) -> Json<JsonValue> {
    let placeholders: serde_json::Map<String, JsonValue> = cameodb_mcp::texts::PLACEHOLDERS
        .iter()
        .map(|(name, becomes)| (format!("{{{{{name}}}}}"), json!(becomes)))
        .collect();
    Json(json!({ "texts": state.texts.list(), "placeholders": placeholders }))
}

/// `GET /_mcp/texts/{name}` — the text sent now, the default it replaces, and what it was.
pub(super) async fn get_text_handler(
    Path(name): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<JsonValue>, AppError> {
    let detail = state.texts.get(&name).map_err(to_app_error)?;
    Ok(Json(serde_json::to_value(detail).unwrap_or_default()))
}

/// `PUT /_mcp/texts/{name}` — replace the text, or restore an earlier revision, on every node.
pub(super) async fn put_text_handler(
    Path(name): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    Json(body): Json<TextBody>,
) -> Result<Response, AppError> {
    let change = match (body.text, body.restore) {
        (Some(text), None) => TextChange::Set(text),
        (None, Some(revision)) => TextChange::Restore(revision),
        _ => {
            return Err(AppError::bad_request(
                "send either `text`, the new text, or `restore`, the revision to put back",
            ));
        }
    };
    change_text(state, name, change, if_match(&headers)?, authz).await
}

/// `DELETE /_mcp/texts/{name}` — send the default again, on every node. The edit stays in the
/// history, ready to be restored.
pub(super) async fn reset_text_handler(
    Path(name): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    change_text(state, name, TextChange::Reset, if_match(&headers)?, authz).await
}

async fn change_text(
    state: AppState,
    name: String,
    change: TextChange,
    if_match: Option<u64>,
    authz: Option<Extension<Authz>>,
) -> Result<Response, AppError> {
    let by = authz.and_then(|Extension(authz)| authz.key_id());
    let store = Arc::clone(&state.texts);
    let changed = name.clone();
    let (edit, warnings) =
        tokio::task::spawn_blocking(move || store.change(&changed, change, if_match, by))
            .await
            .map_err(|err| AppError::from(anyhow::anyhow!("the edit did not finish: {err}")))?
            .map_err(to_app_error)?;

    // Sent to the peers even when it changed nothing here: the same request again is how an
    // edit that missed a node is finished.
    let (nodes, missed) = match edit {
        None => (None, Vec::new()),
        Some(edit) => {
            let unasked = |err: String| {
                AppError::service_unavailable(format!(
                    "'{name}' is changed on this node, and the cluster could not be asked: {err}; \
                     send the same request again"
                ))
            };
            let targets = state
                .coordinator
                .ask(crate::cluster_coordinator::GetDeleteTargets)
                .await
                .map_err(|err| unasked(err.to_string()))?;
            let peers = state
                .coordinator
                .ask(crate::cluster_coordinator::GetBroadcastPeers)
                .await
                .map_err(|err| unasked(err.to_string()))?;
            let (nodes, missed) = crate::cluster_coordinator::send_text(targets, peers, edit).await;
            (Some(nodes), missed)
        }
    };

    let detail = state.texts.get(&name).map_err(to_app_error)?;
    let audited = format!("revision={}", detail.view.revision);
    let mut answer = serde_json::to_value(detail.view).unwrap_or_default();
    answer["warnings"] = json!(warnings);
    if let Some(nodes) = nodes {
        answer["nodes"] = json!(nodes);
    }
    if !missed.is_empty() {
        answer["missed"] = json!(missed);
    }
    Ok(audited_json(Json(answer), audited))
}

fn to_app_error(err: TextError) -> AppError {
    let message = err.to_string();
    match err {
        TextError::NotFound(_) => AppError::not_found("text_not_found", message),
        TextError::Refused(_) => AppError::bad_request(message),
        TextError::RevisionMismatch { .. } => {
            AppError::with_status(StatusCode::PRECONDITION_FAILED, message)
        }
        TextError::Io(err) => AppError::from(err),
    }
}
