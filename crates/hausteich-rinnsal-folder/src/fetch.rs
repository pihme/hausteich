//! One root source as the shared fetch loop's deliverer (REQ-121, REQ-43).
//!
//! The loop — the held long-poll, the queued task, the retry — lives in
//! [`hausteich_rinnsal::fetch`]. This module supplies the walk: the poll the
//! folder Rinnsal holds for one root source, how it walks one id from that root
//! under the current rules, and how it turns the loop's client errors into
//! folder errors.

use hausteich_client::{ClientError, FetchTask, PinnedClient};
use hausteich_rinnsal::fetch::{
    AnswerFuture, FetchDeliverer, Original, PollFuture, ResolveFuture, MAX_ORIGINAL_BYTES,
};

use crate::rinnsal::{Rinnsal, RinnsalError, Root};
use crate::state::StoredSource;

/// The deliverer the shared loop drives for one root source.
pub struct FolderDeliverer {
    rinnsal: Rinnsal,
    root: Root,
    source: StoredSource,
}

impl FolderDeliverer {
    /// The deliverer for one approved source. A source whose root left the
    /// config keeps its walk from the path the state holds (REQ-124), so it
    /// stays served until the owner revokes it.
    pub(crate) fn new(rinnsal: Rinnsal, source: StoredSource) -> Result<Self, RinnsalError> {
        let root =
            rinnsal
                .root_of_or_stored(&source)
                .ok_or_else(|| RinnsalError::MissingSource {
                    root: source.root.clone(),
                    state_file: rinnsal.config().state_file.clone(),
                })?;
        Ok(Self {
            rinnsal,
            root,
            source,
        })
    }

    fn client(&self) -> PinnedClient {
        self.rinnsal.client()
    }
}

impl FetchDeliverer for FolderDeliverer {
    fn poll(&self) -> PollFuture<'_> {
        let client = self.client();
        let source_id = self.source.id.clone();
        let token = self.source.token.clone();
        Box::pin(async move { client.long_poll_fetch(&source_id, &token).await })
    }

    fn resolve<'a>(&'a self, task: FetchTask) -> ResolveFuture<'a> {
        Box::pin(async move {
            // The walk of this id from the root, under the current rules. A
            // file an excluded, missing, or no-longer-qualifying rule covers is
            // gone.
            let original = self.rinnsal.original_for_task(&self.root, &task);
            Ok(original.map(|bytes| Original {
                media_type: media_type_of(&task.id, &bytes).to_string(),
                bytes,
            }))
        })
    }

    fn answer<'a>(
        &'a self,
        task: &'a FetchTask,
        original: Option<&'a Original>,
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

/// The media type an original is handed out as: a text file's own format, and
/// any other file as it is.
fn media_type_of(id: &str, bytes: &[u8]) -> &'static str {
    match crate::classify::classify(id, bytes) {
        crate::classify::FileKind::Text(format) | crate::classify::FileKind::Document(format) => {
            format
        }
        crate::classify::FileKind::Image | crate::classify::FileKind::Other => {
            "application/octet-stream"
        }
    }
}

/// The shared loop's failure as this Rinnsal reports it: a refused token names
/// its source, and the loop carries it back typed inside the client error.
pub fn fetch_failure(error: ClientError) -> RinnsalError {
    match error {
        ClientError::Io(error) => match error.downcast::<RinnsalError>() {
            Ok(refused) => refused,
            Err(error) => RinnsalError::Client(Box::new(ClientError::Io(error))),
        },
        error => RinnsalError::Client(Box::new(error)),
    }
}
