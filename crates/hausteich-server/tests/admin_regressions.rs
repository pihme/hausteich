mod common;

use std::path::Path;

use common::TestServer;
use hausteich_client::{ItemPayload, ProposedSource, RegistrationState};

fn proposed(name: &str, kind: &str) -> ProposedSource {
    ProposedSource {
        name: name.to_string(),
        kind: kind.to_string(),
    }
}

fn query_column(data_dir: &Path, sql: &str) -> Vec<String> {
    let conn =
        rusqlite::Connection::open(data_dir.join("hausteich.sqlite3")).expect("open database");
    let mut stmt = conn.prepare(sql).expect("prepare query");
    stmt.query_map([], |row| row.get(0))
        .expect("query")
        .collect::<Result<Vec<String>, _>>()
        .expect("rows")
}

fn registration_source(data_dir: &Path) -> (i64, String, String) {
    let conn =
        rusqlite::Connection::open(data_dir.join("hausteich.sqlite3")).expect("open database");
    conn.query_row(
        "SELECT position, name, kind FROM registration_sources ORDER BY position",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .expect("pending source row")
}

fn element_for<'a>(html: &'a str, marker: &str) -> &'a str {
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker} in dashboard:\n{html}"));
    let element_start = html[..start].rfind('<').expect("element start");
    let tag_end = html[element_start..]
        .find('>')
        .map(|offset| element_start + offset + 1)
        .expect("tag end");
    let tag = &html[element_start + 1..tag_end - 1];
    let name = tag
        .split_whitespace()
        .next()
        .expect("tag name")
        .trim_end_matches('/');
    let close = format!("</{name}>");
    let end = html[tag_end..]
        .find(&close)
        .map(|offset| tag_end + offset + close.len())
        .unwrap_or(html.len());
    &html[element_start..end]
}

fn attr(html: &str, marker: &str) -> String {
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("missing {marker}"))
        + marker.len();
    let rest = &html[start..];
    let end = rest.find('"').expect("closing quote");
    rest[..end].to_string()
}

fn class_text(html: &str, class: &str) -> String {
    let marker = format!("class=\"{class}\"");
    let class_at = html
        .find(&marker)
        .unwrap_or_else(|| panic!("missing {marker} in:\n{html}"));
    let content_start = html[class_at..]
        .find('>')
        .map(|offset| class_at + offset + 1)
        .unwrap_or_else(|| panic!("tag end after {marker}"));
    let element_start = html[..class_at].rfind('<').expect("element start");
    let tag = html[element_start + 1..]
        .split_whitespace()
        .next()
        .expect("tag name");
    let close = format!("</{tag}>");
    let content_end = html[content_start..]
        .find(&close)
        .map(|offset| content_start + offset)
        .unwrap_or_else(|| panic!("missing {close} after {marker}"));
    html[content_start..content_end].to_string()
}

/// Visible text must be the formatted form of the raw `data-*` value.
/// When formatting changes the decimal, the visible text must not repeat it.
fn assert_formatted_visible(what: &str, raw_decimal: &str, visible: &str, formatted: &str) {
    assert_eq!(
        visible, formatted,
        "{what}: visible text must follow the dashboard formatter for raw {raw_decimal}"
    );
    if formatted != raw_decimal {
        assert_ne!(
            visible, raw_decimal,
            "{what}: visible text must not repeat the raw decimal"
        );
    }
}

// Issue #44 / #32: `apply_edits` updates the source name only. The registration
// form does not send a kind input, but a client can still post `source_0_kind`.
// Approving a pending `mail` source while posting `source_0_kind=document` and
// the stored source name must leave the stored kind as `mail`.
#[tokio::test]
async fn admin_post_ignores_attempt_to_change_source_kind() {
    let ts = TestServer::start().await;
    let registration = ts
        .client
        .register("imap-home", &[proposed("INBOX", "mail")])
        .await
        .expect("registration succeeds");

    let (position, stored_name, stored_kind) = registration_source(&ts.data_dir);
    assert_eq!(
        position, 0,
        "the posted source_0 fields address this source"
    );
    assert_eq!(stored_name, "INBOX");
    assert_eq!(stored_kind, "mail");
    assert!(
        query_column(&ts.data_dir, "SELECT kind FROM sources ORDER BY position").is_empty(),
        "approval has not created a source yet"
    );

    let approved = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[
                ("action", "approve"),
                ("source_0_name", stored_name.as_str()),
                ("source_0_kind", "document"),
            ],
        )
        .await
        .expect("approval request completes");
    assert_eq!(approved.status, 303, "body: {}", approved.text());

    assert_eq!(
        query_column(
            &ts.data_dir,
            "SELECT kind FROM registration_sources ORDER BY position"
        ),
        vec!["mail".to_string()],
        "registration_sources.kind stays mail"
    );
    assert_eq!(
        query_column(&ts.data_dir, "SELECT name FROM sources ORDER BY position"),
        vec![stored_name],
        "the real source name is what was stored"
    );
    assert_eq!(
        query_column(&ts.data_dir, "SELECT kind FROM sources ORDER BY position"),
        vec!["mail".to_string()],
        "sources.kind stays mail"
    );

    let sources = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "INBOX");
    assert_eq!(sources[0].kind, "mail");
}

