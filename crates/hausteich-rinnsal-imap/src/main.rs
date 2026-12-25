use std::time::Duration;

use hausteich_rinnsal_imap::cli;
use hausteich_rinnsal_imap::rinnsal::{RegistrationDecision, Rinnsal};

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("hausteich-rinnsal-imap: {err}");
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
    let poll_interval = Duration::from_millis(config.poll_interval_ms);
    let sync_interval = Duration::from_secs(config.sync_interval_secs);
    let once = cli.once;

    let rinnsal = Rinnsal::new(config)?;
    match rinnsal.load_or_register(poll_interval).await? {
        RegistrationDecision::Denied => {
            println!("Hausteich denied the registration; exiting.");
            Ok(())
        }
        RegistrationDecision::Approved(state) => {
            println!(
                "Registration approved for {} mailbox(es).",
                state.sources.len()
            );
            loop {
                let report = rinnsal.sync_once(&state).await?;
                for mailbox in &report.mailboxes {
                    println!(
                        "Synced {} message(s) for mailbox {:?} to source {} ({} delivered, {} deleted, {} unchanged).",
                        mailbox.messages,
                        mailbox.mailbox,
                        mailbox.source_id,
                        mailbox.delivered,
                        mailbox.deleted,
                        mailbox.unchanged
                    );
                }
                if once {
                    return Ok(());
                }
                tokio::time::sleep(sync_interval).await;
            }
        }
    }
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
