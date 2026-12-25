//! Owner-facing admin UI for pending Rinnsal registrations.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};

use crate::storage::{PendingRegistration, SourceEdit, StorageError};
use crate::tls::colon_fingerprint;
use crate::AppState;

const KINDS: [&str; 3] = ["mail", "file", "document"];

pub(super) async fn index(State(state): State<AppState>) -> Response {
    let storage = state.storage.clone();
    let result = tokio::task::spawn_blocking(move || storage.pending_registrations()).await;
    match result {
        Ok(Ok(pending)) => Html(render_page(&pending, &state.fingerprint)).into_response(),
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not load registrations: {err}"),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not load registrations: {err}"),
        )
            .into_response(),
    }
}

pub(super) async fn decide(
    State(state): State<AppState>,
    Path(registration_id): Path<String>,
    body: Bytes,
) -> Response {
    let fields: BTreeMap<String, String> = form_urlencoded::parse(&body)
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();

    let action = fields.get("action").map(String::as_str).unwrap_or("");
    let edits = match parse_edits(&fields) {
        Ok(edits) => edits,
        Err(message) => return (StatusCode::UNPROCESSABLE_ENTITY, message).into_response(),
    };

    let storage = state.storage.clone();
    let result = match action {
        "save" => {
            tokio::task::spawn_blocking(move || {
                storage.update_proposed_sources(&registration_id, &edits)
            })
            .await
        }
        "approve" => {
            tokio::task::spawn_blocking(move || {
                storage
                    .approve_registration(&registration_id, &edits)
                    .map(|_| ())
            })
            .await
        }
        "deny" => {
            tokio::task::spawn_blocking(move || storage.deny_registration(&registration_id, &edits))
                .await
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                "unknown admin action; expected save, approve or deny",
            )
                .into_response()
        }
    };

    match result {
        Ok(Ok(())) => Redirect::to("/").into_response(),
        Ok(Err(err)) => storage_error_response(err),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not update registration: {err}"),
        )
            .into_response(),
    }
}

fn parse_edits(fields: &BTreeMap<String, String>) -> Result<Vec<SourceEdit>, String> {
    let mut by_position: BTreeMap<i64, (Option<String>, Option<String>)> = BTreeMap::new();
    for (key, value) in fields {
        let Some(rest) = key.strip_prefix("source_") else {
            continue;
        };
        let Some((position_text, field)) = rest.split_once('_') else {
            continue;
        };
        let Ok(position) = position_text.parse::<i64>() else {
            continue;
        };
        let entry = by_position.entry(position).or_default();
        match field {
            "name" => entry.0 = Some(value.clone()),
            "kind" => entry.1 = Some(value.clone()),
            _ => {}
        }
    }

    let mut edits = Vec::with_capacity(by_position.len());
    for (position, (name, kind)) in by_position {
        let name =
            name.ok_or_else(|| format!("source at position {position} is missing a name"))?;
        let kind =
            kind.ok_or_else(|| format!("source at position {position} is missing a kind"))?;
        edits.push(SourceEdit {
            position,
            name,
            kind,
        });
    }
    Ok(edits)
}

fn storage_error_response(err: StorageError) -> Response {
    match err {
        StorageError::NotFound => (StatusCode::NOT_FOUND, "registration not found").into_response(),
        StorageError::Conflict => {
            (StatusCode::CONFLICT, "registration is not pending").into_response()
        }
        StorageError::Validation(message) => {
            (StatusCode::UNPROCESSABLE_ENTITY, message).into_response()
        }
        StorageError::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            "database is busy; retry later",
        )
            .into_response(),
        other => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not update registration: {other}"),
        )
            .into_response(),
    }
}

fn render_page(pending: &[PendingRegistration], fingerprint: &str) -> String {
    let mut html = String::new();
    html.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    html.push_str("<title>Hausteich Admin</title>\n</head>\n<body>\n");
    html.push_str("<h1>Hausteich Admin</h1>\n");
    html.push_str("<section id=\"certificate\">\n<h2>Certificate fingerprint (SHA-256)</h2>\n");
    html.push_str("<p><code>");
    html.push_str(&escape_html(&colon_fingerprint(fingerprint)));
    html.push_str("</code></p>\n<p><code>");
    html.push_str(&escape_html(fingerprint));
    html.push_str("</code></p>\n</section>\n");
    html.push_str(
        "<section id=\"pending-registrations\">\n<h2>Pending Rinnsal registrations</h2>\n",
    );

    if pending.is_empty() {
        html.push_str("<p class=\"empty\">No pending registrations.</p>\n");
    }
    for registration in pending {
        render_registration(&mut html, registration);
    }

    html.push_str("</section>\n</body>\n</html>\n");
    html
}

fn render_registration(html: &mut String, registration: &PendingRegistration) {
    let id = escape_html(&registration.id);
    html.push_str(&format!(
        "<article class=\"registration\" data-registration-id=\"{id}\">\n"
    ));
    html.push_str(&format!(
        "<h3>Rinnsal: {}</h3>\n",
        escape_html(&registration.name)
    ));
    html.push_str(&format!("<p>Registration id: <code>{id}</code></p>\n"));
    html.push_str(&format!(
        "<form method=\"post\" action=\"/admin/registrations/{id}\">\n"
    ));
    html.push_str("<table>\n<thead><tr><th>Source name</th><th>Kind</th></tr></thead>\n<tbody>\n");
    for source in &registration.sources {
        let position = source.position;
        let name = escape_html(&source.name);
        html.push_str("<tr>\n<td><input type=\"text\" name=\"source_");
        html.push_str(&position.to_string());
        html.push_str("_name\" value=\"");
        html.push_str(&name);
        html.push_str("\"></td>\n<td><select name=\"source_");
        html.push_str(&position.to_string());
        html.push_str("_kind\">\n");
        for kind in KINDS {
            let selected = if kind == source.kind { " selected" } else { "" };
            html.push_str(&format!(
                "<option value=\"{kind}\"{selected}>{kind}</option>\n"
            ));
        }
        html.push_str("</select></td>\n</tr>\n");
    }
    html.push_str("</tbody>\n</table>\n");
    html.push_str("<button type=\"submit\" name=\"action\" value=\"save\">Save changes</button>\n");
    html.push_str("<button type=\"submit\" name=\"action\" value=\"approve\">Approve</button>\n");
    html.push_str("<button type=\"submit\" name=\"action\" value=\"deny\">Deny</button>\n");
    html.push_str("</form>\n</article>\n");
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}
