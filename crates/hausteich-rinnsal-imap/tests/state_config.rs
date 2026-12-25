use hausteich_rinnsal_imap::config::RinnsalConfig;
use hausteich_rinnsal_imap::state::{RinnsalState, StoredSource};

#[test]
fn config_uses_defaults_and_redacts_password_in_debug() {
    let json = r#"{
        "server_url": "https://hausteich.example.test:8443",
        "fingerprint": "aa",
        "rinnsal_name": "imap-home",
        "mailboxes": [
            {
                "name": "Personal",
                "host": "imap.example.test",
                "username": "alice@example.test",
                "password": "s3cret-password",
                "folders": ["INBOX", "Archive"]
            }
        ]
    }"#;
    let config = RinnsalConfig::from_json_str(json).expect("config parses");
    assert_eq!(config.server_url, "https://hausteich.example.test:8443");
    assert_eq!(config.mailboxes.len(), 1);
    assert_eq!(config.mailboxes[0].port, 993);
    assert!(config.mailboxes[0].tls);
    assert_eq!(config.poll_interval_ms, 500);
    assert_eq!(config.sync_interval_secs, 300);
    assert_eq!(
        config.state_file,
        std::path::PathBuf::from("hausteich-rinnsal-imap-state.json")
    );
    assert!(!format!("{config:?}").contains("s3cret-password"));

    let invalid = json.replace("\"mailboxes\"", "\"other\"");
    assert!(RinnsalConfig::from_json_str(&invalid).is_err());
}

#[test]
fn state_roundtrip_protects_permissions_and_redacts_tokens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_file = dir.path().join("state").join("rinnsal.json");
    let state = RinnsalState {
        rinnsal_name: "imap-home".into(),
        sources: vec![StoredSource {
            mailbox: "Personal".into(),
            id: "src_1".into(),
            name: "Personal mailbox".into(),
            kind: "mail".into(),
            token: "tok_secret_value".into(),
        }],
    };
    state.save(&state_file).expect("state saves");
    assert!(!format!("{state:?}").contains("tok_secret_value"));

    let loaded = RinnsalState::load(&state_file)
        .expect("state loads")
        .expect("state exists");
    assert_eq!(loaded, state);
    assert_eq!(loaded.source_for_mailbox("Personal").unwrap().id, "src_1");
    assert!(loaded.source_for_mailbox("Other").is_none());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let file_mode = std::fs::metadata(&state_file)
            .expect("state metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600, "state file is only readable by the owner");
        let dir_mode = std::fs::metadata(state_file.parent().unwrap())
            .expect("state dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "state dir is only accessible by the owner");
    }

    assert!(RinnsalState::load(&dir.path().join("missing.json"))
        .expect("missing state is none")
        .is_none());
}
