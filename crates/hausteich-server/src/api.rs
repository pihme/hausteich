//! REST endpoint handlers for registrations, items, fetches and search.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::oneshot;

use crate::fetch::{FetchOutcome, FetchTask, OnlineGuard, FETCH_RESULT_MEDIA_TYPE};
use crate::search::{SearchError, SearchFilters, SearchRequest};
use crate::storage::{
    ItemInput, ItemPatch, ItemSummary, PutItemOutcome, SearchHit, StorageError, StoredItem,
    DEFAULT_ITEM_LIST_LIMIT, MAX_ITEM_LIST_LIMIT,
};
use crate::AppState;

const RETRY_AFTER_SECONDS: u32 = 30;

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
    let name = body.name;
    let storage = state.storage.clone();
    match run_storage(move || storage.register(&name, &sources)).await {
        Ok(created) => (
            StatusCode::CREATED,
            Json(RegisterResponse {
                registration_id: created.registration_id,
                secret: created.secret,
            }),
        )
            .into_response(),
        Err(response) => response,
    }
}

pub(super) async fn poll(
    State(state): State<AppState>,
    Path(registration_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(secret) = bearer_token(&headers).map(str::to_string) else {
        record_failed_auth(&state).await;
        return unauthorized();
    };
    let storage = state.storage.clone();
    let result = tokio::task::spawn_blocking(move || storage.poll(&registration_id, &secret)).await;
    match result {
        Ok(Ok(crate::storage::RegistrationAnswer::Pending)) => {
            (StatusCode::OK, Json(PendingResponse { status: "pending" })).into_response()
        }
        Ok(Ok(crate::storage::RegistrationAnswer::Approved(sources))) => {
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
        Ok(Ok(crate::storage::RegistrationAnswer::Denied)) => {
            (StatusCode::OK, Json(json!({"status": "denied"}))).into_response()
        }
        Ok(Err(err)) => {
            if matches!(err, StorageError::Unauthorized) {
                record_failed_auth(&state).await;
            }
            storage_error_response(err)
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("storage task failed: {err}")})),
        )
            .into_response(),
    }
}

pub(super) async fn tls_fingerprint(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({ "sha256": state.fingerprint }))
}

pub(super) async fn put_item(
    State(state): State<AppState>,
    Path((source_id, item_id)): Path<(String, String)>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let token = bearer_token(&headers).map(str::to_string);
    if let Err(response) = authorize_source_or_record(&state, &source_id, token).await {
        return response;
    }
    let payload = match payload {
        Ok(Json(value)) => value,
        Err(rejection) => {
            return (
                rejection.status(),
                Json(json!({"error": rejection.body_text()})),
            )
                .into_response();
        }
    };
    let input = match parse_item_input(payload) {
        Ok(input) => input,
        Err(message) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": message})),
            )
                .into_response();
        }
    };
    let storage = state.storage.clone();
    match run_storage(move || storage.put_item(&source_id, &item_id, input)).await {
        Ok(outcome) => {
            let (status, item) = match outcome {
                PutItemOutcome::Created(item) => (StatusCode::CREATED, item),
                PutItemOutcome::Updated(item) => (StatusCode::OK, item),
                PutItemOutcome::Refreshed(item) => (StatusCode::OK, *item),
                PutItemOutcome::Unchanged(item) => (StatusCode::OK, item),
            };
            (status, Json(item_json(&item, true))).into_response()
        }
        Err(response) => response,
    }
}

/// Applies a partial update to one stored item. The body is any subset of the
/// delivery attributes; absent attributes keep their stored values.
pub(super) async fn patch_item(
    State(state): State<AppState>,
    Path((source_id, item_id)): Path<(String, String)>,
    headers: HeaderMap,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let token = bearer_token(&headers).map(str::to_string);
    if let Err(response) = authorize_source_or_record(&state, &source_id, token).await {
        return response;
    }
    let payload = match payload {
        Ok(Json(value)) => value,
        Err(rejection) => {
            return (
                rejection.status(),
                Json(json!({"error": rejection.body_text()})),
            )
                .into_response();
        }
    };
    let patch = match parse_item_patch(payload) {
        Ok(patch) => patch,
        Err(message) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error": message})),
            )
                .into_response();
        }
    };
    let storage = state.storage.clone();
    match run_storage(move || storage.patch_item(&source_id, &item_id, patch)).await {
        Ok(item) => (StatusCode::OK, Json(item_json(&item, true))).into_response(),
        Err(response) => response,
    }
}

