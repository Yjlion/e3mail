// SPDX-License-Identifier: MPL-2.0
//! The task that fetches and sends one account's mail (ADR 0029). Protocol
//! code reads straight on; stopping is dropping it. What touches the disk
//! runs on the blocking pool and always finishes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::{Notify, watch};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::{Instant, sleep};

use super::events::{Event, Events, Status};
use super::settings::{Incoming, Link, Side};
use crate::mail::mailbox::Query;
use crate::mail::{self, Mailbox, compose, ingest, organize};
use crate::net::imap::{Idled, ImapClient};
use crate::net::pop3::Pop3Client;
use crate::net::smtp::SmtpClient;
use crate::net::{self, Server};
use crate::payload;
use crate::store::config;
use crate::store::oplog::kind;
use crate::util::now_ms;
use crate::util::time::DAY_MS;

/// IDLE is started again before servers drop it, at half an hour.
const IDLE: Duration = Duration::from_secs(9 * 60);
const HOUSEKEEPING: Duration = Duration::from_secs(3600);
const FIRST_WAIT: Duration = Duration::from_secs(15);
const LONGEST_WAIT: Duration = Duration::from_secs(5 * 60);
/// Until someone does something about it, and then the worker is woken or
/// started anew.
const LONG_WAIT: Duration = Duration::from_secs(30 * 60);
/// Older messages in one round. New mail and the outbox go first in each.
const PAGE: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{1}")]
    Net(Side, net::Error),
    #[error(transparent)]
    Mail(#[from] mail::Error),
}

type Result<T, E = Error> = std::result::Result<T, E>;

fn incoming(e: net::Error) -> Error {
    Error::Net(Side::Incoming, e)
}

fn smtp(e: net::Error) -> Error {
    Error::Net(Side::Smtp, e)
}

/// The mailbox, for async code.
#[derive(Clone)]
struct Disk(Arc<Mutex<Mailbox>>);

impl Disk {
    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Mailbox) -> mail::Result<T> + Send + 'static,
    ) -> Result<T> {
        let mailbox = self.0.clone();
        let done = spawn_blocking(move || f(&mut mailbox.lock().unwrap_or_else(PoisonError::into_inner)));
        match done.await {
            Ok(out) => Ok(out?),
            Err(e) => std::panic::resume_unwind(e.into_panic()),
        }
    }
}

/// One account's exchange with its servers.
pub struct Pass {
    disk: Disk,
    link: Link,
    events: Events,
    imap: Option<ImapClient>,
    /// UIDs of older mail still to fetch, ascending; listed once for each
    /// connection.
    older: Option<Vec<u32>>,
    housekept: Option<Instant>,
    /// Why mail cannot be sent, and until when it is not tried again. It does
    /// not keep mail from coming in.
    unsent: Option<(Arc<Error>, Instant)>,
    smtp_wait: Backoff,
}

/// What came of one round.
#[derive(Debug, Clone)]
pub struct Round {
    /// Older messages still to come.
    pub older: usize,
    /// Why the outbox could not be emptied. What the server says about one
    /// message is not here, but with the message.
    pub unsent: Option<Arc<Error>>,
}

/// How long to wait before trying again: longer each time.
struct Backoff(Duration);

impl Backoff {
    fn after(&mut self, e: &Error) -> Duration {
        if matches!(e, Error::Net(_, net::Error::Auth(_) | net::Error::Certificate(_))) {
            return LONG_WAIT;
        }
        let next = (self.0 * 2).min(LONGEST_WAIT);
        std::mem::replace(&mut self.0, next)
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self(FIRST_WAIT)
    }
}

fn status(e: &Arc<Error>) -> Status {
    match &**e {
        Error::Net(side, net::Error::Certificate(info)) => Status::Certificate { side: *side, info: (**info).clone() },
        Error::Net(side, net::Error::Auth(reason)) => Status::SignIn { side: *side, reason: reason.clone() },
        _ => Status::Offline(Some(e.clone())),
    }
}

impl Pass {
    pub fn new(mailbox: Mailbox, link: Link, events: Events) -> Self {
        let disk = Disk(Arc::new(Mutex::new(mailbox)));
        Self {
            disk,
            link,
            events,
            imap: None,
            older: None,
            housekept: None,
            unsent: None,
            smtp_wait: Backoff::default(),
        }
    }

