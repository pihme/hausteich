use std::time::Duration;

use hausteich_rinnsal_imap::cli;
use hausteich_rinnsal_imap::rinnsal::{RegistrationDecision, Rinnsal, SyncReport};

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
            if once {
                let report = rinnsal.sync_once(&state).await?;
                print_sync_report(&report);
                return Ok(());
            }

            let mut fetch_task = tokio::spawn({
                let rinnsal = rinnsal.clone();
                let state = state.clone();
                async move { rinnsal.serve_fetches(&state).await }
            });
            let mut next_sync = tokio::time::Instant::now();
            loop {
                tokio::select! {
                    fetch_result = &mut fetch_task => {
                        return match fetch_result {
                            Ok(Ok(())) => Err(Box::new(std::io::Error::other(
                                "fetch service stopped unexpectedly",
                            ))),
                            Ok(Err(err)) => Err(Box::new(err)),
                            Err(err) => Err(Box::new(std::io::Error::other(format!(
                                "fetch service task failed: {err}"
                            )))),
                        };
                    }
                    _ = tokio::time::sleep_until(next_sync) => {
                        let report = rinnsal.sync_once(&state).await?;
                        print_sync_report(&report);
                        next_sync = tokio::time::Instant::now() + sync_interval;
                    }
                }
            }
        }
    }
}

fn print_sync_report(report: &SyncReport) {
    for mailbox in &report.mailboxes {
        println!(
            "Synced {} message(s) for mailbox {:?} to source {} ({} delivered, {} patched, {} deleted, {} unchanged).",
            mailbox.messages,
            mailbox.mailbox,
            mailbox.source_id,
            mailbox.delivered,
            mailbox.patched,
            mailbox.deleted,
            mailbox.unchanged
        );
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
