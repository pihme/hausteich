use hausteich_mcp::cli::{load_config, parse_args};
use hausteich_mcp::config::{resolve_config, ConfigError};

// TC-72: the adapter process is configured with a pinned HTTPS server URL and
// SHA-256 fingerprint through CLI flags, environment variables or a JSON config
// file, with CLI overriding environment overriding file.
#[test]
fn cli_parses_pinned_connection_options_and_help() {
    let args = [
        "--config",
        "/tmp/opencode/mcp.json",
        "--server-url",
        "https://hausteich.example.test:8443",
        "--fingerprint",
        "aa:bb:cc",
    ]
    .into_iter()
    .map(str::to_string);
    let cli = parse_args(args).expect("parses").expect("not help");
    assert_eq!(
        cli.config_path.as_deref(),
        Some(std::path::Path::new("/tmp/opencode/mcp.json"))
    );
    assert_eq!(
        cli.server_url.as_deref(),
        Some("https://hausteich.example.test:8443")
    );
    assert_eq!(cli.fingerprint.as_deref(), Some("aa:bb:cc"));

    assert!(parse_args(["--help".to_string()].into_iter())
        .unwrap()
        .is_none());
    assert!(parse_args(["--bogus".to_string()].into_iter()).is_err());
    assert!(parse_args(["--server-url".to_string()].into_iter()).is_err());
}

#[test]
fn config_resolution_precedence_and_validation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("mcp.json");
    std::fs::write(
        &config_path,
        r#"{
            "server_url": "https://file.example.test:8443",
            "fingerprint": "file-fingerprint"
        }"#,
    )
    .expect("write config");

    let cli = parse_args(
        ["--config", config_path.to_str().unwrap()]
            .into_iter()
            .map(str::to_string),
    )
    .expect("parses")
    .expect("not help");
    let env = |key: &str| match key {
        "HAUSTEICH_SERVER_URL" => Some("https://env.example.test:8443".to_string()),
        "HAUSTEICH_FINGERPRINT" => Some("env-fingerprint".to_string()),
        _ => None,
    };
    let from_file_and_env = resolve_config(&cli, env).expect("resolves");
    assert_eq!(
        from_file_and_env.server_url,
        "https://env.example.test:8443"
    );
    assert_eq!(from_file_and_env.fingerprint, "env-fingerprint");

    let cli_override = parse_args(
        [
            "--config",
            config_path.to_str().unwrap(),
            "--server-url",
            "https://cli.example.test:8443",
            "--fingerprint",
            "cli-fingerprint",
        ]
        .into_iter()
        .map(str::to_string),
    )
    .expect("parses")
    .expect("not help");
    let resolved = load_config_with(&cli_override, env).expect("resolves");
    assert_eq!(resolved.server_url, "https://cli.example.test:8443");
    assert_eq!(resolved.fingerprint, "cli-fingerprint");

    let missing = parse_args(std::iter::empty())
        .expect("parses")
        .expect("not help");
    assert!(matches!(
        resolve_config(&missing, |_| None),
        Err(ConfigError::Validation(_))
    ));
}

fn load_config_with(
    cli: &hausteich_mcp::cli::Cli,
    env: impl Fn(&str) -> Option<String>,
) -> Result<hausteich_mcp::config::McpConfig, ConfigError> {
    hausteich_mcp::config::resolve_config(cli, env)
}

#[test]
fn load_config_reads_explicit_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("mcp.json");
    std::fs::write(
        &config_path,
        r#"{
            "server_url": "https://file.example.test:8443",
            "fingerprint": "file-fingerprint"
        }"#,
    )
    .expect("write config");
    let cli = parse_args(
        ["--config", config_path.to_str().unwrap()]
            .into_iter()
            .map(str::to_string),
    )
    .expect("parses")
    .expect("not help");
    // `load_config` reads the process environment; this test only provides the
    // file so the result is independent of the CI environment.
    let config = load_config(&cli).expect("loads file config");
    assert_eq!(config.server_url, "https://file.example.test:8443");
    assert_eq!(config.fingerprint, "file-fingerprint");
}
