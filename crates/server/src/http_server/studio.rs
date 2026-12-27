//! CameoDB Studio, the browser workbench, and the Console, where the node is managed: two pages
//! served by the node they show (ROADMAP Z5, Z8).
//!
//! The files are compiled in ([`crate::studio_files`]), so a node carries its pages with it and
//! they cannot be of another version. They are public: they are the same on every node and say
//! nothing about this one. What a page shows it asks of the ordinary API, from the browser, with
//! the key its user pastes, and is refused what that key is refused.
//!
//! An admin may put files of their own in place of Studio's, through `/_studio/files`, on every
//! node. The Console's are always the compiled-in ones: it is the way back in when a change broke
//! Studio. It is a folder beside `/studio/`, since a page finds its node one folder up.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Deserialize;
use serde_json::{Value as JsonValue, json};
use xxhash_rust::xxh3::xxh3_64;

use crate::authz::Authz;
use crate::http_server::body::ApiJson;
use crate::http_server::error::AppError;
use crate::http_server::routes::fallback_handler;
use crate::http_server::tenants::{audited_json, if_match};
use crate::http_server::texts::change_everywhere;
use crate::state::AppState;
use crate::studio_files::{self, File, INDEX, Kept, Off, RECORD};
use crate::system_store::{Change, Kind};

/// Scripts, styles, fonts and requests from this node alone, nothing inline, and no frame around
/// it: a document's text that got past the page's escaping would still find nothing to run it.
/// Not among the files, so a changed Studio is held to it as well.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                      font-src 'self'; connect-src 'self'; form-action 'none'; \
                      frame-ancestors 'none'; base-uri 'none'";

/// `/` and `/studio`: to the page. A relative address, so it holds behind a proxy that serves the
/// node under a path of its own.
pub(super) async fn to_studio_handler() -> Response {
    redirect("studio/")
}

/// `/console`, and `/` where Studio is off.
pub(super) async fn to_console_handler() -> Response {
    redirect("console/")
}

fn redirect(to: &'static str) -> Response {
    (StatusCode::TEMPORARY_REDIRECT, [(header::LOCATION, to)]).into_response()
}

pub(super) async fn studio_page_handler(
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    answer(standing(&state, INDEX), uri, &headers).await
}

pub(super) async fn studio_file_handler(
    Path(name): Path<String>,
    State(state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    answer(standing(&state, &name), uri, &headers).await
}

pub(super) async fn console_page_handler(uri: Uri, headers: HeaderMap) -> Response {
    answer(studio_files::console(INDEX), uri, &headers).await
}

pub(super) async fn console_file_handler(
    Path(name): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    answer(studio_files::console(&name), uri, &headers).await
}

/// The file `name` as it stands: the changed one where there is one and the set is served.
fn standing(state: &AppState, name: &str) -> Option<File> {
    let changed = state.system_store.changed_studio();
    changed
        .as_ref()
        .as_ref()
        .filter(|set| set.off(asks_for_keys(state)).is_none())
        .and_then(|set| set.file(name).cloned())
        .or_else(|| studio_files::built_in(name))
}

/// Read for each request: keys can be turned on while the node runs.
fn asks_for_keys(state: &AppState) -> bool {
    state.keyring.current().enabled()
}

async fn answer(file: Option<File>, uri: Uri, headers: &HeaderMap) -> Response {
    match file {
        Some(file) => serve(file, headers),
        None => fallback_handler(uri).await.into_response(),
    }
}

fn serve(file: File, request: &HeaderMap) -> Response {
    // From its content: a new build's file is fetched, the same one is not. Weak, since the
    // response may be compressed on its way out.
    let tag = HeaderValue::from_str(&format!("W/\"{:016x}\"", xxh3_64(&file.body)))
        .expect("hex in quotes is a header value");
    let known = request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.trim().as_bytes() == tag.as_bytes());

    let mut response = if known {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, file.content_type)], file.body).into_response()
    };
    let headers = response.headers_mut();
    headers.insert(header::ETAG, tag);
    for (name, value) in [
        // Kept, and asked about each time: an upgraded node is never shown by its old page.
        (header::CACHE_CONTROL, "no-cache"),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// `GET /_studio/files`: whether to send what the files hold, and which ones.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FilesQuery {
    content: Option<Which>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Which {
    /// The changed files, served or not, and the compiled-in ones beside them.
    Changed,
    /// The compiled-in files alone.
    BuiltIn,
}

/// What a file holds, in JSON: text as it is, anything else in base64.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Content {
    Text(String),
    Base64 { base64: String },
}

impl Content {
    fn bytes(self, name: &str) -> Result<Vec<u8>, AppError> {
        match self {
            Self::Text(text) => Ok(text.into_bytes()),
            Self::Base64 { base64 } => BASE64
                .decode(base64)
                .map_err(|err| AppError::bad_request(format!("'{name}' is not base64: {err}"))),
        }
    }

    fn json(name: &str, body: &[u8]) -> JsonValue {
        match std::str::from_utf8(body) {
            Ok(text) if studio_files::is_text(name) => json!(text),
            _ => json!({ "base64": BASE64.encode(body) }),
        }
    }
}

/// `PUT /_studio/files`: all the files that are to be other than the compiled-in ones, or the
/// revision to put back, or that the ones kept are to be served.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FilesBody {
    files: Option<BTreeMap<String, Content>>,
    /// The compiled-in files they were made from, as `GET` told it.
    fingerprint: Option<String>,
    restore: Option<u64>,
    #[serde(default)]
    accept: bool,
}

