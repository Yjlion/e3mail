// SPDX-License-Identifier: MPL-2.0
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::task::spawn_blocking;

use crate::mail::{Mailbox, Result};

/// A mailbox, or something with one, for async code: what touches the disk
/// runs on the blocking pool.
pub(super) struct Disk<T = Mailbox>(Arc<Mutex<T>>);

impl<T> Clone for Disk<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Send + 'static> Disk<T> {
    pub fn new(inner: T) -> Self {
        Self(Arc::new(Mutex::new(inner)))
    }

    /// Once this is polled `f` runs to its end, also if the future is dropped.
    pub async fn run<R: Send + 'static>(&self, f: impl FnOnce(&mut T) -> Result<R> + Send + 'static) -> Result<R> {
        let inner = self.0.clone();
        let done = spawn_blocking(move || f(&mut inner.lock().unwrap_or_else(PoisonError::into_inner)));
        match done.await {
            Ok(out) => out,
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }

    /// Waits for everything that was started and closes it. Each job holds
    /// it, started or not.
    pub async fn close(self) {
        while Arc::strong_count(&self.0) > 1 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}
