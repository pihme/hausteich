use std::path::Path;

use hausteich_rinnsal_paperless::config::{ConfigError, RinnsalConfig};
use hausteich_rinnsal_paperless::state::{RinnsalState, StoredSource};

// TC-47: the example config is what the Rinnsal starts from: one archive named
// paperless, a sync every 300 seconds, and an archive base URL and token.
#[test]
fn the_example_config_is_complete_and_valid() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("rinnsal-paperless.example.json");
    let config = RinnsalConfig::load(&path).expect("the example config loads");
    config.validate().expect("the example config is valid");
    assert_eq!(config.rinnsal_name, "paperless");
    assert_eq!(config.sync_interval_secs, 300);
    assert_eq!(config.poll_interval_ms, 500);
    assert!(config.paperless.url.starts_with("http"));
    assert!(!config.paperless.token.is_empty());
    assert!(
        !format!("{config:?}").contains(&config.paperless.token),
        "the token is redacted"
    );
}

// TC-47: the sync interval and the archive connection have the defaults the
// ticket names when the file leaves them out.
#[test]
fn defaults_are_the_example_values() {
    let json = r#"{
        "server_url": "https://hausteich.example.test:8443",
        "fingerprint": "aa",
        "rinnsal_name": "paperless",
        "paperless": {
            "url": "http://paperless.example.test:8000",
            "token": "synthetic-token"
        }
    }"#;
    let config = RinnsalConfig::from_json_str(json).expect("config parses");
    assert_eq!(config.sync_interval_secs, 300);
    assert_eq!(config.poll_interval_ms, 500);
    assert_eq!(
        config.state_file,
        std::path::PathBuf::from("hausteich-rinnsal-paperless-state.json")
    );
    assert!(!format!("{config:?}").contains("synthetic-token"));
}

// TC-47: a config file that is missing, unreadable or lacks a required key
// keeps the process from starting.
#[test]
fn a_missing_file_or_key_keeps_the_process_from_starting() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = RinnsalConfig::load(&dir.path().join("not-there.json"));
    assert!(
        matches!(missing, Err(ConfigError::Read { .. })),
        "a missing file is an error: {missing:?}"
    );

    let complete = r#"{
        "server_url": "https://hausteich.example.test:8443",
        "fingerprint": "aa",
        "rinnsal_name": "paperless",
        "paperless": {
            "url": "http://paperless.example.test:8000",
            "token": "synthetic-token"
        }
    }"#;
    for key in [
        "\"server_url\": \"https://hausteich.example.test:8443\",",
        "\"fingerprint\": \"aa\",",
        "\"rinnsal_name\": \"paperless\",",
        "\"paperless\": {",
    ] {
        let without = complete.replace(key, "");
        assert!(
            RinnsalConfig::from_json_str(&without).is_err(),
            "the key {key} is required"
        );
    }
    let without_url = complete.replace("\"url\": \"http://paperless.example.test:8000\",", "");
    assert!(RinnsalConfig::from_json_str(&without_url).is_err());
    let without_token = complete.replace("\"token\": \"synthetic-token\"", "");
    assert!(RinnsalConfig::from_json_str(&without_token).is_err());

    // An empty value the file does carry fails validation instead.
    let blank_token =
        RinnsalConfig::from_json_str(&complete.replace("synthetic-token", "   ")).expect("parses");
    assert!(matches!(
        blank_token.validate(),
        Err(ConfigError::Validation(_))
    ));
    let not_a_url = RinnsalConfig::from_json_str(&complete.replace(
        "http://paperless.example.test:8000",
        "paperless.example.test",
    ))
    .expect("parses");
    assert!(matches!(
        not_a_url.validate(),
        Err(ConfigError::Validation(_))
    ));
}

// TC-47: the approved source's token is kept in a state file only its owner can
// read, and it is redacted everywhere it could be printed.
#[test]
fn state_roundtrip_protects_permissions_and_redacts_tokens() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_file = dir.path().join("state").join("paperless.json");
    let state = RinnsalState {
        rinnsal_name: "paperless".into(),
        sources: vec![StoredSource {
            paperless: "paperless".into(),
            id: "src_1".into(),
            name: "paperless".into(),
            kind: "document".into(),
            token: "tok_secret_value".into(),
        }],
    };
    state.save(&state_file).expect("state saves");
    assert!(!format!("{state:?}").contains("tok_secret_value"));

    let loaded = RinnsalState::load(&state_file)
        .expect("state loads")
        .expect("state exists");
    assert_eq!(loaded, state);
    assert_eq!(loaded.source_for("paperless").unwrap().id, "src_1");
    assert!(loaded.source_for("other").is_none());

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
