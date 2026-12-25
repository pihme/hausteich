use hausteich_client::PinnedClient;
use hausteich_mcp::{cli, mcp};

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("hausteich-mcp: {err}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = match cli::parse_args(std::env::args().skip(1)).map_err(RunError::Cli)? {
        Some(cli) => cli,
        None => {
            print!("{}", cli::USAGE);
            return Ok(());
        }
    };
    let config = cli::load_config(&cli)?;
    let client = PinnedClient::new(&config.server_url, &config.fingerprint)?;
    mcp::serve_stdio(client).await?;
    Ok(())
}

#[derive(Debug)]
enum RunError {
    Cli(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cli(message) => write!(f, "{message}\n\n{}", cli::USAGE),
        }
    }
}

impl std::error::Error for RunError {}