    /// Sends what is due and fetches what is new, once.
    pub async fn once(mut self) -> Result<Round> {
        let round = self.round().await?;
        if let Some(imap) = self.imap.take() {
            imap.logout().await;
        }
        Ok(round)
    }

    async fn round(&mut self) -> Result<Round> {
        self.link.authorize(false).await.map_err(incoming)?;
        self.housekeeping().await?;
        if self.unsent.as_ref().is_none_or(|(_, until)| *until <= Instant::now()) {
            match self.send().await {
                Ok(()) => {
                    self.unsent = None;
                    self.smtp_wait = Backoff::default();
                }
                Err(e @ Error::Mail(_)) => return Err(e),
                Err(e) => {
                    tracing::warn!("mail cannot be sent now: {e}");
                    let until = Instant::now() + self.smtp_wait.after(&e);
                    self.unsent = Some((Arc::new(e), until));
                }
            }
        }
        let older = match self.link.protocol {
            Incoming::Imap => self.receive_imap().await?,
            Incoming::Pop3 => {
                self.receive_pop3().await?;
                0
            }
        };
        Ok(Round { older, unsent: self.unsent.as_ref().map(|(e, _)| e.clone()) })
    }

    /// Connects. A refused token may only have been withdrawn early, so one
    /// more is asked for, once.
    async fn connect<C>(&mut self, side: Side, connect: impl AsyncFn(&Server) -> net::Result<C>) -> Result<C> {
        let server = |link: &Link| match side {
            Side::Incoming => link.incoming.clone(),
            Side::Smtp => link.smtp.clone(),
        };
        let mut out = connect(&server(&self.link)).await;
        if matches!(out, Err(net::Error::Auth(_))) && self.link.uses_tokens() {
            self.link.authorize(true).await.map_err(|e| Error::Net(side, e))?;
            out = connect(&server(&self.link)).await;
        }
        out.map_err(|e| Error::Net(side, e))
    }

    async fn housekeeping(&mut self) -> Result<()> {
        // Disappearing mail is due to the minute, the rest to the hour.
        let expired = self.disk.run(|m| m.write(|w| organize::expire_due(w, now_ms()))).await?;
        let mut changed = expired > 0;
        if self.housekept.is_none_or(|t| t.elapsed() >= HOUSEKEEPING) {
            let r = self.disk.run(organize::housekeeping).await?;
            self.housekept = Some(Instant::now());
            changed |= r.purged + r.swept + r.expired > 0;
        }
        if changed {
            self.events.send(Event::Changed);
        }
        Ok(())
    }

    /// A server that cannot be reached, or does not let us in, says nothing
    /// about a message, and does not count against it: a laptop may be offline
    /// for days. A connection that breaks while a message goes out does, or
    /// one that always breaks it would hold up the rest for good.
    async fn send(&mut self) -> Result<()> {
        let due = self.disk.run(|m| compose::due(&m.db)).await?;
        if due.is_empty() {
            return Ok(());
        }
        let mut client = self.connect(Side::Smtp, SmtpClient::connect).await?;
        for o in due {
            let id = o.msg_id;
            match client.send(&o.from, &o.rcpts, &o.raw).await {
                Ok(refused) => {
                    let events = self.events.clone();
                    let job = move |m: &mut Mailbox| {
                        m.write(|w| compose::mark_sent(w, &o, &refused))?;
                        events.send(Event::Sent(id));
                        Ok(())
                    };
                    self.disk.run(job).await?;
                }
                // It is closing down: about itself, not about the message.
                Err(net::Error::Refused { protocol, command, reply }) if reply.starts_with("421") => {
                    return Err(smtp(net::Error::Refused { protocol, command, reply }));
                }
                Err(e) => {
                    tracing::warn!(id, "a message was not sent: {e}");
                    let reason = e.to_string();
                    self.disk.run(move |m| m.write(|w| compose::mark_failed(w, &o, &reason))).await?;
                    self.events.send(Event::Changed);
                    // Is the server still there for the others?
                    if !matches!(
                        e,
                        net::Error::Refused { .. } | net::Error::AllRecipientsRefused | net::Error::Unsendable(_)
                    ) {
                        return Err(smtp(e));
                    }
                }
            }
        }
        client.quit().await;
        Ok(())
    }

