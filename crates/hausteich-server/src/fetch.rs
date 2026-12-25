//! In-memory coordination for original fetches between applications and the
//! connected Rinnsal of a source.
//!
//! Hausteich never stores original bytes: a pending fetch only holds a oneshot
//! channel from the waiting application request to the delivering fetch PUT.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::storage::{Storage, StorageError};

/// Header media type used by fetch PUTs that report a non-original result.
pub(crate) const FETCH_RESULT_MEDIA_TYPE: &str = "application/vnd.hausteich.fetch-result+json";

/// The task sent to a Rinnsal through its open `GET /fetches` call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FetchTask {
    pub fetch_id: String,
    pub id: String,
    pub locator: Option<String>,
}

/// The outcome a Rinnsal delivers for a fetch.
#[derive(Debug)]
pub(crate) enum FetchOutcome {
    Original { media_type: String, bytes: Vec<u8> },
    Gone,
    TooLarge { size: Option<u64> },
}

struct Waiter {
    id: u64,
    tx: oneshot::Sender<FetchTask>,
}

struct PendingFetch {
    source_id: String,
    tx: oneshot::Sender<FetchOutcome>,
}

#[derive(Default)]
struct Inner {
    next_waiter_id: u64,
    waiters: HashMap<String, Vec<Waiter>>,
    pending: HashMap<String, PendingFetch>,
}

/// Coordinates per-source long-poll connections and pending original fetches.
pub(crate) struct FetchBroker {
    inner: Mutex<Inner>,
    storage: Arc<Storage>,
    pub(crate) timeout: Duration,
    pub(crate) max_original_bytes: usize,
}

