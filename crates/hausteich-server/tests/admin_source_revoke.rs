mod common;

use common::TestServer;
use hausteich_client::{ProposedSource, RegistrationState};

fn proposed(name: &str, kind: &str) -> ProposedSource {
    ProposedSource {
        name: name.to_string(),
        kind: kind.to_string(),
    }
}

// Issue #42: revoking a source that does not exist, or that was already
// revoked, is HTTP 404 with a plain-text message. Revoking a live source
// still succeeds.
#[tokio::test]
async fn revoke_missing_or_already_revoked_source_returns_404() {
    let ts = TestServer::start().await;

    let missing = ts
        .client
        .post_form("/admin/sources/src_missing/revoke", &[])
        .await
        .expect("request completes");
    assert_eq!(missing.status, 404, "body: {}", missing.text());
    assert_eq!(missing.text(), "source not found");

    let registration = ts
        .client
        .register("imap-home", &[proposed("Personal", "mail")])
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
            ],
        )
        .await
        .expect("approval succeeds");
    assert_eq!(approved.status, 303, "body: {}", approved.text());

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
    let source_id = &sources[0].id;

    let revoked = ts
        .client
        .post_form(&format!("/admin/sources/{source_id}/revoke"), &[])
        .await
        .expect("revoke request completes");
    assert_eq!(revoked.status, 303, "body: {}", revoked.text());

    let page = ts.client.get("/").await.expect("dashboard loads");
    assert_eq!(page.status, 200);
    assert!(
        !page
            .text()
            .contains(&format!("data-source-id=\"{source_id}\"")),
        "revoked source leaves the dashboard"
    );

    let again = ts
        .client
        .post_form(&format!("/admin/sources/{source_id}/revoke"), &[])
        .await
        .expect("second revoke request completes");
    assert_eq!(again.status, 404, "body: {}", again.text());
    assert_eq!(again.text(), "source not found");
}
