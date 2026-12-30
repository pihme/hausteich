//! The mailbox as the shared fetch loop's deliverer (REQ-121).
//!
//! The loop — the held long-poll, the queued task, the retry — lives in
//! [`hausteich_rinnsal::fetch`]. This module supplies the walk: the poll the
//! IMAP Rinnsal holds for each mailbox source, how it reads one item from that
//! mailbox, and how it turns the loop's client errors into IMAP errors.

use hausteich_client::{ClientError, FetchTask, PinnedClient};
use hausteich_rinnsal::archive::ArchiveCounts;
use hausteich_rinnsal::fetch::{
    AnswerFuture, FetchDeliverer, Original as FetchedOriginal, PollFuture, ResolveFuture,
    MAX_ORIGINAL_BYTES,
};

use crate::config::MailboxConfig;
use crate::rinnsal::{Original, Rinnsal, RinnsalError};
use crate::state::StoredSource;

impl Rinnsal {
    /// One mailbox source as the shared fetch loop sees it: the poll its
    /// client holds, the mailbox it reads, and the archive counters of the
    /// task that serves it.
    ///
    /// `serve_fetches` opens this for every approved source. A test opens it
    /// itself to run the shared loop on its own task.
    #[doc(hidden)]
    pub fn fetch_deliverer(&self, source: StoredSource) -> Result<MailboxDeliverer, RinnsalError> {
        let mailbox = self
            .config
            .mailboxes
            .iter()
            .find(|mailbox| mailbox.name == source.mailbox)
            .cloned()
            .ok_or_else(|| RinnsalError::MissingSource {
                mailbox: source.mailbox.clone(),
                state_file: self.config.state_file.clone(),
            })?;
        Ok(MailboxDeliverer {
            rinnsal: self.clone(),
            mailbox,
            source,
        })
    }
}

/// The deliverer the shared loop drives for one mailbox source.
pub struct MailboxDeliverer {
    rinnsal: Rinnsal,
    mailbox: MailboxConfig,
    source: StoredSource,
}

impl MailboxDeliverer {
    /// The client this Rinnsal's poll and answers go through.
    fn client(&self) -> PinnedClient {
        self.rinnsal.client()
    }

    /// The archive counters of the task that serves this source.
    fn archive_counts(&self) -> Option<ArchiveCounts> {
        self.rinnsal.archive_counts()
    }
}

impl FetchDeliverer for MailboxDeliverer {
    fn poll(&self) -> PollFuture<'_> {
        let client = self.client();
        let source_id = self.source.id.clone();
        let token = self.source.token.clone();
        Box::pin(async move { client.long_poll_fetch(&source_id, &token).await })
    }

    fn resolve<'a>(&'a self, task: FetchTask) -> ResolveFuture<'a> {
        Box::pin(async move {
            // The walk of this mailbox, on this task, with the counter scope a
            // test shares with it.
            let counts = self.archive_counts();
            let walked = async {
                self.rinnsal
                    .original_for_task(&self.source, &self.mailbox, &task)
                    .await
                    .map(|original| original.map(fetched))
            };
            let walked: Result<Option<FetchedOriginal>, RinnsalError> = match counts {
                Some(counts) => hausteich_rinnsal::archive::counting_scope(counts, walked).await,
                None => walked.await,
            };
            match walked {
                Ok(original) => Ok(original),
                Err(error) => Err(client_error_of(error)),
            }
        })
    }

    fn answer<'a>(
        &'a self,
        task: &'a FetchTask,
        original: Option<&'a FetchedOriginal>,
    ) -> AnswerFuture<'a> {
        Box::pin(async move {
            let client = self.client();
            let source_id = self.source.id.clone();
            let token = self.source.token.clone();
            match original {
                None => {
                    client
                        .put_fetch_gone(&source_id, &task.fetch_id, &token)
                        .await
                }
                Some(original) if original.bytes.len() > MAX_ORIGINAL_BYTES => {
                    client
                        .put_fetch_too_large(
                            &source_id,
                            &task.fetch_id,
                            &token,
                            Some(original.bytes.len() as u64),
                        )
                        .await
                }
                Some(original) => {
                    client
                        .put_fetch_original(
                            &source_id,
                            &task.fetch_id,
                            &token,
                            &original.media_type,
                            &original.bytes,
                        )
                        .await
                }
            }
        })
    }

    fn token_rejected(&self, status: u16, body: String) -> ClientError {
        ClientError::Io(std::io::Error::other(RinnsalError::SourceTokenRejected {
            source_name: self.source.name.clone(),
            source_id: self.source.id.clone(),
            status,
            body,
        }))
    }
}

/// The IMAP Rinnsal's original as the shared loop hands it out.
fn fetched(original: Original) -> FetchedOriginal {
    FetchedOriginal {
        media_type: original.media_type,
        bytes: original.bytes.as_ref().clone(),
    }
}

/// A mailbox read failure as the client error the loop carries for it.
fn client_error_of(error: RinnsalError) -> ClientError {
    match error {
        RinnsalError::Client(error) => *error,
        other => ClientError::Io(std::io::Error::other(other.to_string())),
    }
}

/// The shared loop's failure as this Rinnsal reports it, for the deliverers
/// here only: a refused token names its source, and the loop carries it back
/// typed inside the client error.
pub fn fetch_failure(error: ClientError) -> RinnsalError {
    match error {
        ClientError::Io(error) => match error.downcast::<RinnsalError>() {
            Ok(refused) => refused,
            Err(error) => RinnsalError::Client(Box::new(ClientError::Io(error))),
        },
        error => RinnsalError::Client(Box::new(error)),
    }
}