/// `GET /_studio/files` — Studio's files, which are changed, whether those are served, and what
/// was changed before.
pub(super) async fn list_files_handler(
    State(state): State<AppState>,
    Query(query): Query<FilesQuery>,
) -> Json<JsonValue> {
    Json(files_view(&state, query.content))
}

/// `PUT /_studio/files` — replace the changed files, restore an earlier set, or accept the one
/// kept, on every node.
pub(super) async fn put_files_handler(
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<FilesBody>,
) -> Result<Response, AppError> {
    let change = match (body.files, body.restore, body.accept) {
        (Some(files), None, false) => {
            if let Some(theirs) = body.fingerprint
                && theirs != studio_files::fingerprint()
            {
                return Err(AppError::with_status(
                    StatusCode::CONFLICT,
                    "these files were made from another version of Studio than this node's: take \
                     its own (`cameodb studio pull <folder> --built-in`) and put your changes into \
                     them",
                ));
            }
            let files = files
                .into_iter()
                .map(|(name, content)| content.bytes(&name).map(|bytes| (name, bytes)))
                .collect::<Result<_, _>>()?;
            let kept = studio_files::kept(files).map_err(AppError::bad_request)?;
            if kept.is_empty() {
                Change::Reset
            } else {
                Change::Set(serde_json::to_string(&kept).unwrap_or_default())
            }
        }
        (None, Some(revision), false) => Change::Restore(revision),
        (None, None, true) => Change::Accept,
        _ => {
            return Err(AppError::bad_request(
                "send one of `files`, the changed files, `restore`, the revision to put back, and \
                 `accept`, to serve the ones kept",
            ));
        }
    };
    change_files(state, change, if_match(&headers)?, authz).await
}

/// `DELETE /_studio/files` — the compiled-in files again, on every node. The changed ones stay in
/// the history.
pub(super) async fn reset_files_handler(
    State(state): State<AppState>,
    authz: Option<Extension<Authz>>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    change_files(state, Change::Reset, if_match(&headers)?, authz).await
}

async fn change_files(
    state: AppState,
    change: Change,
    if_match: Option<u64>,
    authz: Option<Extension<Authz>>,
) -> Result<Response, AppError> {
    let changed = change_everywhere(&state, Kind::Studio, RECORD, change, if_match, authz).await?;
    let view = files_view(&state, None);
    let audited = format!("revision={}", view["revision"]);
    Ok(audited_json(Json(changed.told(view)), audited))
}

fn files_view(state: &AppState, content: Option<Which>) -> JsonValue {
    let edit = state.system_store.studio_edit();
    let changed = state.system_store.changed_studio();
    let changed = changed.as_ref().as_ref();
    // As they are kept, so a set this build cannot serve is shown and can be taken out.
    let kept: Kept = edit
        .as_ref()
        .filter(|_| content != Some(Which::BuiltIn))
        .and_then(|edit| serde_json::from_str(edit.text.as_deref()?).ok())
        .unwrap_or_default();

    let mut files: BTreeMap<&str, JsonValue> = BTreeMap::new();
    for name in studio_files::built_in_names() {
        files.insert(
            name,
            json!({"name": name, "built_in": true, "changed": false}),
        );
    }
    for name in kept.keys() {
        let built_in = files.contains_key(name.as_str());
        files.insert(
            name,
            json!({"name": name, "built_in": built_in, "changed": true}),
        );
    }
    for (name, view) in &mut files {
        let body = match kept.get(*name) {
            Some(kept) => studio_files::body_of(name, kept),
            None => studio_files::built_in(name).map(|file| file.body.to_vec()),
        };
        let body = body.unwrap_or_default();
        view["bytes"] = json!(body.len());
        if content.is_some() {
            view["content"] = Content::json(name, &body);
        }
    }

    let mut answer = json!({
        "revision": edit.as_ref().map_or(0, |edit| edit.revision),
        "fingerprint": studio_files::fingerprint(),
        "max_bytes": studio_files::MAX_BYTES,
        "files": files.into_values().collect::<Vec<_>>(),
        "history": edit.iter().flat_map(|edit| &edit.history).map(|past| json!({
            "revision": past.revision,
            "files": past.text.as_deref().map(studio_files::names_of).unwrap_or_default(),
            "edited_at": past.edited_at,
            "edited_by": past.edited_by,
        })).collect::<Vec<_>>(),
    });
    if let Some(edit) = &edit {
        answer["edited_at"] = json!(edit.edited_at);
        if let Some(by) = &edit.edited_by {
            answer["edited_by"] = json!(by);
        }
    }
    if let Some(set) = changed {
        if let Some(made_over) = set.made_over() {
            answer["made_over"] = json!(made_over);
        }
        let off = set.off(asks_for_keys(state));
        answer["served"] = json!(off.is_none());
        if let Some(off) = off {
            answer["why_not"] = json!(match off {
                Off::Upgraded => "upgraded",
                Off::MadeWithoutKey => "made_without_key",
                Off::Problem(_) => "problem",
            });
            answer["problem"] = json!(off.to_string());
        }
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_the_browser_has_is_not_sent_again() {
        let file = |name| studio_files::built_in(name).expect("a file");
        let fresh = serve(file("studio.js"), &HeaderMap::new());
        assert_eq!(fresh.status(), StatusCode::OK);
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, fresh.headers()[header::ETAG].clone());
        let again = serve(file("studio.js"), &headers);
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            serve(file("studio.css"), &headers).status(),
            StatusCode::OK,
            "another file's tag"
        );
    }
}
