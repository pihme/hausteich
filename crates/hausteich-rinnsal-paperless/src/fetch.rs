//! The archive as the shared fetch loop's deliverer (REQ-121).
//!
//! The loop — the held long-poll, the queued task, the retry — lives in
//! [`hausteich_rinnsal::fetch`]. This module supplies the walk: the poll this
//! Rinnsal holds for its document source, how it reads one uploaded file from
//! the archive, and how it turns the loop's client errors into its own errors.

use hausteich_client::{ClientError, FetchTask, PinnedClient};
use hausteich_rinnsal::fetch::{
    AnswerFuture, FetchDeliverer, Original as FetchedOriginal, PollFuture, ResolveFuture,
    MAX_ORIGINAL_BYTES,
};

use crate::rinnsal::{Rinnsal, RinnsalError};
use crate::state::StoredSource;

impl Rinnsal {
    /// Serves the original fetch for the one approved source in `state` until a
    /// fatal error occurs or the task is dropped, which closes the connection
    /// and takes the source offline.
    ///
    /// The loop is the shared one ([`hausteich_rinnsal::fetch::serve_source`]);
    /// this Rinnsal supplies only its archive walk.
    pub async fn serve_fetches(
        &self,
        state: &crate::state::RinnsalState,
    ) -> Result<(), RinnsalError> {
        let deliverer = self.fetch_deliverer(self.stored_source(state)?.clone());
        hausteich_rinnsal::fetch::serve_source(&deliverer)
            .await
            .map_err(fetch_failure)
    }

    /// The one source as the shared fetch loop sees it: the poll its client
    /// holds and the archive it reads.
    ///
    /// `serve_fetches` opens this for the approved source. A test opens it
    /// itself to run the shared loop on its own task.
    #[doc(hidden)]
    pub fn fetch_deliverer(&self, source: StoredSource) -> ArchiveDeliverer {
        ArchiveDeliverer {
            rinnsal: self.clone(),
            source,
        }
    }
}

/// The deliverer the shared loop drives for this Rinnsal's document source.
pub struct ArchiveDeliverer {
    rinnsal: Rinnsal,
    source: StoredSource,
}

impl ArchiveDeliverer {
    fn client(&self) -> PinnedClient {
        self.rinnsal.client()
    }
}

impl FetchDeliverer for ArchiveDeliverer {
    fn poll(&self) -> PollFuture<'_> {
        let client = self.client();
        let source_id = self.source.id.clone();
        let token = self.source.token.clone();
        Box::pin(async move { client.long_poll_fetch(&source_id, &token).await })
    }

    fn resolve<'a>(&'a self, task: FetchTask) -> ResolveFuture<'a> {
        Box::pin(async move {
            // The item id is the document id (REQ-48). The uploaded file is
            // read by that id; a document that left the visible list is gone.
            let id = match task.id.parse::<u64>() {
                Ok(id) => id,
                Err(_) => return Ok(None),
            };
            let read = async {
                let Some(summary) = self.rinnsal.archive_document(id).await? else {
                    return Ok(None);
                };
                debug_assert_eq!(summary.id, id, "the archive answers for the id asked");
                match self.rinnsal.archive_original(id).await? {
                    Some(file) => Ok(Some(FetchedOriginal {
                        media_type: file.media_type,
                        bytes: file.bytes,
                    })),
                    None => Ok(None),
                }
            };
            let read: Result<Option<FetchedOriginal>, RinnsalError> = read.await;
            match read {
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
        let refusal = RinnsalError::SourceTokenRejected {
            source_name: self.source.name.clone(),
            source_id: self.source.id.clone(),
            status,
            body,
        };
        ClientError::Io(std::io::Error::other(refusal))
    }
}

/// An archive read failure as the client error the loop carries for it.
fn client_error_of(error: RinnsalError) -> ClientError {
    match error {
        RinnsalError::Client(error) => *error,
        other => ClientError::Io(other.as_loop_failure()),
    }
}

/// The shared loop's failure as this Rinnsal reports it: a refused token names
/// its source, and the loop carries the refusal back inside a client error.
pub fn fetch_failure(error: ClientError) -> RinnsalError {
    match error {
        ClientError::Io(error) => match error.downcast::<RinnsalError>() {
            Ok(refused) => refused,
            Err(error) => RinnsalError::Client(Box::new(ClientError::Io(error))),
        },
        error => RinnsalError::Client(Box::new(error)),
    }
}
