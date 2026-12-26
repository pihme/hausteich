mod common;

use std::time::Duration;

use common::TestServer;
use hausteich_client::{ApprovedSource, ProposedSource, RegistrationState};

fn proposed(name: &str, kind: &str) -> ProposedSource {
    ProposedSource {
        name: name.to_string(),
        kind: kind.to_string(),
    }
}

// TC-5, TC-6 (pending part): POST /v1/registrations stores a pending registration
// and returns a registration id and secret; polling with the secret answers pending.
#[tokio::test]
async fn tc_05_tc_06_register_returns_pending_registration_and_polls_pending() {
    let ts = TestServer::start().await;

    let registration = ts
        .client
        .register("imap-home", &[proposed("INBOX", "mail")])
        .await
        .expect("registration succeeds");

    assert!(!registration.registration_id.is_empty());
    assert!(!registration.secret.is_empty());

    let state = ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds");
    assert_eq!(state, RegistrationState::Pending);
}

// TC-4: one Rinnsal process can propose several mailboxes as several sources,
// and invalid proposals (no sources, unknown kind, empty names) are refused.
#[tokio::test]
async fn tc_04_registration_proposes_multiple_sources_and_validates_them() {
    let ts = TestServer::start().await;

    let registration = ts
        .client
        .register(
            "imap-laptop",
            &[
                proposed("Personal mailbox", "mail"),
                proposed("Work mailbox", "mail"),
            ],
        )
        .await
        .expect("multi-source registration succeeds");
    assert!(!registration.registration_id.is_empty());

    let page = ts.client.get("/").await.expect("admin UI loads");
    assert_eq!(page.status, 200);
    let html = page.text();
    assert!(
        html.contains("imap-laptop"),
        "admin UI lists the Rinnsal name"
    );
    assert!(html.contains("Personal mailbox"));
    assert!(html.contains("Work mailbox"));
    assert!(html.contains("source_0_name"));
    assert!(html.contains("source_1_name"));
    assert!(html.contains("value=\"mail\""));

    let no_sources = ts
        .client
        .post_json(
            "/v1/registrations",
            &serde_json::json!({"name": "empty", "sources": []}),
        )
        .await
        .expect("HTTP request completes");
    assert_eq!(no_sources.status, 422);

    let bad_kind = ts
        .client
        .post_json(
            "/v1/registrations",
            &serde_json::json!({"name": "bad", "sources": [{"name": "x", "kind": "video"}]}),
        )
        .await
        .expect("HTTP request completes");
    assert_eq!(bad_kind.status, 422);

    let empty_name = ts
        .client
        .post_json(
            "/v1/registrations",
            &serde_json::json!({"name": "bad", "sources": [{"name": "   ", "kind": "mail"}]}),
        )
        .await
        .expect("HTTP request completes");
    assert_eq!(empty_name.status, 422);
}

