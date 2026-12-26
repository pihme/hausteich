//! Owner-facing admin UI for pending Rinnsal registrations.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};

use crate::storage::{
    DashboardData, DashboardRinnsal, DashboardSource, PendingRegistration, SourceEdit, StorageError,
};
use crate::tls::colon_fingerprint;
use crate::AppState;

const KINDS: [&str; 3] = ["mail", "file", "document"];

pub(super) async fn index(State(state): State<AppState>) -> Response {
    render_admin_page(&state, None).await
}

async fn render_admin_page(state: &AppState, error: Option<&str>) -> Response {
    let storage = state.storage.clone();
    let result = tokio::task::spawn_blocking(move || {
        let pending = storage.pending_registrations()?;
        let dashboard = storage.dashboard()?;
        Ok::<_, StorageError>((pending, dashboard))
    })
    .await;
    match result {
        Ok(Ok((pending, dashboard))) => {
            Html(render_page(&pending, &dashboard, &state.fingerprint, error)).into_response()
        }
        Ok(Err(err)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not load dashboard: {err}"),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not load dashboard: {err}"),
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
                storage
                    .update_proposed_sources(&registration_id, &edits)
                    .map(|_| Vec::new())
            })
            .await
        }
        "approve" => {
            tokio::task::spawn_blocking(move || {
                storage
                    .approve_registration(&registration_id, &edits)
                    .map(|_| Vec::new())
            })
            .await
        }
        "deny" => {
            tokio::task::spawn_blocking(move || {
                storage
                    .deny_registration(&registration_id, &edits)
                    .map(|_| Vec::new())
            })
            .await
        }
        "revoke" => {
            tokio::task::spawn_blocking(move || storage.revoke_registration(&registration_id)).await
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                "unknown admin action; expected save, approve, deny or revoke",
            )
                .into_response()
        }
    };

    match result {
        Ok(Ok(source_ids)) => {
            for source_id in source_ids {
                state.fetches.revoke_source(&source_id);
            }
            Redirect::to("/").into_response()
        }
        Ok(Err(err)) => {
            let message = storage_error_message(&err);
            render_admin_page(&state, Some(message.as_str())).await
        }
        Err(err) => {
            let message = format!("could not update registration: {err}");
            render_admin_page(&state, Some(message.as_str())).await
        }
    }
}

pub(super) async fn revoke_registration(
    State(state): State<AppState>,
    Path(registration_id): Path<String>,
) -> Response {
    let storage = state.storage.clone();
    match tokio::task::spawn_blocking(move || storage.revoke_registration(&registration_id)).await {
        Ok(Ok(source_ids)) => {
            for source_id in source_ids {
                state.fetches.revoke_source(&source_id);
            }
            Redirect::to("/").into_response()
        }
        Ok(Err(err)) => storage_error_response(err),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not revoke Rinnsal: {err}"),
        )
            .into_response(),
    }
}

