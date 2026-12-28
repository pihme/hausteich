use hausteich_rinnsal_imap::mail::parse_message;
use serde_json::json;
use sha2::{Digest, Sha256};

/// The id an attachment item gets: its parent's id, `~`, the hash of its name.
fn attachment_id(parent: &str, name: &str) -> String {
    let digest = Sha256::digest(name.as_bytes());
    let mut hex = String::new();
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("{parent}~{hex}")
}

// TC-15, TC-35: HTML body is delivered as text/html when present with quoted
// replies and signatures unchanged; metadata and custom fields are filled.
#[test]
fn tc_15_tc_35_html_message_maps_all_fields_and_keeps_quotes_and_signature() {
    let raw = concat!(
        "MIME-Version: 1.0\r\n",
        "From: Alice Example <alice@example.test>\r\n",
        "To: Bob <bob@example.test>\r\n",
        "Cc: carol@example.test\r\n",
        "Date: Sat, 14 Mar 2026 10:26:53 +0100\r\n",
        "Subject: =?UTF-8?Q?Heat_pump_offer_=E2=82=AC?=\r\n",
        "Message-ID: <offer-1@example.test>\r\n",
        "In-Reply-To: <parent-1@example.test>\r\n",
        "References: <root-1@example.test> <parent-1@example.test>\r\n",
        "Content-Type: multipart/mixed; boundary=\"mix\"\r\n",
        "\r\n",
        "--mix\r\n",
        "Content-Type: multipart/alternative; boundary=\"alt\"\r\n",
        "\r\n",
        "--alt\r\n",
        "Content-Type: text/plain; charset=\"utf-8\"\r\n",
        "Content-Transfer-Encoding: quoted-printable\r\n",
        "\r\n",
        "Plain line.\r\n",
        "> quoted reply\r\n",
        "--=20\r\n",
        "Signature=20Line\r\n",
        "\r\n",
        "--alt\r\n",
        "Content-Type: text/html; charset=\"utf-8\"\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "PGh0bWw+PGJvZHk+PHA+SGVsbG8gJmFtcDsgd2VsY29tZS48L3A+PGJsb2NrcXVvdGU+T2xkIHF1b3RlZCByZXBseTwvYmxvY2txdW90ZT48cD4tLSA8YnI+U2lnbmF0dXJlIExpbmU8L3A+PC9ib2R5PjwvaHRtbD4=\r\n",
        "--alt--\r\n",
        "--mix\r\n",
        "Content-Type: application/pdf; name=\"offer.pdf\"\r\n",
        "Content-Disposition: attachment; filename=\"offer.pdf\"\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "JVBERi0xLjQgZmFrZQo=\r\n",
        "--mix--\r\n",
    );

    let parsed = parse_message(
        raw.as_bytes(),
        "INBOX/Offers",
        &["\\Seen".to_string(), "\\Answered".to_string()],
    )
    .expect("message parses");

    assert_eq!(parsed.folder, "INBOX/Offers");
    assert_eq!(parsed.flags, vec!["\\Seen", "\\Answered"]);
    assert_eq!(
        parsed.item_id, "msg-208b9e55bb4dba7cbb083424d6731162b604efa565e3a3d828b97747ecd687d0",
        "id is derived from the message id"
    );

    let payload = &parsed.payload;
    assert_eq!(payload.format, "text/html");
    assert_eq!(
        payload.text,
        "<html><body><p>Hello &amp; welcome.</p><blockquote>Old quoted reply</blockquote><p>-- <br>Signature Line</p></body></html>"
    );
    assert_eq!(payload.title.as_deref(), Some("Heat pump offer €"));
    assert_eq!(
        payload.author.as_deref(),
        Some("Alice Example <alice@example.test>")
    );
    assert_eq!(payload.date.as_deref(), Some("2026-03-14T09:26:53Z"));
    assert_eq!(payload.container.as_deref(), Some("INBOX/Offers"));
    assert_eq!(payload.locator.as_deref(), Some("offer-1@example.test"));
    assert!(payload.tags.is_empty(), "mail tags are not the flags");
    assert_eq!(
        payload.fields.get("flags"),
        Some(&json!(["\\Seen", "\\Answered"]))
    );
    assert_eq!(
        payload.fields.get("recipients"),
        Some(&json!(["bob@example.test", "carol@example.test"]))
    );
    assert_eq!(
        payload.fields.get("thread"),
        Some(&json!("root-1@example.test"))
    );
    assert_eq!(
        payload.fields.get("attachments"),
        Some(&json!([{
            "name": "offer.pdf",
            "media_type": "application/pdf",
            "size": 14,
            "id": attachment_id(&parsed.item_id, "offer.pdf"),
        }]))
    );
}

