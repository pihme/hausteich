//! The fetch long-poll every Rinnsal runs (REQ-121, TC-121).
//!
//! A source's Rinnsal keeps one long-poll open while an original is delivered.
//! A task that arrives on that poll is queued, and the next long-poll is opened
//! at once. A second idle poll is never registered, because the newest waiter
//! would take the task. A fetch that finds no waiter answers `503` with
//! `Retry-After` and an empty body; a busy database answers `503` with a JSON
//! body. The server makes those two answers, and they stay distinct.
//!
//! The loop, the queue, the retry and the delivery are here. A Rinnsal supplies
//! only how it opens and holds its own source's poll, how it reads that source,
//! and how it answers one task, through its [`FetchDeliverer`]: its walk lives
//! in its own crate.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use hausteich_client::{ClientError, ClientResponse, FetchTask, PinnedClient};

/// Maximum original size a Rinnsal hands out, matching the server limit.
pub const MAX_ORIGINAL_BYTES: usize = 50 * 1024 * 1024;

/// How long the loop waits before it opens a new poll after the connection
/// ended or Hausteich was temporarily unreachable.
pub const RETRY_DELAY: Duration = Duration::from_millis(100);

/// The original one item is handed out as: its media type and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Original {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

/// One long-poll the loop holds.
pub type PollFuture<'a> = Pin<Box<dyn Future<Output = Result<FetchTask, ClientError>> + Send + 'a>>;

/// The resolve step of one delivery, filled by a Rinnsal's walk.
pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Original>, ClientError>> + Send + 'a>>;

/// The answer step of one delivery: the server's answer, or the client error.
pub type AnswerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ClientResponse, ClientError>> + Send + 'a>>;

/// What one Rinnsal supplies to the loop: how it holds its own source's poll,
/// how it reads that source, and how it answers a task on Hausteich.
pub trait FetchDeliverer: Send + Sync {
    /// Opens one long-poll for this Rinnsal's source.
    ///
    /// The loop calls it once when it starts and again every time a poll hands
    /// out a task, so the source stays online through the delivery of that
    /// task. It is never called while a poll is already open.
    fn poll(&self) -> PollFuture<'_>;

    /// Resolves one task to the original the source has for it, or `None` when
    /// the item is gone from the source.
    fn resolve<'a>(&'a self, task: FetchTask) -> ResolveFuture<'a>;

    /// Answers one fetch on Hausteich.
    ///
    /// [`answer_original`] is the usual answer. A Rinnsal that reports its own
    /// non-original outcomes answers with the client instead.
    fn answer<'a>(
        &'a self,
        task: &'a FetchTask,
        original: Option<&'a Original>,
    ) -> AnswerFuture<'a>;

    /// The refusal Hausteich answered a poll with, as this Rinnsal reports it.
    ///
    /// Only the Rinnsal knows which source it serves, so the loop hands the
    /// `401` or `403` back here and ends with what this returns. The default
    /// keeps it the client error it is, unnamed.
    fn token_rejected(&self, status: u16, body: String) -> ClientError {
        ClientError::Io(std::io::Error::other(SourceTokenRejected { status, body }))
    }
}

/// The answer a Rinnsal gives when it has an original: the original's bytes
/// and media type, or `gone` when it has none.
pub async fn answer_original(
    client: &PinnedClient,
    source_id: &str,
    token: &str,
    task: &FetchTask,
    original: Option<&Original>,
) -> Result<ClientResponse, ClientError> {
    match original {
        None => {
            client
                .put_fetch_gone(source_id, &task.fetch_id, token)
                .await
        }
        Some(original) => {
            client
                .put_fetch_original(
                    source_id,
                    &task.fetch_id,
                    token,
                    &original.media_type,
                    &original.bytes,
                )
                .await
        }
    }
}

/// A source token Hausteich refused: the `401` or `403` answer and the body
/// Hausteich sent.
///
/// It lives here because both sides of the fetch loop need to tell it apart:
/// the loop ends on it, and a Rinnsal raises it for the same answer on its sync
/// path. The source's name and id are added by the error that carries it, so
/// the shared crate needs neither. The body is Hausteich's own JSON and never
/// carries the token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the source rejected its token with HTTP {status}: {body}; the token may have been revoked"
)]
pub struct SourceTokenRejected {
    pub status: u16,
    pub body: String,
}

