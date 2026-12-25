//! `/_mcp/shapes` — what an index answers over MCP to a call that does not say, set for all
//! indexes and for one where it differs (Z4).
//!
//! The settings and how they combine are [`crate::answer_shapes`]'s; they are kept and applied on
//! every node as the MCP texts are, and changed under the same `node-admin`.

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::HeaderMap,
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};

use crate::answer_shapes::{AnswerShape, EVERY_INDEX};
use crate::authz::Authz;
use crate::http_server::body::ApiJson;
use crate::http_server::error::AppError;
use crate::http_server::tenants::{audited_json, if_match};
use crate::http_server::texts::change_everywhere;
use crate::state::AppState;
use crate::system_store::{Change, Kind};

/// `PUT /_mcp/shapes/{index}`: the whole shape, or the revision to put back.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ShapeBody {
    /// Read by hand, so that a misspelled setting is refused by its name.
    shape: Option<JsonValue>,
    restore: Option<u64>,
}

/// `GET /_mcp/shapes` — every shape that is set, and what holds where neither the index nor `*`
/// sets anything: whole documents and whole strings otherwise.
pub(super) async fn list_shapes_handler(State(state): State<AppState>) -> Json<JsonValue> {
    Json(json!({
        "shapes": state.system_store.list_shapes(),
        "defaults": { "limit": state.router.default_search_limit(), "hints": true },
    }))
}

/// `GET /_mcp/shapes/{index}` — what is set for the index, or for all with `*`, what is in
/// effect on it, and what it was.
pub(super) async fn get_shape_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<JsonValue>, AppError> {
    named(&index)?;
    let detail = state.system_store.shape(&index);
    // Asked on a read too: the index's fields may have changed since the shape was set.
    let warnings = crate::mcp::shape_warnings(&state, &index, &detail.view.shape).await;
    let mut answer = serde_json::to_value(detail).unwrap_or_default();
    answer["warnings"] = json!(warnings);
    Ok(Json(answer))
}

/// `PUT /_mcp/shapes/{index}` — replace the shape, or restore an earlier revision, on every node.
pub(super) async fn put_shape_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<ShapeBody>,
) -> Result<Response, AppError> {
    named(&index)?;
    let change = match (body.shape, body.restore) {
        (Some(shape), None) => {
            let shape: AnswerShape = serde_json::from_value(shape)
                .map_err(|err| AppError::bad_request(format!("`shape`: {err}")))?;
            let most = state.max_search_limit;
            if let Some(limit) = shape.limit
                && limit > most
            {
                return Err(AppError::bad_request(format!(
                    "`limit` is {limit}, and this node returns at most {most} hits \
                     ([security.limits] max_search_limit)"
                )));
            }
            Change::Set(shape.to_record())
        }
        (None, Some(revision)) => Change::Restore(revision),
        _ => {
            return Err(AppError::bad_request(
                "send either `shape`, the settings, or `restore`, the revision to put back",
            ));
        }
    };
    change_shape(state, index, change, if_match(&headers)?, authz).await
}

/// `DELETE /_mcp/shapes/{index}` — set nothing for the index, on every node. What was set stays
/// in the history.
pub(super) async fn reset_shape_handler(
    Path(index): Path<String>,
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    named(&index)?;
    change_shape(state, index, Change::Reset, if_match(&headers)?, authz).await
}

async fn change_shape(
    state: AppState,
    index: String,
    change: Change,
    if_match: Option<u64>,
    authz: Option<Extension<Authz>>,
) -> Result<Response, AppError> {
    let mut changed =
        change_everywhere(&state, Kind::AnswerShapes, &index, change, if_match, authz).await?;
    let detail = state.system_store.shape(&index);
    changed
        .warnings
        .extend(crate::mcp::shape_warnings(&state, &index, &detail.view.shape).await);
    let audited = format!("revision={}", detail.view.revision);
    let mut answer = serde_json::to_value(detail.view).unwrap_or_default();
    answer["in_effect"] = serde_json::to_value(detail.in_effect).unwrap_or_default();
    Ok(audited_json(Json(changed.told(answer)), audited))
}

/// Refuse a name no index could have, which would otherwise read as one with nothing set.
fn named(index: &str) -> Result<(), AppError> {
    if index == EVERY_INDEX {
        return Ok(());
    }
    crate::http_server::catalogue::validate_index_name(index)
}
