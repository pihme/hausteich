mod common;

use common::TestServer;
use hausteich_client::{
    ApprovedSource, ClientResponse, ItemPayload, PinnedClient, ProposedSource,
    RegistrationResponse, RegistrationState,
};

fn proposed(name: &str, kind: &str) -> ProposedSource {
    ProposedSource {
        name: name.to_string(),
        kind: kind.to_string(),
    }
}

const CROSS_SITE: &[(&str, &str)] = &[
    ("origin", "https://evil.example"),
    ("sec-fetch-site", "cross-site"),
];

async fn register_one(ts: &TestServer, name: &str) -> RegistrationResponse {
    ts.client
        .register(name, &[proposed("Inbox", "mail")])
        .await
        .expect("registration succeeds")
}

async fn poll(ts: &TestServer, registration: &RegistrationResponse) -> RegistrationState {
    ts.client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
}

async fn poll_status(ts: &TestServer, registration: &RegistrationResponse) -> u16 {
    ts.client
        .send(
            "GET",
            &format!("/v1/registrations/{}", registration.registration_id),
            Some(&registration.secret),
            None,
            None,
        )
        .await
        .expect("poll completes")
        .status
}

fn approved_sources(state: RegistrationState) -> Vec<ApprovedSource> {
    match state {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    }
}

async fn approve(ts: &TestServer, registration: &RegistrationResponse) -> Vec<ApprovedSource> {
    let response = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[("action", "approve"), ("source_0_name", "Inbox")],
        )
        .await
        .expect("approve request completes");
    assert_eq!(response.status, 303, "body: {}", response.text());
    approved_sources(poll(ts, registration).await)
}

async fn dashboard(ts: &TestServer) -> String {
    let page = ts.client.get("/").await.expect("dashboard loads");
    assert_eq!(page.status, 200, "body: {}", page.text());
    page.text()
}

fn csrf_token(html: &str) -> String {
    const MARKER: &str = "name=\"csrf_token\" value=\"";
    let start = html
        .find(MARKER)
        .unwrap_or_else(|| panic!("dashboard form is missing csrf_token: {html}"))
        + MARKER.len();
    let end = html[start..].find('"').expect("csrf_token value is quoted");
    html[start..start + end].to_string()
}

async fn post_admin(
    client: &PinnedClient,
    path: &str,
    fields: &[(&str, &str)],
    extra_headers: &[(&str, &str)],
) -> ClientResponse {
    let body = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish();
    client
        .send_with_headers(
            "POST",
            path,
            None,
            Some("application/x-www-form-urlencoded"),
            extra_headers,
            Some(body.as_bytes()),
        )
        .await
        .unwrap_or_else(|err| panic!("admin post {path} failed: {err}"))
}

fn assert_forbidden(response: &ClientResponse) {
    assert_eq!(response.status, 403, "body: {}", response.text());
    assert_eq!(response.text(), "forbidden");
}

async fn put_marker(ts: &TestServer, source: &ApprovedSource) {
    let item = ItemPayload {
        version: "v1".to_string(),
        format: "text/plain".to_string(),
        text: "csrf-marker".to_string(),
        ..ItemPayload::default()
    };
    let response = ts
        .client
        .put_item(&source.id, "item-1", &source.token, &item)
        .await
        .expect("put item");
    assert_eq!(response.status, 201, "body: {}", response.text());
}

async fn marker_status(ts: &TestServer, source_id: &str) -> u16 {
    ts.client
        .get_item(source_id, "item-1")
        .await
        .expect("get item")
        .status
}