// TC-34: the item id survives folder moves while the version follows the
// folder alone, so a flag change leaves it untouched; messages without a
// message id get a deterministic id.
#[test]
fn tc_34_item_id_is_stable_across_folders_and_version_tracks_the_folder() {
    let raw = concat!(
        "From: Alice <alice@example.test>\r\n",
        "To: bob@example.test\r\n",
        "Date: Sat, 14 Mar 2026 10:26:53 +0100\r\n",
        "Subject: Plain subject\r\n",
        "Message-ID: <stable-1@example.test>\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "\r\n",
        "Hello plain.\r\n",
        "> quoted reply stays\r\n",
        "-- \r\n",
        "Signature stays\r\n",
    );

    let inbox = parse_message(raw.as_bytes(), "INBOX", &["\\Seen".into()]).expect("parses");
    let archive =
        parse_message(raw.as_bytes(), "Archive/2026", &["\\Seen".into()]).expect("parses");
    let flagged = parse_message(raw.as_bytes(), "INBOX", &[]).expect("parses");
    let reordered_flags = parse_message(
        raw.as_bytes(),
        "INBOX",
        &["\\Answered".into(), "\\Seen".into()],
    )
    .expect("parses");
    let same_flags = parse_message(
        raw.as_bytes(),
        "INBOX",
        &["\\Seen".into(), "\\Answered".into()],
    )
    .expect("parses");

    assert_eq!(inbox.item_id, archive.item_id);
    assert_eq!(inbox.item_id, flagged.item_id);
    assert_ne!(
        inbox.payload.version, archive.payload.version,
        "a folder move changes the version"
    );
    assert_eq!(
        inbox.payload.version, flagged.payload.version,
        "a flag change does not change the version"
    );
    assert_eq!(
        inbox.payload.version, reordered_flags.payload.version,
        "the flag set does not change the version"
    );
    assert_eq!(
        reordered_flags.payload.version, same_flags.payload.version,
        "flag order does not affect the version"
    );
    assert_eq!(
        flagged.payload.fields.get("flags"),
        Some(&json!([])),
        "the flags travel as the custom field `flags`"
    );
    assert!(flagged.payload.tags.is_empty());

    // A server rewrite with the same message id and folder must not change the
    // version even when the raw RFC 822 bytes differ.
    let rewritten = concat!(
        "Message-ID: <stable-1@example.test>\r\n",
        "Subject: Plain subject\r\n",
        "Date: Sat, 14 Mar 2026 10:26:53 +0100\r\n",
        "To: bob@example.test\r\n",
        "From: Alice <alice@example.test>\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "SGVsbG8gcGxhaW4uDQo+IHF1b3RlZCByZXBseSBzdGF5cw0KLS0gDQpTaWduYXR1cmUgc3RheXMNCg==\r\n",
    );
    let rewritten_inbox =
        parse_message(rewritten.as_bytes(), "INBOX", &["\\Seen".into()]).expect("parses");
    assert_eq!(inbox.item_id, rewritten_inbox.item_id);
    assert_eq!(
        inbox.payload.version, rewritten_inbox.payload.version,
        "raw message rewrites do not change the version"
    );
    assert_eq!(inbox.payload.format, "text/plain");
    assert_eq!(
        inbox.payload.text,
        "Hello plain.\r\n> quoted reply stays\r\n-- \r\nSignature stays\r\n"
    );
    assert_eq!(
        inbox.payload.locator.as_deref(),
        Some("stable-1@example.test")
    );

    let no_id_a = concat!(
        "From: Alice <alice@example.test>\r\n",
        "Subject: No id\r\n",
        "Content-Type: text/plain\r\n",
        "\r\n",
        "same body\r\n",
    );
    let first = parse_message(no_id_a.as_bytes(), "INBOX", &[]).expect("parses");
    let second = parse_message(no_id_a.as_bytes(), "Archive", &["\\Seen".into()]).expect("parses");
    let other = parse_message(
        concat!(
            "From: Alice <alice@example.test>\r\n",
            "Subject: Other\r\n",
            "Content-Type: text/plain\r\n",
            "\r\n",
            "different body\r\n",
        )
        .as_bytes(),
        "INBOX",
        &[],
    )
    .expect("parses");
    assert!(first.item_id.starts_with("raw-"));
    assert_eq!(first.item_id, second.item_id);
    assert_ne!(first.item_id, other.item_id);
    assert_eq!(first.payload.locator, None);
}

