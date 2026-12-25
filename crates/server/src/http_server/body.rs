//! A request's JSON body, refused as everything else is.

use axum::{
    Json,
    extract::{FromRequest, Request},
    http::StatusCode,
};
use serde::de::DeserializeOwned;

use crate::http_server::error::AppError;

/// `T` read from the body, or the reason it could not be, as the JSON every refusal is: `400` for a
/// body that is not JSON or not a `T`, which Axum's own extractor tells apart as `400` and `422`,
/// in plain text.
pub(super) struct ApiJson<T>(pub(super) T);

impl<S, T> FromRequest<S> for ApiJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned,
{
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::from_request(req, state).await {
            Ok(Json(body)) => Ok(Self(body)),
            Err(refused) => {
                let status = match refused.status() {
                    StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
                    status => status,
                };
                Err(AppError::with_status(status, refused.body_text()))
            }
        }
    }
}