    /// Stores one message, and says so. `found` means that it was there
    /// before e3mail first looked: it is never deleted, and is not news.
    async fn store(&self, key: String, raw: Vec<u8>, found: bool) -> Result<()> {
        // Said by the job that stores it: being stopped right after would
        // otherwise leave new mail that nobody heard of.
        let events = self.events.clone();
        let job = move |m: &mut Mailbox| {
            let (out, found) = store(m, &key, &raw, found)?;
            if !out.duplicate {
                events.send(Event::Changed);
                let news = !(out.held || out.trashed || out.hidden || out.read || found);
                if let Some(id) = out.id.filter(|_| news) {
                    events.send(Event::NewMail(id));
                }
            }
            Ok(())
        };
        self.disk.run(job).await
    }

    /// New mail, then one page of what was there before, newest first, then
    /// what may be deleted. The connection stays.
    async fn receive_imap(&mut self) -> Result<usize> {
        if self.imap.is_none() {
            self.imap = Some(self.connect(Side::Incoming, ImapClient::connect).await?);
            self.older = None;
        }
        let mut imap = self.imap.take().expect("just connected");
        // Put back only when all went well: anything else starts anew.
        let left = self.read_imap(&mut imap).await?;
        self.imap = Some(imap);
        Ok(left)
    }

    async fn read_imap(&mut self, imap: &mut ImapClient) -> Result<usize> {
        let mb = imap.select("INBOX").await.map_err(incoming)?;
        let validity = mb.uid_validity;
        let known = self.disk.run(move |m| Cursors::load(m, validity)).await?;
        let mut at = match known {
            Some(at) => at,
            None => {
                // Without UIDNEXT, whatever is there now was there before.
                let next = if mb.uid_next > 0 {
                    mb.uid_next
                } else {
                    imap.uids(1, None).await.map_err(incoming)?.last().map_or(1, |last| last.saturating_add(1))
                };
                self.older = None;
                let at = Cursors { validity, baseline: next, high: next.saturating_sub(1), low: next };
                self.disk.run(move |m| at.save(m)).await?;
                at
            }
        };

        if mb.uid_next == 0 || mb.uid_next > at.high.saturating_add(1) {
            for uid in imap.uids(at.high.saturating_add(1), None).await.map_err(incoming)? {
                self.fetch(imap, &at, uid, uid < at.baseline).await?;
                at.high = uid;
                self.disk.run(move |m| at.save(m)).await?;
            }
        }

        let mut left = 0;
        if at.low > 1 {
            let mut older = match self.older.take() {
                Some(older) => older,
                None => imap.uids(1, Some(at.low - 1)).await.map_err(incoming)?,
            };
            for _ in 0..PAGE {
                let Some(uid) = older.pop() else { break };
                self.fetch(imap, &at, uid, true).await?;
                at.low = uid;
                self.disk.run(move |m| at.save(m)).await?;
            }
            left = older.len();
            if left == 0 {
                at.low = 1;
                self.disk.run(move |m| at.save(m)).await?;
            }
            self.older = Some(older);
        }

        let prefix = format!("imap:{validity}:");
        let due = self.disk.run(move |m| due_for_deletion(m, &prefix)).await?;
        if !due.is_empty() {
            let uids: Vec<u32> = due.iter().filter_map(|k| k.rsplit(':').next()?.parse().ok()).collect();
            imap.remove(&uids).await.map_err(incoming)?;
            self.disk.run(move |m| mark_deleted(m, &due)).await?;
        }
        Ok(left)
    }

    async fn fetch(&self, imap: &mut ImapClient, at: &Cursors, uid: u32, found: bool) -> Result<()> {
        let key = format!("imap:{}:{uid}", at.validity);
        let wanted = key.clone();
        if self.disk.run(move |m| is_known(m, &wanted)).await? {
            return Ok(());
        }
        // Gone meanwhile, if there is nothing.
        if let Some(raw) = imap.fetch(uid).await.map_err(incoming)? {
            self.store(key, raw, found).await?;
        }
        Ok(())
    }