pub(super) async fn get_item(
    State(state): State<AppState>,
    Path((source_id, item_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = verify_read_token(&state, &source_id, &headers).await {
        return response;
    }
    let storage = state.storage.clone();
    match run_storage(move || storage.get_item(&source_id, &item_id)).await {
        Ok(item) => (StatusCode::OK, Json(item_json(&item, true))).into_response(),
        Err(response) => response,
    }
}

pub(super) async fn get_copies(
    State(state): State<AppState>,
    Path((source_id, item_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = verify_read_token(&state, &source_id, &headers).await {
        return response;
    }
    let storage = state.storage.clone();
    match run_storage(move || storage.item_copies(&source_id, &item_id)).await {
        Ok(copies) => {
            let items: Vec<Value> = copies
                .iter()
                .map(|copy| {
                    let mut object = Map::new();
                    object.insert("source".to_string(), json!(copy.source));
                    object.insert("kind".to_string(), json!(copy.kind));
                    object.insert("id".to_string(), json!(copy.id));
                    insert_optional(&mut object, "title", &copy.title);
                    insert_optional(&mut object, "locator", &copy.locator);
                    insert_optional(&mut object, "parent", &copy.parent);
                    Value::Object(object)
                })
                .collect();
            (StatusCode::OK, Json(json!({"items": items}))).into_response()
        }
        Err(response) => response,
    }
}

/// Long-poll held open by a Rinnsal for one source. While it is open the
/// source is online; yielding the task or dropping the body ends the call.
struct LongPollStream {
    rx: oneshot::Receiver<FetchTask>,
    guard: Option<OnlineGuard>,
    done: bool,
}

impl Stream for LongPollStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.done {
            return Poll::Ready(None);
        }
        match Pin::new(&mut self.rx).poll(cx) {
            Poll::Ready(Ok(task)) => {
                self.done = true;
                // The long-poll answers and ends now; the source is offline
                // until the Rinnsal opens its next call.
                self.guard.take();
                match serde_json::to_vec(&task) {
                    Ok(bytes) => Poll::Ready(Some(Ok(Bytes::from(bytes)))),
                    Err(_) => Poll::Ready(None),
                }
            }
            Poll::Ready(Err(_)) => {
                self.done = true;
                self.guard.take();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

pub(super) async fn get_fetches(
    State(state): State<AppState>,
    Path(source_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let token = bearer_token(&headers).map(str::to_string);
    if let Err(response) = authorize_source_or_record(&state, &source_id, token).await {
        return response;
    }
    let fetches = state.fetches.clone();
    let poll_source = source_id;
    let (rx, guard) = match run_storage(move || fetches.register_long_poll(&poll_source)).await {
        Ok(registered) => registered,
        Err(response) => return response,
    };
    let stream = LongPollStream {
        rx,
        guard: Some(guard),
        done: false,
    };
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = StatusCode::OK;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

#[derive(Debug, Deserialize)]
struct FetchResultBody {
    status: String,
    #[serde(default)]
    size: Option<u64>,
}

pub(super) async fn put_fetch(
    State(state): State<AppState>,
    Path((source_id, fetch_id)): Path<(String, String)>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let headers = parts.headers;
    let token = bearer_token(&headers).map(str::to_string);
    if let Err(response) = authorize_source_or_record(&state, &source_id, token).await {
        return response;
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let Some(content_type) = content_type else {
        return validation_response("fetch PUT requires a Content-Type media type");
    };
    let essence = content_type
        .split(';')
        .next()
        .unwrap_or(&content_type)
        .trim()
        .to_ascii_lowercase();

    if essence == FETCH_RESULT_MEDIA_TYPE {
        let bytes = match axum::body::to_bytes(body, 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(_) => return validation_response("fetch result body is too large"),
        };
        let result: FetchResultBody = match serde_json::from_slice(&bytes) {
            Ok(result) => result,
            Err(err) => return validation_response(&format!("invalid fetch result JSON: {err}")),
        };
        let outcome = match result.status.as_str() {
            "gone" => FetchOutcome::Gone,
            "too_large" => FetchOutcome::TooLarge { size: result.size },
            other => {
                return validation_response(&format!(
                    "unknown fetch result status {other:?}; expected gone or too_large"
                ))
            }
        };
        let fetches = state.fetches.clone();
        let fetch_source = source_id.clone();
        let fetch = fetch_id.clone();
        return match run_storage(move || fetches.complete_fetch(&fetch_source, &fetch, outcome))
            .await
        {
            Ok(()) => StatusCode::NO_CONTENT.into_response(),
            Err(response) => response,
        };
    }

    let max = state.fetches.max_original_bytes;
    let bytes = match axum::body::to_bytes(body, max.saturating_add(1)).await {
        Ok(bytes) => bytes,
        Err(_) => {
            let size = headers
                .get(header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok());
            return finish_fetch_too_large(&state, &source_id, &fetch_id, size).await;
        }
    };
    if bytes.len() > max {
        return finish_fetch_too_large(&state, &source_id, &fetch_id, Some(bytes.len() as u64))
            .await;
    }

    let fetches = state.fetches.clone();
    let fetch_source = source_id;
    let fetch = fetch_id;
    match run_storage(move || {
        fetches.complete_fetch(
            &fetch_source,
            &fetch,
            FetchOutcome::Original {
                media_type: content_type,
                bytes: bytes.to_vec(),
            },
        )
    })
    .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => response,
    }
}

async fn finish_fetch_too_large(
    state: &AppState,
    source_id: &str,
    fetch_id: &str,
    size: Option<u64>,
) -> Response {
    let fetches = state.fetches.clone();
    let fetch_source = source_id.to_string();
    let fetch = fetch_id.to_string();
    match run_storage(move || {
        fetches.complete_fetch(&fetch_source, &fetch, FetchOutcome::TooLarge { size })
    })
    .await
    {
        Ok(()) => payload_too_large_response(state.fetches.max_original_bytes, size),
        Err(response) => response,
    }
}

fn validation_response(message: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"error": message})),
    )
        .into_response()
}

fn payload_too_large_response(limit: usize, size: Option<u64>) -> Response {
    let mut body = Map::new();
    body.insert(
        "error".to_string(),
        json!(format!(
            "original exceeds the maximum size of {limit} bytes"
        )),
    );
    if let Some(size) = size {
        body.insert("size".to_string(), json!(size));
    }
    (StatusCode::PAYLOAD_TOO_LARGE, Json(Value::Object(body))).into_response()
}

fn original_unavailable() -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    response.headers_mut().insert(
        header::RETRY_AFTER,
        HeaderValue::from_str(&RETRY_AFTER_SECONDS.to_string()).expect("valid retry-after"),
    );
    response
}

fn original_gone() -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::GONE;
    response
}

pub(super) async fn get_original(
    State(state): State<AppState>,
    Path((source_id, item_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    // A refused token is answered before the Rinnsal is asked, so it costs no
    // fetch and cannot be mistaken for the usual `503` (REQ-67).
    if let Err(response) = verify_read_token(&state, &source_id, &headers).await {
        return response;
    }
    let storage = state.storage.clone();
    let read_source = source_id.clone();
    let item = match run_storage(move || storage.get_item(&read_source, &item_id)).await {
        Ok(item) => item,
        Err(response) => return response,
    };
    let fetches = state.fetches.clone();
    let fetch_source = source_id;
    let external_id = item.external_id.clone();
    let locator = item.locator.clone();
    let created =
        match run_storage(move || fetches.create_fetch(&fetch_source, &external_id, locator)).await
        {
            Ok(Some(created)) => created,
            Ok(None) => return original_unavailable(),
            Err(response) => return response,
        };
    let (fetch_id, rx) = created;
    let mut guard = state.fetches.pending_guard(fetch_id);
    let outcome = match tokio::time::timeout(state.fetches.timeout, rx).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(_)) => return original_unavailable(),
        Err(_) => return original_unavailable(),
    };
    guard.disarm();
    match outcome {
        FetchOutcome::Original { media_type, bytes } => {
            if bytes.len() > state.fetches.max_original_bytes {
                return payload_too_large_response(
                    state.fetches.max_original_bytes,
                    Some(bytes.len() as u64),
                );
            }
            let content_type = match HeaderValue::from_str(&media_type) {
                Ok(value) => value,
                Err(_) => return validation_response("invalid original media type"),
            };
            let mut response = Response::new(Body::from(bytes));
            *response.status_mut() = StatusCode::OK;
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, content_type);
            response
        }
        FetchOutcome::Gone => original_gone(),
        FetchOutcome::TooLarge { size } => {
            payload_too_large_response(state.fetches.max_original_bytes, size)
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ListItemsQuery {
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub limit: Option<String>,
}

pub(super) async fn list_items(
    State(state): State<AppState>,
    Path(source_id): Path<String>,
    Query(query): Query<ListItemsQuery>,
    headers: HeaderMap,
) -> Response {
    // A read with no token is open on the home network (REQ-67). A token that
    // is sent must be this source's own: an unknown one is `401` and another
    // source's is `403`, as on the neighbouring source routes.
    if let Err(response) = verify_read_token(&state, &source_id, &headers).await {
        return response;
    }
    let limit = match query.limit.as_deref() {
        None => DEFAULT_ITEM_LIST_LIMIT,
        Some(raw) => match raw.parse::<usize>() {
            Ok(limit) if (1..=MAX_ITEM_LIST_LIMIT).contains(&limit) => limit,
            _ => {
                return (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({
                        "error": format!("limit must be between 1 and {MAX_ITEM_LIST_LIMIT}")
                    })),
                )
                    .into_response();
            }
        },
    };
    let after = query.after.filter(|after| !after.is_empty());
    let storage = state.storage.clone();
    match run_storage(move || storage.list_items(&source_id, after.as_deref(), limit)).await {
        Ok(items) => {
            let items: Vec<Value> = items.iter().map(item_summary_json).collect();
            (StatusCode::OK, Json(json!({"items": items}))).into_response()
        }
        Err(response) => response,
    }
}

pub(super) async fn delete_item(
    State(state): State<AppState>,
    Path((source_id, item_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let token = bearer_token(&headers).map(str::to_string);
    if let Err(response) = authorize_source_or_record(&state, &source_id, token).await {
        return response;
    }
    let storage = state.storage.clone();
    match run_storage(move || storage.delete_item(&source_id, &item_id)).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(response) => response,
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct SearchBody {
    pub query: String,
    #[serde(default)]
    pub filters: Option<SearchFiltersBody>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct SearchFiltersBody {
    pub sources: Option<OneOrMany>,
    pub kinds: Option<OneOrMany>,
    pub author: Option<OneOrMany>,
    pub after: Option<String>,
    pub before: Option<String>,
    pub container: Option<OneOrMany>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(value) => vec![value],
            Self::Many(values) => values,
        }
    }
}

pub(super) async fn search(
    State(state): State<AppState>,
    headers: HeaderMap,
    payload: Result<Json<SearchBody>, JsonRejection>,
) -> Response {
    let Json(body) = match payload {
        Ok(payload) => payload,
        Err(rejection) => {
            return (
                rejection.status(),
                Json(json!({"error": rejection.body_text()})),
            )
                .into_response();
        }
    };
    let filters = body.filters.unwrap_or_default();
    if let Some(token) = bearer_token(&headers) {
        // Search names no source in its path, so a presented token is
        // attributed through `filters.sources` (REQ-67, TC-67): the token is
        // looked up to the source that owns it, one Hausteich does not know is
        // `401` in every shape, and the token must be one of the requested
        // sources' own (`403` otherwise). With exactly one source in the
        // filter that is simply "this source's token". No filter, or an empty
        // list, requests every source, so any source's token is accepted; that
        // is what keeps an unfiltered search open to a Rinnsal, and it hides
        // nothing the filter would have hidden, because hits stay attributed
        // by their own source (REQ-65).
        let requested: Vec<String> = match &filters.sources {
            None => Vec::new(),
            Some(OneOrMany::One(source)) => vec![source.clone()],
            Some(OneOrMany::Many(sources)) => sources.clone(),
        };
        if let Err(response) = authorize_search_token(&state, &requested, token.to_string()).await {
            return response;
        }
    }
    let request = SearchRequest {
        query: body.query,
        filters: SearchFilters {
            sources: filters.sources.map(OneOrMany::into_vec),
            kinds: filters.kinds.map(OneOrMany::into_vec),
            author: filters.author.map(OneOrMany::into_vec),
            after: filters.after,
            before: filters.before,
            container: filters.container.map(OneOrMany::into_vec),
        },
        limit: body.limit.unwrap_or(10),
    };
    let started = Instant::now();
    let storage = state.storage.clone();
    let response = match run_storage(move || storage.search(&request)).await {
        Ok(hits) => {
            let hits: Vec<Value> = hits.iter().map(hit_json).collect();
            (StatusCode::OK, Json(json!({ "hits": hits }))).into_response()
        }
        Err(response) => response,
    };
    let latency = started.elapsed();
    let metrics_storage = state.storage.clone();
    let _ = tokio::task::spawn_blocking(move || metrics_storage.record_search(latency)).await;
    response
}

async fn record_failed_auth(state: &AppState) {
    let storage = state.storage.clone();
    let _ = tokio::task::spawn_blocking(move || storage.record_failed_auth()).await;
}

/// The token rule every read named in REQ-67 follows: no token is open on the
/// home network, and a token that is sent must be `source_id`'s own, with the
/// same `401`/`403` answers as the writes (TC-67).
async fn verify_read_token(
    state: &AppState,
    source_id: &str,
    headers: &HeaderMap,
) -> Result<(), Response> {
    let token = bearer_token(headers).map(str::to_string);
    if token.is_some() {
        authorize_source_or_record(state, source_id, token).await?;
    }
    Ok(())
}

/// The token rule for search, which names no source in its path. A token is
/// first attributed to the source that owns it: one Hausteich does not know is
/// `401` whatever the filter says. With one requested source the token must be
/// that source's own (`403` otherwise); with several, it must be one of them.
/// With no filter, or an empty list, every source is requested, so any source's
/// token passes (REQ-67, TC-67).
async fn authorize_search_token(
    state: &AppState,
    requested: &[String],
    token: String,
) -> Result<(), Response> {
    let storage = state.storage.clone();
    let owner = match tokio::task::spawn_blocking(move || storage.source_of_token(&token)).await {
        Ok(Ok(owner)) => owner,
        Ok(Err(err)) => return Err(storage_error_response(err)),
        Err(err) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("storage task failed: {err}")})),
            )
                .into_response());
        }
    };
    let Some(owner) = owner else {
        record_failed_auth(state).await;
        return Err(storage_error_response(StorageError::Unauthorized));
    };
    if !requested.is_empty() && !requested.contains(&owner) {
        record_failed_auth(state).await;
        return Err(storage_error_response(StorageError::Forbidden));
    }
    Ok(())
}