// TC-15, TC-35, TC-36, TC-102: multipart/related embeds an inline picture and
// multipart/mixed carries a text attachment; every attachment is listed in the
// manifest with decoded filename, media type, decoded byte size and the id its
// item would have.
#[test]
fn tc_15_tc_35_tc_36_mime_related_mixed_and_attachment_manifest() {
    let raw = concat!(
        "From: Alice <alice@example.test>\r\n",
        "To: bob@example.test\r\n",
        "Date: Sat, 14 Mar 2026 10:26:53 +0000\r\n",
        "Subject: Related and mixed\r\n",
        "Message-ID: <mime-1@example.test>\r\n",
        "Content-Type: multipart/mixed; boundary=\"outer\"\r\n",
        "\r\n",
        "--outer\r\n",
        "Content-Type: multipart/related; boundary=\"inner\"\r\n",
        "\r\n",
        "--inner\r\n",
        "Content-Type: text/html; charset=utf-8\r\n",
        "Content-Transfer-Encoding: quoted-printable\r\n",
        "\r\n",
        "<p>See diagram =E2=82=AC</p>\r\n",
        "--inner\r\n",
        "Content-Type: image/png\r\n",
        "Content-Disposition: inline; filename*=utf-8''diagram%20%E2%82%AC.png\r\n",
        "Content-ID: <diagram@example.test>\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "iVBORw0KGgpmYWtlcG5nZGF0YQ==\r\n",
        "--inner--\r\n",
        "--outer\r\n",
        "Content-Type: text/csv; name=\"list.csv\"\r\n",
        "Content-Disposition: attachment; filename=\"list.csv\"\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "bGluZSBvbmUKbGluZSB0d28K\r\n",
        "--outer--\r\n",
    );

    let parsed = parse_message(raw.as_bytes(), "INBOX", &[]).expect("message parses");
    assert_eq!(parsed.payload.format, "text/html");
    assert_eq!(parsed.payload.text, "<p>See diagram €</p>");
    assert_eq!(
        parsed.payload.fields.get("attachments"),
        Some(&json!([
            {
                "name": "diagram €.png",
                "media_type": "image/png",
                "size": 19,
                "id": attachment_id(&parsed.item_id, "diagram €.png"),
            },
            {
                "name": "list.csv",
                "media_type": "text/csv",
                "size": 18,
                "id": attachment_id(&parsed.item_id, "list.csv"),
            }
        ]))
    );
    assert_eq!(
        parsed.payload.fields.get("thread"),
        Some(&json!("mime-1@example.test"))
    );
    assert_eq!(
        parsed.payload.fields.get("recipients"),
        Some(&json!(["bob@example.test"]))
    );
}
