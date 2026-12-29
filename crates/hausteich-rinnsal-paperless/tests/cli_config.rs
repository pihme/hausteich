use hausteich_rinnsal_paperless::cli::{load_config, parse_args};

// TC-47: the CLI takes the config file and overrides the connection, the state
// file, the archive and the intervals, and offers one pass with --once.
#[test]
fn cli_parses_config_overrides_and_help() {
    let args = [
        "--config",
        "rinnsal-paperless.json",
        "--server-url",
        "https://hausteich.example.test:8443",
        "--fingerprint",
        "abcd",
        "--name",
        "paperless",
        "--state-file",
        "/tmp/opencode/state.json",
        "--paperless-url",
        "http://paperless.example.test:8000",
        "--paperless-token",
        "synthetic-token",
        "--poll-interval-ms",
        "25",
        "--sync-interval-secs",
        "60",
        "--once",
    ]
    .into_iter()
    .map(str::to_string);
    let cli = parse_args(args).expect("parses").expect("not help");
    assert_eq!(
        cli.config_path,
        std::path::PathBuf::from("rinnsal-paperless.json")
    );
    assert_eq!(
        cli.server_url.as_deref(),
        Some("https://hausteich.example.test:8443")
    );
    assert_eq!(cli.fingerprint.as_deref(), Some("abcd"));
    assert_eq!(cli.name.as_deref(), Some("paperless"));
    assert_eq!(
        cli.paperless_url.as_deref(),
        Some("http://paperless.example.test:8000")
    );
    assert_eq!(cli.paperless_token.as_deref(), Some("synthetic-token"));
    assert_eq!(cli.poll_interval_ms, Some(25));
    assert_eq!(cli.sync_interval_secs, Some(60));
    assert!(cli.once);

    assert!(parse_args(["--help".to_string()].into_iter())
        .unwrap()
        .is_none());
    assert!(parse_args(std::iter::empty()).is_err());
    assert!(parse_args(["--config".to_string()].into_iter()).is_err());
    assert!(parse_args(
        [
            "--config".to_string(),
            "x".to_string(),
            "--bogus".to_string()
        ]
        .into_iter()
    )
    .is_err());
}

// TC-47: the archive base URL and token come from the file or the command line,
// and the command line wins.
#[test]
fn cli_load_config_applies_overrides() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("rinnsal-paperless.json");
    std::fs::write(
        &config_path,
        r#"{
            "server_url": "https://old.example.test:8443",
            "fingerprint": "old",
            "rinnsal_name": "paperless",
            "paperless": {
                "url": "http://old-paperless.example.test:8000",
                "token": "old-synthetic-token"
            }
        }"#,
    )
    .expect("write config");
    let cli = parse_args(
        [
            "--config",
            config_path.to_str().unwrap(),
            "--server-url",
            "https://new.example.test:8443",
            "--paperless-token",
            "new-synthetic-token",
        ]
        .into_iter()
        .map(str::to_string),
    )
    .expect("parses")
    .expect("not help");
    let config = load_config(&cli).expect("config loads");
    assert_eq!(config.server_url, "https://new.example.test:8443");
    assert_eq!(config.fingerprint, "old");
    assert_eq!(
        config.paperless.url,
        "http://old-paperless.example.test:8000"
    );
    assert_eq!(config.paperless.token, "new-synthetic-token");
}