async fn authorize_source_or_record(
    state: &AppState,
    source_id: &str,
    token: Option<String>,
) -> Result<(), Response> {
    let Some(token) = token else {
        record_failed_auth(state).await;
        return Err(unauthorized_with("missing or invalid source token"));
    };
    let storage = state.storage.clone();
    let auth_source = source_id.to_string();
    match tokio::task::spawn_blocking(move || storage.authorize_source(&auth_source, &token)).await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => {
            let failed = matches!(err, StorageError::Unauthorized | StorageError::Forbidden);
            if failed {
                record_failed_auth(state).await;
            }
            Err(storage_error_response(err))
        }
        Err(err) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": format!("storage task failed: {err}")})),
        )
            .into_response()),
    }
}

async fn run_storage<T: Send + 'static>(
    op: impl FnOnce() -> Result<T, StorageError> + Send + 'static,
) -> Result<T, Response> {
    match tokio::task::spawn_blocking(op).await {
        Ok(result) => result.map_err(storage_error_response),
        Err(err) => {
            eprintln!("hausteich-server: storage error: storage task failed: {err}");
            Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": format!("storage task failed: {err}")})),
            )
                .into_response())
        }
    }
}

fn parse_item_input(value: Value) -> Result<ItemInput, String> {
    let Value::Object(object) = value else {
        return Err("item body must be a JSON object".to_string());
    };
    let version = required_string(&object, "version")?;
    if version.trim().is_empty() {
        return Err("version must not be empty".to_string());
    }
    let raw_format = required_string(&object, "format")?;
    let format = raw_format.trim().to_ascii_lowercase();
    if !matches!(
        format.as_str(),
        "text/plain" | "text/markdown" | "text/html" | "application/vnd.docling.document+json"
    ) {
        return Err(format!("unsupported format {raw_format:?}"));
    }
    let text = required_string(&object, "text")?;
    let privacy = match optional_string(&object, "privacy")? {
        None => "default".to_string(),
        Some(privacy) if matches!(privacy.as_str(), "default" | "sensitive") => privacy,
        Some(other) => {
            return Err(format!(
                "unknown privacy level {other:?}; expected default or sensitive"
            ));
        }
    };
    let tags = match object.get("tags") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "tags must be an array of strings".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err("tags must be an array of strings".to_string()),
    };
    let fields = match object.get("fields") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(fields)) => fields.clone(),
        Some(_) => return Err("fields must be an object".to_string()),
    };

    Ok(ItemInput {
        version,
        format,
        text,
        title: optional_string(&object, "title")?,
        author: optional_string(&object, "author")?,
        date: optional_string(&object, "date")?,
        container: optional_string(&object, "container")?,
        tags,
        privacy,
        role: optional_string(&object, "role")?,
        parent: optional_string(&object, "parent")?,
        locator: optional_string(&object, "locator")?,
        content_hash: optional_string(&object, "content_hash")?,
        fields,
    })
}

