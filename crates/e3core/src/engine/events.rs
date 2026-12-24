// SPDX-License-Identifier: MPL-2.0
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::{Notify, broadcast};

use super::Side;
use super::worker::Error;
use crate::net::CertInfo;

/// How an account's connection stands.
#[derive(Debug, Clone)]
pub enum Status {
    /// Not running, or, with a reason, trying again by itself.
    Offline(Option<Arc<Error>>),
    Online,
    /// The server does not let us in: only the person can change that.
    SignIn {
        side: Side,
        reason: String,
    },
    /// Its certificate is not to be believed. The person may accept it.
    Certificate {
        side: Side,
        info: CertInfo,
    },
}

#[derive(Debug, Clone)]
pub enum Event {
    /// Something in the mailbox changed.
    Changed,
    /// Worth telling the person: not held, not old, not read elsewhere.
    NewMail(i64),
    Sent(i64),
    /// How many older messages are still to come from the server.
    Older(usize),
    Status(Status),
    /// Another device of the account came or went.
    Devices,
    /// A backup began or ended, or where they go changed.
    Backup,
}

#[derive(Debug, Clone)]
pub struct State {
    pub status: Status,
    pub older: usize,
}

/// Where one account's events go, and how it stands now. Whoever falls so
/// far behind that events are lost should look at everything again.
#[derive(Clone)]
pub struct Events {
    account: i32,
    tx: broadcast::Sender<(i32, Event)>,
    state: Arc<Mutex<State>>,
    /// Wakes the mail worker: there is something to send, or someone wants
    /// to know now.
    pub(super) wake: Arc<Notify>,
    /// The mailbox changed: the other devices should hear of it.
    pub(super) touched: Arc<Notify>,
}

impl Events {
    pub fn new(account: i32, tx: broadcast::Sender<(i32, Event)>) -> Self {
        let state = State { status: Status::Offline(None), older: 0 };
        Self { account, tx, state: Arc::new(Mutex::new(state)), wake: Arc::default(), touched: Arc::default() }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn send(&self, event: Event) {
        match &event {
            Event::Status(s) => self.lock().status = s.clone(),
            Event::Changed | Event::Sent(_) => self.touched.notify_one(),
            Event::Older(n) if std::mem::replace(&mut self.lock().older, *n) == *n => return,
            _ => {}
        }
        // Nobody listening is fine.
        let _ = self.tx.send((self.account, event));
    }

    pub fn state(&self) -> State {
        self.lock().clone()
    }
}