impl FetchBroker {
    pub(crate) fn new(storage: Arc<Storage>, timeout: Duration, max_original_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            storage,
            timeout,
            max_original_bytes,
        }
    }

    /// Registers a long-poll for `source_id` and marks the source online. The
    /// returned guard marks it offline when the call ends or the connection is
    /// dropped.
    pub(crate) fn register_long_poll(
        self: &Arc<Self>,
        source_id: &str,
    ) -> Result<(oneshot::Receiver<FetchTask>, OnlineGuard), StorageError> {
        let (tx, rx) = oneshot::channel();
        let waiter_id = {
            let mut inner = self.inner.lock().expect("fetch mutex poisoned");
            inner.next_waiter_id += 1;
            let waiter_id = inner.next_waiter_id;
            inner
                .waiters
                .entry(source_id.to_string())
                .or_default()
                .push(Waiter { id: waiter_id, tx });
            waiter_id
        };
        if let Err(err) = self.storage.mark_source_online(source_id) {
            let mut inner = self.inner.lock().expect("fetch mutex poisoned");
            remove_waiter(&mut inner, source_id, waiter_id);
            return Err(err);
        }
        Ok((
            rx,
            OnlineGuard {
                broker: Arc::clone(self),
                source_id: source_id.to_string(),
                waiter_id,
            },
        ))
    }

    /// Registers a pending fetch and hands its task to an available long-poll.
    /// Returns `None` when the source has no waiting Rinnsal.
    pub(crate) fn create_fetch(
        &self,
        source_id: &str,
        item_id: &str,
        locator: Option<String>,
    ) -> Result<Option<(String, oneshot::Receiver<FetchOutcome>)>, StorageError> {
        let mut inner = self.inner.lock().expect("fetch mutex poisoned");
        let fetch_id = loop {
            let candidate = format!("fetch_{}", random_b64(16)?);
            if !inner.pending.contains_key(&candidate) {
                break candidate;
            }
        };
        let task = FetchTask {
            fetch_id: fetch_id.clone(),
            id: item_id.to_string(),
            locator,
        };

        let mut dispatched = false;
        if let Some(waiters) = inner.waiters.get_mut(source_id) {
            // Prefer the newest long-poll so a reconnect supersedes a stale
            // connection that has not been detected as closed yet.
            while let Some(waiter) = waiters.pop() {
                if waiter.tx.send(task.clone()).is_ok() {
                    dispatched = true;
                    break;
                }
            }
            if waiters.is_empty() {
                inner.waiters.remove(source_id);
            }
        }
        if !dispatched {
            return Ok(None);
        }

        let (tx, rx) = oneshot::channel();
        inner.pending.insert(
            fetch_id.clone(),
            PendingFetch {
                source_id: source_id.to_string(),
                tx,
            },
        );
        drop(inner);
        let _ = self.storage.touch_source(source_id);
        Ok(Some((fetch_id, rx)))
    }

    /// Completes a pending fetch if it exists for exactly `source_id`.
    pub(crate) fn complete_fetch(
        &self,
        source_id: &str,
        fetch_id: &str,
        outcome: FetchOutcome,
    ) -> Result<(), StorageError> {
        let mut inner = self.inner.lock().expect("fetch mutex poisoned");
        let matches_source = inner
            .pending
            .get(fetch_id)
            .is_some_and(|pending| pending.source_id == source_id);
        if !matches_source {
            return Err(StorageError::FetchNotFound);
        }
        let pending = inner
            .pending
            .remove(fetch_id)
            .expect("pending fetch checked above");
        let _ = pending.tx.send(outcome);
        drop(inner);
        let _ = self.storage.touch_source(source_id);
        Ok(())
    }

    /// Removes a pending fetch that is no longer awaited by an application.
    pub(crate) fn cancel_fetch(&self, fetch_id: &str) {
        let mut inner = self.inner.lock().expect("fetch mutex poisoned");
        inner.pending.remove(fetch_id);
    }

    /// Drops the long-poll connections and pending fetches of a revoked source
    /// so its old connection cannot stay open after the source is deleted.
    pub(crate) fn revoke_source(&self, source_id: &str) {
        let mut inner = self.inner.lock().expect("fetch mutex poisoned");
        inner.waiters.remove(source_id);
        inner
            .pending
            .retain(|_, pending| pending.source_id != source_id);
    }

    /// Creates an RAII guard that cancels the fetch if the application request
    /// is dropped before a result arrives.
    pub(crate) fn pending_guard(self: &Arc<Self>, fetch_id: String) -> PendingFetchGuard {
        PendingFetchGuard {
            broker: Arc::clone(self),
            fetch_id,
            active: true,
        }
    }
}

fn remove_waiter(inner: &mut Inner, source_id: &str, waiter_id: u64) {
    let remove_entry = if let Some(waiters) = inner.waiters.get_mut(source_id) {
        waiters.retain(|waiter| waiter.id != waiter_id);
        waiters.is_empty()
    } else {
        false
    };
    if remove_entry {
        inner.waiters.remove(source_id);
    }
}

/// Marks a source offline when its long-poll call ends or is dropped.
pub(crate) struct OnlineGuard {
    broker: Arc<FetchBroker>,
    source_id: String,
    waiter_id: u64,
}

impl Drop for OnlineGuard {
    fn drop(&mut self) {
        let still_online = {
            let mut inner = self.broker.inner.lock().expect("fetch mutex poisoned");
            remove_waiter(&mut inner, &self.source_id, self.waiter_id);
            inner
                .waiters
                .get(&self.source_id)
                .is_some_and(|waiters| !waiters.is_empty())
        };
        if !still_online {
            let _ = self.broker.storage.mark_source_offline(&self.source_id);
        }
    }
}

/// Cancels a pending fetch if an application request is dropped before it
/// receives its result.
pub(crate) struct PendingFetchGuard {
    broker: Arc<FetchBroker>,
    fetch_id: String,
    active: bool,
}

impl PendingFetchGuard {
    pub(crate) fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for PendingFetchGuard {
    fn drop(&mut self) {
        if self.active {
            self.broker.cancel_fetch(&self.fetch_id);
        }
    }
}

fn random_b64(bytes: usize) -> Result<String, StorageError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| StorageError::Random(e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}