fn parse_item_patch(value: Value) -> Result<ItemPatch, String> {
    let Value::Object(object) = value else {
        return Err("item body must be a JSON object".to_string());
    };
    let version = match object.get("version") {
        None => None,
        Some(Value::String(version)) if !version.trim().is_empty() => Some(version.clone()),
        Some(Value::String(_)) => return Err("version must not be empty".to_string()),
        Some(_) => return Err("version must be a string".to_string()),
    };
    let format = match object.get("format") {
        None => None,
        Some(Value::String(raw)) => {
            let format = raw.trim().to_ascii_lowercase();
            if !matches!(
                format.as_str(),
                "text/plain"
                    | "text/markdown"
                    | "text/html"
                    | "application/vnd.docling.document+json"
            ) {
                return Err(format!("unsupported format {raw:?}"));
            }
            Some(format)
        }
        Some(_) => return Err("format must be a string".to_string()),
    };
    let text = match object.get("text") {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return Err("text must be a string".to_string()),
    };
    let privacy = match object.get("privacy") {
        None => None,
        Some(Value::String(privacy)) if matches!(privacy.as_str(), "default" | "sensitive") => {
            Some(privacy.clone())
        }
        Some(Value::String(other)) => {
            return Err(format!(
                "unknown privacy level {other:?}; expected default or sensitive"
            ));
        }
        Some(_) => return Err("privacy must be a string".to_string()),
    };
    let tags = match object.get("tags") {
        None => None,
        Some(Value::Array(values)) => Some(
            values
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| "tags must be an array of strings".to_string())
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Some(_) => return Err("tags must be an array of strings".to_string()),
    };
    let fields = match object.get("fields") {
        None => None,
        Some(Value::Object(fields)) => Some(fields.clone()),
        Some(_) => return Err("fields must be an object".to_string()),
    };

    Ok(ItemPatch {
        version,
        format,
        text,
        title: patch_string(&object, "title")?,
        author: patch_string(&object, "author")?,
        date: patch_string(&object, "date")?,
        container: patch_string(&object, "container")?,
        tags,
        privacy,
        role: patch_string(&object, "role")?,
        parent: patch_string(&object, "parent")?,
        locator: patch_string(&object, "locator")?,
        content_hash: patch_string(&object, "content_hash")?,
        fields,
    })
}