// Same-origin approve, deny and revoke keep the success status existing tests
// expect (303) and change registration or source state. `post_form` sends the
// client's own origin and no CSRF token, which is what a same-origin form does.
#[tokio::test]
async fn same_origin_approve_deny_and_revoke_change_state() {
    let ts = TestServer::start().await;

    let pending = register_one(&ts, "imap-approve").await;
    let token = csrf_token(&dashboard(&ts).await);
    let origin = ts.client.origin();
    let approved = post_admin(
        &ts.client,
        &format!("/admin/registrations/{}", pending.registration_id),
        &[
            ("action", "approve"),
            ("source_0_name", "Inbox"),
            ("csrf_token", token.as_str()),
        ],
        &[
            ("origin", origin.as_str()),
            ("sec-fetch-site", "same-origin"),
        ],
    )
    .await;
    assert_eq!(approved.status, 303, "body: {}", approved.text());
    let sources = approved_sources(poll(&ts, &pending).await);
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "Inbox");

    let denied_reg = register_one(&ts, "imap-deny").await;
    let denied = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", denied_reg.registration_id),
            &[("action", "deny")],
        )
        .await
        .expect("deny request completes");
    assert_eq!(denied.status, 303, "body: {}", denied.text());
    assert_eq!(poll(&ts, &denied_reg).await, RegistrationState::Denied);

    let action_revoke = register_one(&ts, "imap-revoke-action").await;
    approve(&ts, &action_revoke).await;
    let revoked = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", action_revoke.registration_id),
            &[("action", "revoke")],
        )
        .await
        .expect("action revoke completes");
    assert_eq!(revoked.status, 303, "body: {}", revoked.text());
    assert_eq!(poll_status(&ts, &action_revoke).await, 404);

    let slash_origin = format!("{}/", ts.client.origin());
    let registration_routes: [fn(&str) -> String; 3] = [
        |id| format!("/admin/registrations/{id}/revoke"),
        |id| format!("/admin/rinnsale/{id}/revoke"),
        |id| format!("/admin/rinnsale/{id}"),
    ];
    for path_of in registration_routes {
        let registration = register_one(&ts, "imap-revoke-route").await;
        let sources = approve(&ts, &registration).await;
        put_marker(&ts, &sources[0]).await;
        let response = post_admin(
            &ts.client,
            &path_of(&registration.registration_id),
            &[],
            &[("origin", slash_origin.as_str())],
        )
        .await;
        assert_eq!(response.status, 303, "body: {}", response.text());
        assert_eq!(poll_status(&ts, &registration).await, 404);
        assert_eq!(marker_status(&ts, &sources[0].id).await, 404);
    }

    let source_routes: [fn(&str) -> String; 2] = [
        |id| format!("/admin/sources/{id}/revoke"),
        |id| format!("/admin/sources/{id}"),
    ];
    for path_of in source_routes {
        let registration = register_one(&ts, "imap-source-revoke").await;
        let sources = approve(&ts, &registration).await;
        let source_id = sources[0].id.clone();
        put_marker(&ts, &sources[0]).await;
        let response = ts
            .client
            .post_form(&path_of(&source_id), &[])
            .await
            .expect("source revoke completes");
        assert_eq!(response.status, 303, "body: {}", response.text());
        assert_eq!(marker_status(&ts, &source_id).await, 404);
        let page = dashboard(&ts).await;
        assert!(
            !page.contains(&format!("data-source-id=\"{source_id}\"")),
            "revoked source leaves the dashboard"
        );
    }
}

// QA's cross-site approve, and the same rejection on every other admin POST,
// returns 403 and leaves the registration or source unchanged.
#[tokio::test]
async fn cross_site_admin_posts_are_rejected_without_changing_state() {
    let ts = TestServer::start().await;

    let v1_body = r#"{"name":"imap-v1","sources":[{"name":"Inbox","kind":"mail"}]}"#;
    let v1 = ts
        .client
        .send_with_headers(
            "POST",
            "/v1/registrations",
            None,
            Some("application/json"),
            CROSS_SITE,
            Some(v1_body.as_bytes()),
        )
        .await
        .expect("v1 registration completes");
    assert_eq!(v1.status, 201, "body: {}", v1.text());
    let registration: RegistrationResponse = v1.json().expect("registration json");
    assert_eq!(poll(&ts, &registration).await, RegistrationState::Pending);

    let decide = format!("/admin/registrations/{}", registration.registration_id);
    for fields in [vec![("action", "approve")], vec![("action", "deny")]] {
        let response = post_admin(&ts.client, &decide, &fields, CROSS_SITE).await;
        assert_forbidden(&response);
        assert_eq!(poll(&ts, &registration).await, RegistrationState::Pending);
    }

    let origin = ts.client.origin();
    let http_origin = format!("http://{}", origin.trim_start_matches("https://"));
    let response = post_admin(
        &ts.client,
        &decide,
        &[("action", "approve")],
        &[
            ("origin", origin.as_str()),
            ("sec-fetch-site", "cross-site"),
        ],
    )
    .await;
    assert_forbidden(&response);
    let response = post_admin(
        &ts.client,
        &decide,
        &[("action", "approve")],
        &[("origin", "https://evil.example")],
    )
    .await;
    assert_forbidden(&response);
    let response = post_admin(
        &ts.client,
        &decide,
        &[("action", "approve")],
        &[("origin", http_origin.as_str())],
    )
    .await;
    assert_forbidden(&response);
    assert_eq!(poll(&ts, &registration).await, RegistrationState::Pending);

    let sources = approve(&ts, &registration).await;
    let source = &sources[0];
    put_marker(&ts, source).await;

    let revoke_paths = [
        format!("/admin/sources/{}/revoke", source.id),
        format!("/admin/sources/{}", source.id),
        format!(
            "/admin/registrations/{}/revoke",
            registration.registration_id
        ),
        format!("/admin/rinnsale/{}/revoke", registration.registration_id),
        format!("/admin/rinnsale/{}", registration.registration_id),
    ];
    for path in &revoke_paths {
        let response = post_admin(&ts.client, path, &[], CROSS_SITE).await;
        assert_forbidden(&response);
    }
    let decide_revoke = post_admin(&ts.client, &decide, &[("action", "revoke")], CROSS_SITE).await;
    assert_forbidden(&decide_revoke);

    let still = approved_sources(poll(&ts, &registration).await);
    assert_eq!(still.len(), 1);
    assert_eq!(still[0].id, source.id);
    assert_eq!(still[0].token, source.token);
    assert_eq!(marker_status(&ts, &source.id).await, 200);
    let page = dashboard(&ts).await;
    assert!(page.contains(&format!("data-source-id=\"{}\"", source.id)));
}