    /// A session for each poll: deletions take effect when it ends.
    async fn receive_pop3(&mut self) -> Result<()> {
        let mut pop = self.connect(Side::Incoming, Pop3Client::connect).await?;
        // Until the first download is complete, all of it was there before.
        // Were it to count as new after an interruption, old mail would be
        // deleted from the server.
        let first = self.disk.run(|m| Ok(!m.config().get_bool(config::FIRST_SYNC_DONE)?)).await?;
        let mut numbers = HashMap::new();
        // Newest first, so that recent mail shows while the rest comes.
        for e in pop.list().await.map_err(incoming)?.into_iter().rev() {
            let key = format!("pop3:{}", e.uidl);
            numbers.insert(key.clone(), e.number);
            let wanted = key.clone();
            if !self.disk.run(move |m| is_known(m, &wanted)).await? {
                let raw = pop.retrieve(e.number).await.map_err(incoming)?;
                self.store(key, raw, first).await?;
            }
        }
        let mut due = self
            .disk
            .run(|m| {
                m.config().set_int(config::FIRST_SYNC_DONE, 1)?;
                due_for_deletion(m, "pop3:")
            })
            .await?;
        due.retain(|k| numbers.contains_key(k));
        for key in &due {
            pop.remove(numbers[key]).await.map_err(incoming)?;
        }
        pop.quit().await.map_err(incoming)?;
        self.disk.run(move |m| mark_deleted(m, &due)).await
    }

    /// Goes round until it is stopped.
    async fn run(&mut self, wake: &Notify) {
        let mut wait = Backoff::default();
        loop {
            let woken = match self.round().await {
                Ok(round) => {
                    wait = Backoff::default();
                    self.events.send(Event::Older(round.older));
                    self.events.send(Event::Status(round.unsent.as_ref().map_or(Status::Online, status)));
                    round.older == 0 && self.wait_for_news(wake).await
                }
                Err(e) => {
                    self.imap = None;
                    tracing::warn!("a round failed: {e}");
                    let pause = wait.after(&e);
                    self.events.send(Event::Status(status(&Arc::new(e))));
                    tokio::select! {
                        () = sleep(pause) => false,
                        () = wake.notified() => true,
                    }
                }
            };
            // Someone is waiting: try to send whatever happened before.
            if woken {
                self.unsent = None;
            }
        }
    }

    /// How long the outbox can wait: until the server is tried again, or
    /// until a message it refused for now is due.
    async fn until_sending(&self) -> Duration {
        if let Some((_, until)) = &self.unsent {
            return until.saturating_duration_since(Instant::now());
        }
        let next =
            self.disk.run(|m| Ok(m.db.one::<Option<i64>>("SELECT min(next_attempt) FROM outbox", [])?.flatten()));
        match next.await {
            Ok(Some(at)) => Duration::from_millis(at.saturating_sub(now_ms()).max(0) as u64),
            _ => Duration::MAX,
        }
    }

    /// Returns whether it was woken by hand.
    async fn wait_for_news(&mut self, wake: &Notify) -> bool {
        // At least a second, so as never to spin.
        let limit = self.until_sending().await.max(Duration::from_secs(1));
        let Some(mut imap) = self.imap.take() else {
            let every = self.disk.run(|m| Ok(m.config().get_int(config::POLL_SECONDS)?)).await.unwrap_or(300);
            let every = Duration::from_secs(every.clamp(30, 86_400) as u64);
            return tokio::select! {
                () = sleep(limit.min(every)) => false,
                () = wake.notified() => true,
            };
        };
        match imap.idle(limit.min(IDLE), wake.notified()).await {
            Ok(Idled::Changed | Idled::TimedOut) => {
                self.imap = Some(imap);
                false
            }
            Ok(Idled::Stopped) => true,
            // The next round connects again, and says so if it cannot.
            Err(_) => false,
        }
    }
}

/// Where reading an IMAP folder has got to. UIDs below the baseline were
/// there before e3mail first looked; `high` is the newest handled; from `low`
/// up, all older ones are.
#[derive(Debug, Clone, Copy)]
struct Cursors {
    validity: u32,
    baseline: u32,
    high: u32,
    low: u32,
}

impl Cursors {
    /// None if this folder has not been read before. A new UIDVALIDITY is a
    /// new folder: it is read again, and what is known already is skipped.
    fn load(m: &mut Mailbox, validity: u32) -> mail::Result<Option<Self>> {
        let c = m.config();
        let before = c.get(config::IMAP_UID_VALIDITY)?;
        if before != validity.to_string() || !c.is_set(config::IMAP_BASELINE)? {
            if !before.is_empty() {
                tracing::warn!(before, validity, "the server numbers its mail anew; reading it again");
            }
            return Ok(None);
        }
        let get = |key| c.get(key).map(|v| v.parse().unwrap_or(0));
        Ok(Some(Self {
            validity,
            baseline: get(config::IMAP_BASELINE)?,
            high: get(config::IMAP_HIGH)?,
            low: get(config::IMAP_LOW)?,
        }))
    }