// Issue #44: counts, byte sizes, latencies and timestamps are formatted for
// display. The raw values stay in `data-*` attributes. Visible text is compared
// with the formatter rules in `admin.rs`, not by finding the raw decimal twice.
#[tokio::test]
async fn dashboard_visible_text_matches_formatted_data_attributes() {
    // Same examples as the formatter tests in `crates/hausteich-server/src/admin.rs`.
    assert_eq!(format_count(999), "999");
    assert_eq!(format_count(1_000), "1 K");
    assert_eq!(format_count(8_829), "8.8 K");
    assert_eq!(format_bytes(999), "999 B");
    assert_eq!(format_bytes(1_000), "1 KB");
    assert_eq!(format_bytes(12_345_678), "12.3 MB");
    assert_eq!(format_duration_micros(0), "0 ms");
    assert_eq!(format_duration_micros(350_000), "350 ms");
    assert_eq!(format_duration_micros(999_000), "999 ms");
    assert_eq!(format_duration_micros(2_500_000), "2.5 s");
    assert_eq!(format_datetime_utc(1_798_255_140), "2026-12-26 03:19");
    assert_eq!(
        format_datetime_ms_utc(1_798_255_140_000),
        "2026-12-26 03:19"
    );

    let ts = TestServer::start().await;
    let registration = ts
        .client
        .register("imap-home", &[proposed("INBOX", "mail")])
        .await
        .expect("registration succeeds");
    let approved = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[("action", "approve"), ("source_0_name", "INBOX")],
        )
        .await
        .expect("approval request completes");
    assert_eq!(approved.status, 303, "body: {}", approved.text());
    let source = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources.into_iter().next().expect("one source"),
        other => panic!("expected approved, got {other:?}"),
    };

    let stored = ts
        .client
        .put_item(
            &source.id,
            "note-1",
            &source.token,
            &ItemPayload {
                version: "v1".to_string(),
                format: "text/plain".to_string(),
                text: "dashboard formatting marker".to_string(),
                ..ItemPayload::default()
            },
        )
        .await
        .expect("put item");
    assert_eq!(stored.status, 201, "body: {}", stored.text());

    let found = ts
        .client
        .post_json(
            "/v1/search",
            &serde_json::json!({"query": "formatting", "limit": 5}),
        )
        .await
        .expect("search request completes");
    assert_eq!(found.status, 200, "body: {}", found.text());

    let page = ts.client.get("/").await.expect("admin UI loads");
    assert_eq!(page.status, 200);
    let html = page.text();

    let row = element_for(&html, &format!("data-source-id=\"{}\"", source.id));
    let raw_items = attr(row, "data-item-count=\"");
    let raw_item_count: u64 = raw_items.parse().expect("numeric item count");
    assert!(raw_item_count >= 1, "the stored item is counted");
    assert_formatted_visible(
        "item count",
        &raw_items,
        &class_text(row, "items"),
        &format_count(raw_item_count),
    );

    let size_block = element_for(&html, "data-database-size-bytes=\"");
    let raw_bytes_text = attr(size_block, "data-database-size-bytes=\"");
    let raw_bytes: u64 = raw_bytes_text.parse().expect("numeric database size");
    let formatted_bytes = format_bytes(raw_bytes);
    assert!(
        raw_bytes >= 1_000 && formatted_bytes != raw_bytes_text,
        "database size {raw_bytes_text} is large enough that the display must differ from the raw decimal, got {formatted_bytes}"
    );
    assert_formatted_visible(
        "database size",
        &raw_bytes_text,
        &class_text(size_block, "database-size-bytes"),
        &formatted_bytes,
    );

    let traffic = element_for(&html, "data-search-average-latency-micros=\"");
    let raw_latency_text = attr(traffic, "data-search-average-latency-micros=\"");
    let raw_latency: u64 = raw_latency_text.parse().expect("numeric average latency");
    let raw_search_count: u64 = attr(traffic, "data-search-count=\"")
        .parse()
        .expect("numeric search count");
    assert!(raw_search_count >= 1, "the search is counted");
    assert_formatted_visible(
        "average latency",
        &raw_latency_text,
        &class_text(traffic, "search-latency-ms"),
        &format_duration_micros(raw_latency),
    );

    let raw_change_text = attr(row, "data-last-item-change=\"");
    let raw_change: i64 = raw_change_text.parse().expect("numeric last item change");
    assert!(raw_change > 0, "last item change is a timestamp");
    assert_formatted_visible(
        "last item change",
        &raw_change_text,
        &class_text(row, "last-item-change"),
        &format_datetime_ms_utc(raw_change),
    );
}

// Mirrors `format_count`, `format_bytes`, `format_duration_micros`,
// `format_datetime_utc` and `format_datetime_ms_utc` in `admin.rs`.

fn format_datetime_utc(epoch_seconds: i64) -> String {
    let days = epoch_seconds.div_euclid(86_400);
    let seconds_of_day = epoch_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

fn format_datetime_ms_utc(epoch_millis: i64) -> String {
    format_datetime_utc(epoch_millis.div_euclid(1_000))
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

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

fn scaled(value: u64, divisor: u64, suffix: &str) -> String {
    let whole = value / divisor;
    let tenths = (value % divisor) * 10 / divisor;
    if tenths == 0 {
        format!("{whole} {suffix}")
    } else {
        format!("{whole}.{tenths} {suffix}")
    }
}
