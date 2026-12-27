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
    let storage = state.storage.clone();
    let result = match action {
        "approve" => {
            let edits = match parse_edits(&fields) {
                Ok(edits) => edits,
                Err(message) => return (StatusCode::UNPROCESSABLE_ENTITY, message).into_response(),
            };
            tokio::task::spawn_blocking(move || {
                storage
                    .approve_registration(&registration_id, &edits)
                    .map(|_| Vec::new())
            })
            .await
        }
        "deny" => {
            // Source-name fields are approval edits. Deny ignores them so a
            // blank submitted name cannot keep the registration pending.
            tokio::task::spawn_blocking(move || {
                storage
                    .deny_registration(&registration_id, &[])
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
                "unknown admin action; expected approve, deny or revoke",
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
    let mut by_position: BTreeMap<i64, Option<String>> = BTreeMap::new();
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
        if field == "name" {
            by_position.insert(position, Some(value.clone()));
        }
    }

    let mut edits = Vec::with_capacity(by_position.len());
    for (position, name) in by_position {
        let name =
            name.ok_or_else(|| format!("source at position {position} is missing a name"))?;
        edits.push(SourceEdit { position, name });
    }
    Ok(edits)
}

fn storage_error_message(err: &StorageError) -> String {
    match err {
        StorageError::NotFound => "registration not found".to_string(),
        StorageError::SourceNotFound => "source not found".to_string(),
        StorageError::Conflict => "registration is not pending".to_string(),
        StorageError::Validation(message) => message.clone(),
        StorageError::Busy => "database is busy; retry later".to_string(),
        other => format!("could not update registration: {other}"),
    }
}

fn storage_error_response(err: StorageError) -> Response {
    let message = storage_error_message(&err);
    match err {
        StorageError::NotFound | StorageError::SourceNotFound => {
            (StatusCode::NOT_FOUND, message).into_response()
        }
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
         <p><span class=\"database-size-bytes\">{}</span></p>\n</div>\n",
        dashboard.database_size_bytes,
        format_bytes(dashboard.database_size_bytes)
    ));
    html.push_str(&format!(
        "<div id=\"search-traffic\" data-search-count=\"{}\" \
         data-search-total-latency-micros=\"{}\" \
         data-search-average-latency-micros=\"{average_latency_micros}\">\n\
         <h3>Search traffic</h3>\n\
         <p>Searches: <span class=\"search-count\">{}</span></p>\n\
         <p>Average latency: <span class=\"search-latency-ms\">{}</span> \
         (total {})</p>\n</div>\n",
        dashboard.search_count,
        dashboard.search_total_latency_micros,
        format_count(dashboard.search_count),
        format_duration_micros(average_latency_micros),
        format_duration_micros(dashboard.search_total_latency_micros),
    ));
    html.push_str(&format!(
        "<div id=\"failed-auth\" data-failed-auth-count=\"{}\">\n\
         <h3>Failed authentication attempts</h3>\n\
         <p>Failed authentication attempts: \
         <span class=\"failed-auth-count\">{}</span></p>\n</div>\n",
        dashboard.failed_auth_attempts,
        format_count(dashboard.failed_auth_attempts)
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
        format_count(source.item_count),
        format_count(source.chunk_count),
        source
            .last_item_change_ms
            .map(format_datetime_ms_utc)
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
        Some(seconds) => format!(
            "<time data-last-seen=\"{seconds}\">{}</time>",
            format_datetime_utc(seconds)
        ),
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
        let kind = escape_html(&source.kind);
        html.push_str("<tr>\n<td><input type=\"text\" name=\"source_");
        html.push_str(&position.to_string());
        html.push_str("_name\" value=\"");
        html.push_str(&name);
        html.push_str("\"></td>\n<td>");
        html.push_str(&kind);
        html.push_str("</td>\n</tr>\n");
    }
    html.push_str("</tbody>\n</table>\n");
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

/// Renders an epoch-second timestamp as a UTC `YYYY-MM-DD HH:MM` string.
///
/// The dashboard shows times in UTC rather than server-local time so the owner
/// reads a stable, timezone-independent value no matter where the server runs.
/// Day arithmetic uses Howard Hinnant's `civil_from_days`; the seconds-of-day
/// remainder is Euclidean so pre-1970 timestamps still render sensibly.
fn format_datetime_utc(epoch_seconds: i64) -> String {
    let days = epoch_seconds.div_euclid(86_400);
    let seconds_of_day = epoch_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

/// Renders an epoch-millisecond timestamp as a UTC `YYYY-MM-DD HH:MM` string.
fn format_datetime_ms_utc(epoch_millis: i64) -> String {
    format_datetime_utc(epoch_millis.div_euclid(1_000))
}

/// Converts days since the Unix epoch into a `(year, month, day)` triple.
fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146_096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

/// Formats a count truncated to its magnitude with a suffix, e.g. `8.8 K`.
fn format_count(value: u64) -> String {
    const UNITS: [&str; 5] = ["K", "M", "G", "T", "P"];
    if value < 1_000 {
        return value.to_string();
    }
    let mut divisor = 1_000u64;
    let mut index = 0usize;
    while index + 1 < UNITS.len() && value >= divisor * 1_000 {
        divisor *= 1_000;
        index += 1;
    }
    scaled(value, divisor, UNITS[index])
}

/// Formats a byte count in decimal units, e.g. `12.3 MB`.
fn format_bytes(value: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut divisor = 1u64;
    let mut index = 0usize;
    while index + 1 < UNITS.len() && value >= divisor * 1_000 {
        divisor *= 1_000;
        index += 1;
    }
    scaled(value, divisor, UNITS[index])
}

/// Formats a microsecond duration truncated to its magnitude, e.g. `350 ms`.
fn format_duration_micros(micros: u64) -> String {
    if micros < 1_000_000 {
        return format!("{} ms", micros / 1_000);
    }
    let whole = micros / 1_000_000;
    let tenths = (micros % 1_000_000) / 100_000;
    if tenths == 0 {
        format!("{whole} s")
    } else {
        format!("{whole}.{tenths} s")
    }
}

/// Renders `value / divisor` with one truncated decimal place and a suffix.
fn scaled(value: u64, divisor: u64, suffix: &str) -> String {
    let whole = value / divisor;
    let tenths = (value % divisor) * 10 / divisor;
    if tenths == 0 {
        format!("{whole} {suffix}")
    } else {
        format!("{whole}.{tenths} {suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        format_bytes, format_count, format_datetime_ms_utc, format_datetime_utc,
        format_duration_micros,
    };

    #[test]
    fn formats_datetime_in_utc() {
        assert_eq!(format_datetime_utc(0), "1970-01-01 00:00");
        assert_eq!(format_datetime_utc(86_400), "1970-01-02 00:00");
        assert_eq!(format_datetime_utc(946_684_800), "2000-01-01 00:00");
        assert_eq!(format_datetime_utc(1_798_255_140), "2026-12-26 03:19");
        assert_eq!(format_datetime_utc(-1), "1969-12-31 23:59");
    }

    #[test]
    fn formats_millisecond_timestamps_in_utc() {
        assert_eq!(
            format_datetime_ms_utc(1_798_255_140_000),
            "2026-12-26 03:19"
        );
        assert_eq!(format_datetime_ms_utc(999), "1970-01-01 00:00");
    }

    #[test]
    fn truncates_counts_to_magnitude() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(516), "516");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1_000), "1 K");
        assert_eq!(format_count(8_829), "8.8 K");
        assert_eq!(format_count(999_999), "999.9 K");
        assert_eq!(format_count(1_234_567), "1.2 M");
        assert_eq!(format_count(10_000_000), "10 M");
    }

    #[test]
    fn truncates_bytes_to_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(1_000), "1 KB");
        assert_eq!(format_bytes(12_345_678), "12.3 MB");
        assert_eq!(format_bytes(45_300_000_000), "45.3 GB");
    }

    #[test]
    fn truncates_durations_to_magnitude() {
        assert_eq!(format_duration_micros(0), "0 ms");
        assert_eq!(format_duration_micros(350_000), "350 ms");
        assert_eq!(format_duration_micros(999_000), "999 ms");
        assert_eq!(format_duration_micros(1_000_000), "1 s");
        assert_eq!(format_duration_micros(2_000_000), "2 s");
        assert_eq!(format_duration_micros(2_500_000), "2.5 s");
    }
}