    fn save(self, m: &mut Mailbox) -> mail::Result<()> {
        m.write(|w| {
            let c = w.config();
            c.set_int(config::IMAP_UID_VALIDITY, self.validity.into())?;
            c.set_int(config::IMAP_BASELINE, self.baseline.into())?;
            c.set_int(config::IMAP_HIGH, self.high.into())?;
            c.set_int(config::IMAP_LOW, self.low.into())?;
            if self.low <= 1 {
                c.set_int(config::FIRST_SYNC_DONE, 1)?;
            }
            Ok(())
        })
    }
}

fn is_known(m: &mut Mailbox, key: &str) -> mail::Result<bool> {
    Ok(m.db.has("SELECT 1 FROM server_msgs WHERE remote_key=?1", [key])?)
}

/// Stores a message the server has under `key`. A message that is here
/// already keeps what its first copy was: reading a folder again neither
/// makes old mail deletable, nor exempts what retention is still keeping.
fn store(m: &mut Mailbox, key: &str, raw: &[u8], found: bool) -> mail::Result<(ingest::Outcome, bool)> {
    let out = ingest::process(m, raw)?;
    m.write(|w| {
        let first =
            w.one("SELECT preexisting FROM server_msgs WHERE msg_id=?1 ORDER BY first_seen, rowid", [out.id])?;
        let found = first.filter(|_| out.duplicate).unwrap_or(found);
        let new = w.run(
            "INSERT OR IGNORE INTO server_msgs(remote_key, first_seen, msg_id, preexisting) VALUES(?1, ?2, ?3, ?4)",
            (key, now_ms(), out.id, found),
        )?;
        // The other devices are told: whichever deletes it from the server
        // knows then that everyone has it (ADR 0013).
        if new > 0 {
            w.record(kind::SERVER_ACK, &payload! {"key": key})?;
        }
        Ok((out, found))
    })
}

/// What retention says to delete now, of what was stored under `prefix`.
/// What was on the server before e3mail first looked never is, nor what
/// another device of the account has not stored yet.
fn due_for_deletion(m: &mut Mailbox, prefix: &str) -> mail::Result<Vec<String>> {
    let c = m.config();
    let keep = match c.get(config::SERVER_RETENTION)?.as_str() {
        "delete" => 0,
        "keep" => c.get_int(config::SERVER_KEEP_DAYS)?.max(0).saturating_mul(DAY_MS),
        _ => return Ok(Vec::new()),
    };
    Ok(m.db.column(
        "SELECT remote_key FROM server_msgs s WHERE substr(remote_key, 1, length(?1)) = ?1
         AND preexisting=0 AND deleted=0 AND first_seen <= ?2
         AND NOT EXISTS (SELECT 1 FROM devices d WHERE NOT EXISTS
         (SELECT 1 FROM server_acks a WHERE a.remote_key = s.remote_key AND a.device = d.id))",
        (prefix, now_ms().saturating_sub(keep)),
    )?)
}

fn mark_deleted(m: &mut Mailbox, keys: &[String]) -> mail::Result<()> {
    m.write(|w| {
        for key in keys {
            w.run("UPDATE server_msgs SET deleted=1 WHERE remote_key=?1", [key])?;
        }
        Ok(())
    })
}

/// A running worker. Dropping it stops it, without waiting.
pub struct Worker {
    wake: Arc<Notify>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Worker {
    pub fn start(rt: &Handle, mut pass: Pass) -> Self {
        let wake = Arc::new(Notify::new());
        let (stop, mut stopped) = watch::channel(false);
        let waker = wake.clone();
        let task = rt.spawn(async move {
            tokio::select! {
                () = pass.run(&waker) => {}
                // Dropping the worker closes the channel: that is stopping too.
                () = async { while stopped.changed().await.is_ok() && !*stopped.borrow() {} } => {}
            }
            pass.events.send(Event::Status(Status::Offline(None)));
            // What is being written is written before the mailbox goes. Every
            // such job holds the mailbox, started or not.
            while Arc::strong_count(&pass.disk.0) > 1 {
                sleep(Duration::from_millis(2)).await;
            }
        });
        Self { wake, stop, task }
    }

    /// There is something to send, or someone wants to know now.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    /// Returns when the mailbox is closed. Does not wait for the server.
    pub async fn stop(self) {
        self.stop.send_replace(true);
        if let Err(e) = self.task.await {
            tracing::error!("the worker did not end well: {e}");
        }
    }
}