/// An attribute a patch may carry: absent (`None`) keeps the stored value, a
/// string replaces it, and `null` is refused. A patch never clears an
/// attribute, so `null` is not a second way to mean "absent" (REQ-119).
fn patch_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match object.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(Value::Null) => Err(format!("{key} must be a string, not null")),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn required_string(object: &Map<String, Value>, key: &str) -> Result<String, String> {
    match object.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(Value::Null) | None => Err(format!("{key} is required")),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn item_json(item: &StoredItem, include_text: bool) -> Value {
    let mut object = Map::new();
    object.insert("source".to_string(), json!(item.source_id));
    object.insert("id".to_string(), json!(item.external_id));
    object.insert("version".to_string(), json!(item.version));
    object.insert("format".to_string(), json!(item.format));
    if include_text {
        object.insert("text".to_string(), json!(item.text));
    }
    object.insert("title".to_string(), json!(item.title));
    object.insert("author".to_string(), json!(item.author));
    object.insert("date".to_string(), json!(item.date));
    object.insert("container".to_string(), json!(item.container));
    object.insert("tags".to_string(), json!(item.tags));
    object.insert("privacy".to_string(), json!(item.privacy));
    object.insert("role".to_string(), json!(item.role));
    object.insert("parent".to_string(), json!(item.parent));
    object.insert("locator".to_string(), json!(item.locator));
    insert_optional(&mut object, "content_hash", &item.content_hash);
    object.insert("fields".to_string(), Value::Object(item.fields.clone()));
    Value::Object(object)
}

fn item_summary_json(item: &ItemSummary) -> Value {
    let mut object = Map::new();
    object.insert("id".to_string(), json!(item.id));
    object.insert("version".to_string(), json!(item.version));
    insert_optional(&mut object, "title", &item.title);
    insert_optional(&mut object, "author", &item.author);
    insert_optional(&mut object, "date", &item.date);
    insert_optional(&mut object, "container", &item.container);
    object.insert("tags".to_string(), json!(item.tags));
    object.insert("privacy".to_string(), json!(item.privacy));
    insert_optional(&mut object, "role", &item.role);
    insert_optional(&mut object, "parent", &item.parent);
    insert_optional(&mut object, "locator", &item.locator);
    insert_optional(&mut object, "content_hash", &item.content_hash);
    object.insert("fields".to_string(), Value::Object(item.fields.clone()));
    Value::Object(object)
}

fn insert_optional(object: &mut Map<String, Value>, key: &str, value: &Option<String>) {
    if let Some(value) = value {
        object.insert(key.to_string(), json!(value));
    }
}

fn hit_json(hit: &SearchHit) -> Value {
    let mut object = match item_json(&hit.item, false) {
        Value::Object(object) => object,
        _ => Map::new(),
    };
    let passages: Vec<Value> = hit
        .passages
        .iter()
        .map(|passage| json!({"text": passage.text, "score": passage.score}))
        .collect();
    let best_text = hit.passages.first().map(|passage| passage.text.clone());
    object.insert("score".to_string(), json!(hit.score));
    object.insert("text".to_string(), json!(best_text));
    object.insert("passages".to_string(), Value::Array(passages));
    Value::Object(object)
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

/// Reports the storage error behind a `500` on stderr. A failure that leaves
/// the client with no explanation must leave a trace on the server, or a
/// reported 500 cannot be diagnosed (REQ-31 keeps retries, not logging).
pub(super) fn log_storage_error(err: &StorageError, context: &str) {
    eprintln!("hausteich-server: storage error: {context}: {err}");
}

pub(super) fn storage_error_response(err: StorageError) -> Response {
    match err {
        StorageError::NotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "registration not found"})),
        )
            .into_response(),
        StorageError::SourceNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "source not found"})),
        )
            .into_response(),
        StorageError::ItemNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "item not found"})),
        )
            .into_response(),
        StorageError::FetchNotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "fetch not found"})),
        )
            .into_response(),
        StorageError::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            Json(json!({"error": "database is busy; retry later"})),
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
        err @ StorageError::Search(
            SearchError::UnsupportedFormat(_)
            | SearchError::InvalidDocument(_)
            | SearchError::InvalidFilter(_),
        ) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": err.to_string()})),
        )
            .into_response(),
        err @ StorageError::Search(SearchError::DocumentNotFound) => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": err.to_string()})),
        )
            .into_response(),
        other => {
            log_storage_error(&other, "storage");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": other.to_string()})),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // TC-31: a busy database is reported as a retryable 503 response.
    #[test]
    fn tc_31_busy_error_maps_to_retryable_service_unavailable() {
        let response = storage_error_response(StorageError::Busy);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("application/json"),
            "a busy database answers 503 with a JSON body (REQ-121), \
             not the empty 503 of a source with no waiter"
        );
        assert_eq!(
            response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok()),
            Some("1")
        );
    }
}