#[tokio::test]
async fn admin_post_without_origin_or_token_is_rejected() {
    let ts = TestServer::start().await;
    let registration = register_one(&ts, "imap-notoken").await;
    let decide = format!("/admin/registrations/{}", registration.registration_id);

    let missing = post_admin(&ts.client, &decide, &[("action", "approve")], &[]).await;
    assert_forbidden(&missing);
    assert_eq!(poll(&ts, &registration).await, RegistrationState::Pending);

    let wrong = post_admin(
        &ts.client,
        &decide,
        &[("action", "deny"), ("csrf_token", "not-the-token")],
        &[],
    )
    .await;
    assert_forbidden(&wrong);
    assert_eq!(poll(&ts, &registration).await, RegistrationState::Pending);

    let sources = approve(&ts, &registration).await;
    let source = &sources[0];
    put_marker(&ts, source).await;
    let revoked = post_admin(
        &ts.client,
        &format!("/admin/sources/{}/revoke", source.id),
        &[],
        &[],
    )
    .await;
    assert_forbidden(&revoked);
    let still = approved_sources(poll(&ts, &registration).await);
    assert_eq!(still[0].id, source.id);
    assert_eq!(marker_status(&ts, &source.id).await, 200);
}

#[tokio::test]
async fn admin_post_without_origin_accepts_dashboard_csrf_token() {
    let ts = TestServer::start().await;
    let registration = register_one(&ts, "imap-token").await;
    let other = register_one(&ts, "imap-token-deny").await;
    let page = dashboard(&ts).await;
    assert!(page.matches("<form ").count() >= 2);
    assert_eq!(
        page.matches("<form ").count(),
        page.matches("name=\"csrf_token\"").count(),
        "every admin form embeds csrf_token"
    );
    let token = csrf_token(&page);

    let denied = post_admin(
        &ts.client,
        &format!("/admin/registrations/{}", other.registration_id),
        &[("action", "deny"), ("csrf_token", token.as_str())],
        &[],
    )
    .await;
    assert_eq!(denied.status, 303, "body: {}", denied.text());
    assert_eq!(poll(&ts, &other).await, RegistrationState::Denied);

    let approved = post_admin(
        &ts.client,
        &format!("/admin/registrations/{}", registration.registration_id),
        &[
            ("action", "approve"),
            ("source_0_name", "Inbox"),
            ("csrf_token", token.as_str()),
        ],
        &[],
    )
    .await;
    assert_eq!(approved.status, 303, "body: {}", approved.text());
    let sources = approved_sources(poll(&ts, &registration).await);
    assert_eq!(sources.len(), 1);

    let page = dashboard(&ts).await;
    assert_eq!(csrf_token(&page), token, "csrf token is process-wide");
    let revoked = post_admin(
        &ts.client,
        &format!(
            "/admin/registrations/{}/revoke",
            registration.registration_id
        ),
        &[("csrf_token", token.as_str())],
        &[],
    )
    .await;
    assert_eq!(revoked.status, 303, "body: {}", revoked.text());
    assert_eq!(poll_status(&ts, &registration).await, 404);
    assert_eq!(marker_status(&ts, &sources[0].id).await, 404);
}
