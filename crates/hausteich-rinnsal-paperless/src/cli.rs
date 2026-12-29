//! Command line parsing for the paperless-ngx Rinnsal binary.

use std::path::PathBuf;

use crate::config::{ConfigError, RinnsalConfig};

pub const USAGE: &str = "\
Usage: hausteich-rinnsal-paperless --config <FILE> [OPTIONS]

Options:
  --config <FILE>           JSON configuration file (required)
  --server-url <URL>        Override Hausteich server URL (https://...)
  --fingerprint <HEX>       Override Hausteich certificate SHA-256 fingerprint
  --name <NAME>             Override Rinnsal name
  --state-file <FILE>       Override state file path
  --paperless-url <URL>     Override the paperless-ngx archive base URL
  --paperless-token <TOK>   Override the paperless-ngx API token
  --poll-interval-ms <MS>   Override registration poll interval
  --sync-interval-secs <N>  Override sync interval
  --once                    Run one sync pass after approval and exit
  -h, --help                Show this help
";

/// Parsed command line options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cli {
    pub config_path: PathBuf,
    pub server_url: Option<String>,
    pub fingerprint: Option<String>,
    pub name: Option<String>,
    pub state_file: Option<PathBuf>,
    pub paperless_url: Option<String>,
    pub paperless_token: Option<String>,
    pub poll_interval_ms: Option<u64>,
    pub sync_interval_secs: Option<u64>,
    pub once: bool,
}

/// Parses arguments. Returns `Ok(None)` when help was requested.
pub fn parse_args<I>(args: I) -> Result<Option<Cli>, String>
where
    I: IntoIterator<Item = String>,
{
    let mut config_path: Option<PathBuf> = None;
    let mut cli = Cli::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--config" => {
                let value = args.next().ok_or("--config requires a file path")?;
                config_path = Some(PathBuf::from(value));
            }
            "--server-url" => {
                cli.server_url = Some(args.next().ok_or("--server-url requires a URL")?);
            }
            "--fingerprint" => {
                cli.fingerprint = Some(args.next().ok_or("--fingerprint requires a value")?);
            }
            "--name" => {
                cli.name = Some(args.next().ok_or("--name requires a value")?);
            }
            "--state-file" => {
                cli.state_file = Some(PathBuf::from(
                    args.next().ok_or("--state-file requires a file path")?,
                ));
            }
            "--paperless-url" => {
                cli.paperless_url = Some(args.next().ok_or("--paperless-url requires a URL")?);
            }
            "--paperless-token" => {
                cli.paperless_token =
                    Some(args.next().ok_or("--paperless-token requires a token")?);
            }
            "--poll-interval-ms" => {
                let value = args.next().ok_or("--poll-interval-ms requires a number")?;
                cli.poll_interval_ms = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --poll-interval-ms value: {value}"))?,
                );
            }
            "--sync-interval-secs" => {
                let value = args
                    .next()
                    .ok_or("--sync-interval-secs requires a number")?;
                cli.sync_interval_secs = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --sync-interval-secs value: {value}"))?,
                );
            }
            "--once" => cli.once = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    let config_path = config_path.ok_or("--config <FILE> is required")?;
    cli.config_path = config_path;
    Ok(Some(cli))
}

/// Loads the config file and applies command line overrides.
pub fn load_config(cli: &Cli) -> Result<RinnsalConfig, ConfigError> {
    let mut config = RinnsalConfig::load(&cli.config_path)?;
    if let Some(server_url) = &cli.server_url {
        config.server_url = server_url.clone();
    }
    if let Some(fingerprint) = &cli.fingerprint {
        config.fingerprint = fingerprint.clone();
    }
    if let Some(name) = &cli.name {
        config.rinnsal_name = name.clone();
    }
    if let Some(state_file) = &cli.state_file {
        config.state_file = state_file.clone();
    }
    if let Some(url) = &cli.paperless_url {
        config.paperless.url = url.clone();
    }
    if let Some(token) = &cli.paperless_token {
        config.paperless.token = token.clone();
    }
    if let Some(poll_interval_ms) = cli.poll_interval_ms {
        config.poll_interval_ms = poll_interval_ms;
    }
    if let Some(sync_interval_secs) = cli.sync_interval_secs {
        config.sync_interval_secs = sync_interval_secs;
    }
    config.validate()?;
    Ok(config)
}
