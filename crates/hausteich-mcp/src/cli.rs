//! Command line parsing for the MCP adapter binary.

use std::path::PathBuf;

use crate::config::{resolve_config, ConfigError, McpConfig};

pub const USAGE: &str = "\
Usage: hausteich-mcp [OPTIONS]

Speak the Model Context Protocol over stdio against a pinned Hausteich server.

Options:
  --config <FILE>      JSON configuration file (server_url, fingerprint)
  --server-url <URL>   Hausteich server URL (https://...)
  --fingerprint <HEX>  Hausteich certificate SHA-256 fingerprint
  -h, --help           Show this help

Environment:
  HAUSTEICH_MCP_CONFIG   Config file path
  HAUSTEICH_SERVER_URL   Hausteich server URL
  HAUSTEICH_FINGERPRINT  Hausteich certificate SHA-256 fingerprint
";

/// Parsed command line options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cli {
    pub config_path: Option<PathBuf>,
    pub server_url: Option<String>,
    pub fingerprint: Option<String>,
}

/// Parses arguments. Returns `Ok(None)` when help was requested.
pub fn parse_args<I>(args: I) -> Result<Option<Cli>, String>
where
    I: IntoIterator<Item = String>,
{
    let mut cli = Cli::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--config" => {
                let value = args.next().ok_or("--config requires a file path")?;
                cli.config_path = Some(PathBuf::from(value));
            }
            "--server-url" => {
                cli.server_url = Some(args.next().ok_or("--server-url requires a URL")?);
            }
            "--fingerprint" => {
                cli.fingerprint = Some(args.next().ok_or("--fingerprint requires a value")?);
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Some(cli))
}

/// Loads configuration from CLI flags, the process environment and the config
/// file, applying CLI > environment > file precedence.
pub fn load_config(cli: &Cli) -> Result<McpConfig, ConfigError> {
    resolve_config(cli, |key| std::env::var(key).ok())
}