pub(super) async fn revoke_source(
    State(state): State<AppState>,
    Path(source_id): Path<String>,
) -> Response {
    let storage = state.storage.clone();
    let broker_source_id = source_id.clone();
    match tokio::task::spawn_blocking(move || storage.revoke_source(&source_id)).await {
        Ok(Ok(())) => {
            state.fetches.revoke_source(&broker_source_id);
            Redirect::to("/").into_response()
        }
        Ok(Err(err)) => storage_error_response(err),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("could not revoke source: {err}"),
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

fn storage_error_message(err: &StorageError) -> String {
    match err {
        StorageError::NotFound => "registration not found".to_string(),
        StorageError::Conflict => "registration is not pending".to_string(),
        StorageError::Validation(message) => message.clone(),
        StorageError::Busy => "database is busy; retry later".to_string(),
        other => format!("could not update registration: {other}"),
    }
}

fn storage_error_response(err: StorageError) -> Response {
    let message = storage_error_message(&err);
    match err {
        StorageError::NotFound => (StatusCode::NOT_FOUND, message).into_response(),
        StorageError::Conflict => (StatusCode::CONFLICT, message).into_response(),
        StorageError::Validation(_) => (StatusCode::UNPROCESSABLE_ENTITY, message).into_response(),
        StorageError::Busy => (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            message,
        )
            .into_response(),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, message).into_response(),
    }
}

fn render_page(
    pending: &[PendingRegistration],
    dashboard: &DashboardData,
    fingerprint: &str,
    error: Option<&str>,
) -> String {
    let mut html = String::new();
    html.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n");
    html.push_str("<title>Hausteich Admin</title>\n</head>\n<body>\n");
    html.push_str("<h1>Hausteich Admin</h1>\n");
    if let Some(message) = error {
        html.push_str("<section id=\"decision-error\" class=\"error\">\n");
        html.push_str("<h2>Action could not be completed</h2>\n");
        html.push_str("<p><strong>");
        html.push_str(&escape_html(message));
        html.push_str("</strong></p>\n");
        html.push_str("<p><a href=\"/\">Back to the dashboard</a></p>\n");
        html.push_str("</section>\n");
    }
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

    html.push_str("</section>\n");
    render_dashboard(&mut html, dashboard);
    html.push_str("</body>\n</html>\n");
    html
}

fn render_dashboard(html: &mut String, dashboard: &DashboardData) {
    html.push_str("<section id=\"dashboard\">\n<h2>Dashboard</h2>\n");
    let average_latency_micros = dashboard
        .search_total_latency_micros
        .checked_div(dashboard.search_count)
        .unwrap_or(0);
    html.push_str(&format!(
        "<div id=\"database-size\" data-database-size-bytes=\"{}\">\n\
         <h3>Total SQLite database size</h3>\n\
         <p><span class=\"database-size-bytes\">{}</span> bytes</p>\n</div>\n",
        dashboard.database_size_bytes, dashboard.database_size_bytes
    ));
    html.push_str(&format!(
        "<div id=\"search-traffic\" data-search-count=\"{}\" \
         data-search-total-latency-micros=\"{}\" \
         data-search-average-latency-micros=\"{average_latency_micros}\">\n\
         <h3>Search traffic</h3>\n\
         <p>Searches: <span class=\"search-count\">{}</span></p>\n\
         <p>Average latency: <span class=\"search-latency-ms\">{:.3} ms</span> \
         (total {:.3} ms)</p>\n</div>\n",
        dashboard.search_count,
        dashboard.search_total_latency_micros,
        dashboard.search_count,
        average_latency_micros as f64 / 1000.0,
        dashboard.search_total_latency_micros as f64 / 1000.0,
    ));
    html.push_str(&format!(
        "<div id=\"failed-auth\" data-failed-auth-count=\"{}\">\n\
         <h3>Failed authentication attempts</h3>\n\
         <p>Failed authentication attempts: \
         <span class=\"failed-auth-count\">{}</span></p>\n</div>\n",
        dashboard.failed_auth_attempts, dashboard.failed_auth_attempts
    ));
    html.push_str("<section id=\"registered-rinnsale\">\n<h2>Registered Rinnsale</h2>\n");
    if dashboard.rinnsale.is_empty() {
        html.push_str("<p class=\"empty\">No registered Rinnsale.</p>\n");
    }
    for rinnsal in &dashboard.rinnsale {
        render_rinnsal(html, rinnsal);
    }
    html.push_str("</section>\n</section>\n");
}

fn render_rinnsal(html: &mut String, rinnsal: &DashboardRinnsal) {
    let id = escape_html(&rinnsal.registration_id);
    let online = rinnsal.sources.iter().any(|source| source.online);
    let last_seen = rinnsal
        .sources
        .iter()
        .filter_map(|source| source.last_seen)
        .max();
    html.push_str(&format!(
        "<article class=\"rinnsal\" data-registration-id=\"{id}\" \
         data-status=\"approved\" data-online=\"{}\">\n",
        bool_text(online)
    ));
    html.push_str(&format!(
        "<h3>Rinnsal: {}</h3>\n",
        escape_html(&rinnsal.name)
    ));
    html.push_str(&format!(
        "<p>Status: <span class=\"status\">{}</span>; last seen: {}</p>\n",
        status_text(online),
        last_seen_html(last_seen)
    ));
    html.push_str(&format!(
        "<form method=\"post\" action=\"/admin/registrations/{id}/revoke\">\
         <button type=\"submit\">Revoke Rinnsal</button></form>\n"
    ));
    html.push_str(
        "<table>\n<thead><tr><th>Source</th><th>Kind</th><th>Status</th>\
         <th>Last seen</th><th>Items</th><th>Chunks</th><th>Last item change</th>\
         <th>Action</th></tr></thead>\n<tbody>\n",
    );
    for source in &rinnsal.sources {
        render_source_row(html, source);
    }
    html.push_str("</tbody>\n</table>\n</article>\n");
}

fn render_source_row(html: &mut String, source: &DashboardSource) {
    let id = escape_html(&source.id);
    let last_change = source
        .last_item_change_ms
        .map(|value| value.to_string())
        .unwrap_or_default();
    html.push_str(&format!(
        "<tr class=\"source\" data-source-id=\"{id}\" data-online=\"{}\" \
         data-item-count=\"{}\" data-chunk-count=\"{}\" \
         data-last-item-change=\"{last_change}\">\n",
        bool_text(source.online),
        source.item_count,
        source.chunk_count
    ));
    html.push_str(&format!(
        "<td>{}</td><td>{}</td><td class=\"status\">{}</td>\
         <td class=\"last-seen\">{}</td><td class=\"items\">{}</td>\
         <td class=\"chunks\">{}</td><td class=\"last-item-change\">{}</td>\
         <td class=\"actions\"><form method=\"post\" action=\"/admin/sources/{id}/revoke\">\
         <button type=\"submit\">Revoke source</button></form></td>\n",
        escape_html(&source.name),
        escape_html(&source.kind),
        status_text(source.online),
        last_seen_html(source.last_seen),
        source.item_count,
        source.chunk_count,
        source
            .last_item_change_ms
            .map(|value| value.to_string())
            .unwrap_or_else(|| "never".to_string()),
    ));
    html.push_str("</tr>\n");
}

fn bool_text(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

fn status_text(online: bool) -> &'static str {
    if online {
        "online"
    } else {
        "offline"
    }
}

fn last_seen_html(last_seen: Option<i64>) -> String {
    match last_seen {
        Some(seconds) => format!("<time data-last-seen=\"{seconds}\">{seconds}</time>"),
        None => "never".to_string(),
    }
}

fn render_registration(html: &mut String, registration: &PendingRegistration) {
    let id = escape_html(&registration.id);
    html.push_str(&format!(
        "<article class=\"registration\" data-registration-id=\"{id}\" \
         data-status=\"pending\">\n"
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