// TC-6, TC-7: the admin UI shows a pending registration, lets the owner edit
// proposed source names and kinds, and approves or denies it. Polling answers
// approved with sources+tokens or denied.
#[tokio::test]
async fn tc_06_tc_07_admin_edits_approves_and_denies_registrations() {
    let ts = TestServer::start().await;

    let approved_registration = ts
        .client
        .register(
            "imap-home",
            &[proposed("INBOX", "mail"), proposed("Archive", "mail")],
        )
        .await
        .expect("registration succeeds");

    let page = ts.client.get("/").await.expect("admin UI loads");
    let html = page.text();
    assert!(html.contains("imap-home"));
    assert!(html.contains("INBOX"));
    assert!(html.contains("Archive"));

    // Save edited source names and kinds while the registration stays pending.
    let saved = ts
        .client
        .post_form(
            &format!(
                "/admin/registrations/{}",
                approved_registration.registration_id
            ),
            &[
                ("action", "save"),
                ("source_0_name", "Home mailbox"),
                ("source_0_kind", "mail"),
                ("source_1_name", "Document archive"),
                ("source_1_kind", "document"),
            ],
        )
        .await
        .expect("save succeeds");
    assert_eq!(saved.status, 303);

    let state = ts
        .client
        .poll_registration(
            &approved_registration.registration_id,
            &approved_registration.secret,
        )
        .await
        .expect("poll succeeds");
    assert_eq!(state, RegistrationState::Pending);

    let page = ts.client.get("/").await.expect("admin UI loads");
    let html = page.text();
    assert!(html.contains("Home mailbox"));
    assert!(html.contains("Document archive"));
    assert!(!html.contains(">INBOX<"));

    // Approve with another edit; the approved answer carries the edited sources
    // and one distinct token per source (TC-8).
    let approved = ts
        .client
        .post_form(
            &format!(
                "/admin/registrations/{}",
                approved_registration.registration_id
            ),
            &[
                ("action", "approve"),
                ("source_0_name", "Home mailbox"),
                ("source_0_kind", "mail"),
                ("source_1_name", "Scanned archive"),
                ("source_1_kind", "document"),
            ],
        )
        .await
        .expect("approval succeeds");
    assert_eq!(approved.status, 303);

    let answer = ts
        .client
        .poll_registration(
            &approved_registration.registration_id,
            &approved_registration.secret,
        )
        .await
        .expect("poll succeeds");
    let sources = match answer {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].name, "Home mailbox");
    assert_eq!(sources[0].kind, "mail");
    assert_eq!(sources[1].name, "Scanned archive");
    assert_eq!(sources[1].kind, "document");
    assert_ne!(sources[0].id, sources[1].id);
    assert!(!sources[0].token.is_empty());
    assert!(!sources[1].token.is_empty());
    assert_ne!(sources[0].token, sources[1].token);

    let page = ts.client.get("/").await.expect("admin UI loads");
    let html = page.text();
    let pending_section = html
        .split("<section id=\"pending-registrations\">")
        .nth(1)
        .and_then(|rest| rest.split("</section>").next())
        .expect("pending registrations section");
    assert!(
        !pending_section.contains("imap-home"),
        "approved registration leaves pending list"
    );

    // A second registration is denied by the owner and polling reports denied.
    let denied_registration = ts
        .client
        .register("imap-untrusted", &[proposed("Temp mailbox", "mail")])
        .await
        .expect("registration succeeds");
    let denied = ts
        .client
        .post_form(
            &format!(
                "/admin/registrations/{}",
                denied_registration.registration_id
            ),
            &[
                ("action", "deny"),
                ("source_0_name", "Temp mailbox"),
                ("source_0_kind", "mail"),
            ],
        )
        .await
        .expect("denial succeeds");
    assert_eq!(denied.status, 303);

    let answer = ts
        .client
        .poll_registration(
            &denied_registration.registration_id,
            &denied_registration.secret,
        )
        .await
        .expect("poll succeeds");
    assert_eq!(answer, RegistrationState::Denied);

    let page = ts.client.get("/").await.expect("admin UI loads");
    assert!(!page.text().contains("imap-untrusted"));
}

// TC-8, TC-9, TC-86: approval returns one token per source; a source token can
// write only to its own source, while another source or an invalid token is
// rejected before intake validation runs.
#[tokio::test]
async fn tc_08_token_isolation_between_sources() {
    let ts = TestServer::start().await;
    let registration = ts
        .client
        .register(
            "imap-home",
            &[proposed("Personal", "mail"), proposed("Work", "mail")],
        )
        .await
        .expect("registration succeeds");

    let approved = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[
                ("action", "approve"),
                ("source_0_name", "Personal"),
                ("source_0_kind", "mail"),
                ("source_1_name", "Work"),
                ("source_1_kind", "mail"),
            ],
        )
        .await
        .expect("approval succeeds");
    assert_eq!(approved.status, 303);

    let sources = match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    };

    let own_path = format!("/v1/sources/{}/items/msg-1", sources[0].id);
    let other_path = format!("/v1/sources/{}/items/msg-1", sources[1].id);

    // Token for source 0 accepted on source 0.
    let own_body = serde_json::to_vec(&serde_json::json!({
        "version": "v1",
        "format": "text/plain",
        "text": "hello from source zero"
    }))
    .expect("JSON body");
    let own = ts
        .client
        .send(
            "PUT",
            &own_path,
            Some(&sources[0].token),
            Some("application/json"),
            Some(&own_body),
        )
        .await
        .expect("request completes");
    assert_eq!(own.status, 201, "authorized write is accepted as intake");

    // Token for source 0 rejected on source 1.
    let cross = ts
        .client
        .send(
            "PUT",
            &other_path,
            Some(&sources[0].token),
            None,
            Some(b"{}"),
        )
        .await
        .expect("request completes");
    assert_eq!(cross.status, 403);

    // Token for source 1 rejected on source 0.
    let cross_back = ts
        .client
        .send("PUT", &own_path, Some(&sources[1].token), None, Some(b"{}"))
        .await
        .expect("request completes");
    assert_eq!(cross_back.status, 403);

    // Missing and bogus tokens are unauthenticated.
    let missing = ts
        .client
        .send("PUT", &own_path, None, None, Some(b"{}"))
        .await
        .expect("request completes");
    assert_eq!(missing.status, 401);

    let bogus = ts
        .client
        .send("PUT", &own_path, Some("not-a-token"), None, Some(b"{}"))
        .await
        .expect("request completes");
    assert_eq!(bogus.status, 401);
}

