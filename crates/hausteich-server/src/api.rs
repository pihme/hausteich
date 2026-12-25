//! REST endpoint handlers for registrations and the certificate fingerprint.

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::storage::StorageError;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub(super) struct RegisterBody {
    pub name: String,
    pub sources: Vec<ProposedSourceBody>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ProposedSourceBody {
    pub name: String,
    pub kind: String,
}

#[derive(Debug, Serialize)]
struct RegisterResponse {
    registration_id: String,
    secret: String,
}

#[derive(Debug, Serialize)]
struct PendingResponse {
    status: &'static str,
}

pub(super) async fn register(
    State(state): State<AppState>,
    Json(body): Json<RegisterBody>,
) -> Response {
    let sources: Vec<_> = body
        .sources
        .into_iter()
        .map(|source| crate::storage::ProposedSource {
            name: source.name,
            kind: source.kind,
        })
        .collect();
    match state.storage.register(&body.name, &sources) {
        Ok(created) => (
            StatusCode::CREATED,
            Json(RegisterResponse {
                registration_id: created.registration_id,
                secret: created.secret,
            }),
        )
            .into_response(),
        Err(err) => storage_error_response(err),
    }
}

pub(super) async fn poll(
    State(state): State<AppState>,
    Path(registration_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(secret) = bearer_token(&headers) else {
        return unauthorized();
    };
    match state.storage.poll(&registration_id, secret) {
        Ok(crate::storage::RegistrationAnswer::Pending) => {
            (StatusCode::OK, Json(PendingResponse { status: "pending" })).into_response()
        }
        Ok(crate::storage::RegistrationAnswer::Approved(sources)) => {
            let sources: Vec<_> = sources
                .into_iter()
                .map(|source| {
                    json!({
                        "id": source.id,
                        "name": source.name,
                        "kind": source.kind,
                        "token": source.token,
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({"status": "approved", "sources": sources})),
            )
                .into_response()
        }
        Ok(crate::storage::RegistrationAnswer::Denied) => {
            (StatusCode::OK, Json(json!({"status": "denied"}))).into_response()
        }
        Err(err) => storage_error_response(err),
    }
}

pub(super) async fn tls_fingerprint(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({ "sha256": state.fingerprint }))
}

pub(super) async fn put_item_placeholder(
    State(state): State<AppState>,
    Path((source_id, _item_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = bearer_token(&headers) else {
        return unauthorized_with("missing or invalid source token");
    };
    match state.storage.authorize_source(&source_id, token) {
        Ok(()) => (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({
                "error": "item intake is not implemented in this change; the source token was accepted"
            })),
        )
            .into_response(),
        Err(StorageError::Unauthorized) => unauthorized_with("missing or invalid source token"),
        Err(StorageError::Forbidden) => (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "source token does not belong to this source"})),
        )
            .into_response(),
        Err(err) => storage_error_response(err),
    }
}

pub(super) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

pub(super) fn unauthorized() -> Response {
    unauthorized_with("missing or invalid registration secret")
}

pub(super) fn unauthorized_with(message: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
        Json(json!({"error": message})),
    )
        .into_response()
}

pub(super) fn storage_error_response(err: StorageError) -> Response {
    match err {
        StorageError::NotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "registration not found"})),
        )
            .into_response(),
        StorageError::Unauthorized => unauthorized(),
        StorageError::Forbidden => (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "source token does not belong to this source"})),
        )
            .into_response(),
        StorageError::Conflict => (
            StatusCode::CONFLICT,
            Json(json!({"error": "registration is not pending"})),
        )
            .into_response(),
        StorageError::Validation(message) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": message})),
        )
            .into_response(),
        other => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": other.to_string()})),
        )
            .into_response(),
    }
}