/// The meaning of one long-poll result to the loop: a task to deliver, a
/// transient failure to retry, or a refused token that ends the loop.
///
/// A rejection — an HTTP answer that is not `200` — is not transient, and is
/// handed back as an error that ends the loop: a `401` or `403` keeps its
/// meaning as [`SourceTokenRejected`], any other status as the client error
/// Hausteich answered with, so the Rinnsal can tell a revoked token from any
/// other rejection.
fn task_of(result: Result<FetchTask, ClientError>) -> Result<Polled, ClientError> {
    match result {
        Ok(task) => Ok(Polled::Task(task)),
        Err(ClientError::UnexpectedStatus { status, body }) if matches!(status, 401 | 403) => {
            Ok(Polled::TokenRejected { status, body })
        }
        Err(error @ ClientError::UnexpectedStatus { .. }) => Err(error),
        Err(_) => Ok(Polled::Transient),
    }
}

/// The meaning of one long-poll result to the loop.
enum Polled {
    Task(FetchTask),
    Transient,
    /// Hausteich refused the source's token; the loop ends with it.
    TokenRejected {
        status: u16,
        body: String,
    },
}

/// What ends the shared loop: a fatal error, or a token Hausteich refused.
enum End {
    Client(ClientError),
    TokenRejected { status: u16, body: String },
}

/// Holds the fetch long-poll for one source and answers every task until a
/// fatal error occurs or the future is dropped, which closes the connection
/// and takes the source offline. A token Hausteich refuses ends the loop with
/// the deliverer's own refusal, so the error names the source.
pub async fn serve_source(deliverer: &dyn FetchDeliverer) -> Result<(), ClientError> {
    let mut poll = deliverer.poll();
    // Tasks whose long-poll completed while an earlier delivery was still
    // running. Delivered in arrival order after that delivery finishes.
    let mut queued: VecDeque<FetchTask> = VecDeque::new();
    loop {
        let task = if let Some(task) = queued.pop_front() {
            task
        } else {
            match task_of(poll.await)? {
                Polled::Task(task) => {
                    poll = deliverer.poll();
                    task
                }
                Polled::Transient => {
                    // The connection ended or Hausteich is temporarily
                    // unreachable; retry to stay online while the process runs.
                    tokio::time::sleep(RETRY_DELAY).await;
                    poll = deliverer.poll();
                    continue;
                }
                Polled::TokenRejected { status, body } => {
                    // The refusal names the source, which only the deliverer
                    // knows, so the deliverer raises it.
                    return Err(deliverer.token_rejected(status, body));
                }
            }
        };

        // One long-poll stays open across the source read and the original
        // PUT. When that poll takes a task, it is queued and another poll is
        // opened at once, so a later fetch still finds a waiter. The delivery
        // future stays pinned: dropping it would cancel the read.
        let delivery = deliver(deliverer, task);
        tokio::pin!(delivery);
        // What ends the loop once the delivery in flight is carried through.
        let mut fatal: Option<End> = None;
        let delivered = loop {
            let polled = tokio::select! {
                biased;
                result = delivery.as_mut() => break result,
                result = poll.as_mut(), if fatal.is_none() => task_of(result),
            };
            match polled {
                Ok(Polled::Task(next_task)) => {
                    queued.push_back(next_task);
                    poll = deliverer.poll();
                }
                Ok(Polled::Transient) => {
                    // Retry without abandoning the delivery in progress.
                    tokio::time::sleep(RETRY_DELAY).await;
                    poll = deliverer.poll();
                }
                Ok(Polled::TokenRejected { status, body }) => {
                    // The loop ends, but the delivery in flight is answered
                    // first: its answer and a task queued before the refusal
                    // still land.
                    fatal = Some(End::TokenRejected { status, body });
                }
                Err(error) => fatal = Some(End::Client(error)),
            }
        };
        delivered?;
        match fatal {
            None => {}
            Some(End::Client(error)) => return Err(error),
            Some(End::TokenRejected { status, body }) => {
                return Err(deliverer.token_rejected(status, body));
            }
        }
    }
}

/// Answers one task: the original when the source still has it, `gone` when it
/// does not.
async fn deliver(deliverer: &dyn FetchDeliverer, task: FetchTask) -> Result<(), ClientError> {
    let original = deliverer.resolve(task.clone()).await?;
    let response = deliverer.answer(&task, original.as_ref()).await?;
    let status = response.status;
    if matches!(status, 200 | 204 | 404 | 413) {
        return Ok(());
    }
    Err(ClientError::UnexpectedStatus {
        status,
        body: response.text(),
    })
}