// TC-8, TC-9: a source token from one Rinnsal cannot write to a source of another
// Rinnsal.
#[tokio::test]
async fn tc_08_token_from_another_rinnsal_is_rejected() {
    let ts = TestServer::start().await;
    let first = ts
        .client
        .register("imap-a", &[proposed("A", "mail")])
        .await
        .expect("registration succeeds");
    let second = ts
        .client
        .register("imap-b", &[proposed("B", "mail")])
        .await
        .expect("registration succeeds");

    for (registration, name) in [(&first, "A"), (&second, "B")] {
        let response = ts
            .client
            .post_form(
                &format!("/admin/registrations/{}", registration.registration_id),
                &[
                    ("action", "approve"),
                    ("source_0_name", name),
                    ("source_0_kind", "mail"),
                ],
            )
            .await
            .expect("approval request completes");
        assert_eq!(response.status, 303);
    }

    let sources_a = approved_sources(&ts, &first).await;
    let sources_b = approved_sources(&ts, &second).await;
    let path_b = format!("/v1/sources/{}/items/msg", sources_b[0].id);
    let response = ts
        .client
        .send("PUT", &path_b, Some(&sources_a[0].token), None, Some(b"{}"))
        .await
        .expect("request completes");
    assert_eq!(response.status, 403);
}

async fn approved_sources(
    ts: &TestServer,
    registration: &hausteich_client::RegistrationResponse,
) -> Vec<ApprovedSource> {
    match ts
        .client
        .poll_registration(&registration.registration_id, &registration.secret)
        .await
        .expect("poll succeeds")
    {
        RegistrationState::Approved { sources } => sources,
        other => panic!("expected approved, got {other:?}"),
    }
}

// TC-9, TC-87: a Rinnsal registers, waits for the owner, and exits when denied;
// a denied registration cannot later be approved.
#[tokio::test]
async fn tc_09_tc_87_denied_rinnsal_exits_and_cannot_be_approved_later() {
    let ts = TestServer::start().await;
    let registration = ts
        .client
        .register("imap-home", &[proposed("INBOX", "mail")])
        .await
        .expect("registration succeeds");

    let waiter_client = ts.client.clone();
    let waiter_registration = registration.clone();
    let waiter = tokio::spawn(async move {
        waiter_client
            .wait_for_decision(&waiter_registration, Duration::from_millis(10))
            .await
    });

    tokio::time::sleep(Duration::from_millis(30)).await;
    let denied = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[
                ("action", "deny"),
                ("source_0_name", "INBOX"),
                ("source_0_kind", "mail"),
            ],
        )
        .await
        .expect("denial succeeds");
    assert_eq!(denied.status, 303);

    let outcome = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("waiter exits after denial")
        .expect("waiter task succeeds")
        .expect("poll succeeds");
    assert_eq!(outcome, RegistrationState::Denied);

    let approve_later = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", registration.registration_id),
            &[
                ("action", "approve"),
                ("source_0_name", "INBOX"),
                ("source_0_kind", "mail"),
            ],
        )
        .await
        .expect("request completes");
    assert_eq!(
        approve_later.status, 200,
        "decision errors render the dashboard"
    );
    assert!(
        approve_later.text().contains("registration is not pending"),
        "error message is shown in place"
    );
}

// TC-6: polling requires the registration secret; wrong or missing secrets get 401.
#[tokio::test]
async fn tc_06_poll_requires_the_registration_secret() {
    let ts = TestServer::start().await;
    let registration = ts
        .client
        .register("imap-home", &[proposed("INBOX", "mail")])
        .await
        .expect("registration succeeds");

    let no_auth = ts
        .client
        .get(&format!(
            "/v1/registrations/{}",
            registration.registration_id
        ))
        .await
        .expect("request completes");
    assert_eq!(no_auth.status, 401);

    let wrong_secret = ts
        .client
        .send(
            "GET",
            &format!("/v1/registrations/{}", registration.registration_id),
            Some("wrong-secret"),
            None,
            None,
        )
        .await
        .expect("request completes");
    assert_eq!(wrong_secret.status, 401);

    let unknown = ts
        .client
        .poll_registration("reg_does_not_exist", &registration.secret)
        .await
        .expect_err("unknown registration fails");
    assert!(
        matches!(
            unknown,
            hausteich_client::ClientError::UnexpectedStatus { status: 404, .. }
        ),
        "unexpected error: {unknown}"
    );
}
