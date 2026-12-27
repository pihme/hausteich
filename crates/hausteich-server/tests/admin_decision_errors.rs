mod common;

use common::TestServer;
use hausteich_client::ProposedSource;

fn proposed(name: &str, kind: &str) -> ProposedSource {
    ProposedSource {
        name: name.to_string(),
        kind: kind.to_string(),
    }
}

// Issue #34: a decision (Approve/Deny) that does not complete cleanly must not
// land the owner on a bare, context-free error page. Instead the admin
// dashboard is rendered with the error shown in place and a way back.
#[tokio::test]
async fn decision_error_renders_the_dashboard_with_context() {
    let ts = TestServer::start().await;

    // Approving a registration that does not exist shows the error on the dashboard.
    let missing = ts
        .client
        .post_form(
            "/admin/registrations/reg_missing",
            &[
                ("action", "approve"),
                ("source_0_name", "INBOX"),
                ("source_0_kind", "mail"),
            ],
        )
        .await
        .expect("request completes");
    assert_eq!(
        missing.status, 200,
        "decision errors render the dashboard page"
    );
    let html = missing.text();
    assert!(
        html.contains("<h1>Hausteich Admin</h1>"),
        "dashboard is rendered"
    );
    assert!(
        html.contains("registration not found"),
        "error message is shown in place"
    );
    assert!(
        html.contains("<a href=\"/\">"),
        "dashboard provides a way back"
    );

    // Approving a registration that was already denied shows the error in place.
    let denied = ts
        .client
        .register("imap-untrusted", &[proposed("Temp mailbox", "mail")])
        .await
        .expect("registration succeeds");
    ts.client
        .post_form(
            &format!("/admin/registrations/{}", denied.registration_id),
            &[
                ("action", "deny"),
                ("source_0_name", "Temp mailbox"),
                ("source_0_kind", "mail"),
            ],
        )
        .await
        .expect("denial succeeds");

    let approve_again = ts
        .client
        .post_form(
            &format!("/admin/registrations/{}", denied.registration_id),
            &[
                ("action", "approve"),
                ("source_0_name", "Temp mailbox"),
                ("source_0_kind", "mail"),
            ],
        )
        .await
        .expect("request completes");
    assert_eq!(
        approve_again.status, 200,
        "decision errors render the dashboard page"
    );
    let html = approve_again.text();
    assert!(
        html.contains("<h1>Hausteich Admin</h1>"),
        "dashboard is rendered"
    );
    assert!(
        html.contains("registration is not pending"),
        "error message is shown in place"
    );
    assert!(
        !html.contains("imap-untrusted"),
        "denied registration stays out of the pending list"
    );
}
