// SPDX-License-Identifier: MPL-2.0
//! The task that keeps an account in step with its other devices: over Iroh
//! while they are online, and through the mailbox for those that are not
//! (ADR 0010).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use super::disk::Disk;
use super::events::{Event, Events};
use crate::mail::mailbox::Query;
use crate::mail::{self, Mailbox};
use crate::sync::node::{self, Close, Node, Options, PAIR, Path};
use crate::sync::{Action, Reaction, Session, blob, by_mail, devices};

const FIRST_DIAL: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });
const LONGEST_DIAL: Duration = Duration::from_secs(60);
const GREETING: Duration = Duration::from_secs(15);
/// Blobs asked for at once.
const FETCHES: usize = 8;

/// How long changes wait before they are mailed to devices that are away.
fn mail_delay() -> Duration {
    let set = std::env::var("E3MAIL_FALLBACK_SECONDS").ok().and_then(|s| s.parse().ok()).filter(|s| *s > 0);
    Duration::from_secs(set.unwrap_or(5 * 60))
}

/// The first thing each side says.
#[derive(Serialize, Deserialize)]
struct Hello {
    device: String,
    /// Where it can be reached now, for the next time.
    addr: String,
}

struct Link {
    serial: u64,
    conn: Connection,
    /// The endpoint that dialed.
    dialer: String,
    out: mpsc::UnboundedSender<Vec<u8>>,
}

type Links = Arc<Mutex<HashMap<String, Link>>>;
/// Where a connection from a device that wants to join goes, while one is
/// expected.
pub(super) type Gate = Arc<Mutex<Option<mpsc::Sender<Connection>>>>;

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Input {
    Up {
        device: String,
        link: Link,
        addr: String,
    },
    Message {
        device: String,
        serial: u64,
        data: Vec<u8>,
    },
    Blob {
        device: String,
        name: String,
        data: Vec<u8>,
    },
    /// It ended, or never came to be. `serial` is 0 then.
    Down {
        device: String,
        serial: u64,
        refused: bool,
    },
}

struct Store {
    mailbox: Mailbox,
    session: Session,
}

/// What every connection's task needs.
#[derive(Clone)]
struct Context {
    disk: Disk<Store>,
    me: String,
    node: Node,
    input: mpsc::Sender<Input>,
    gate: Gate,
    fetches: Arc<Semaphore>,
    serials: Arc<std::sync::atomic::AtomicU64>,
}

/// The running task.
pub struct Devices {
    links: Links,
    gate: Gate,
    node: watch::Receiver<Option<Result<Node, String>>>,
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Devices {
    pub(super) fn start(rt: &Handle, mailbox: Mailbox, events: Events) -> Self {
        let (links, gate) = (Links::default(), Gate::default());
        let (ready, node) = watch::channel(None);
        let (stop, mut stopped) = watch::channel(false);
        let (l, g) = (links.clone(), gate.clone());
        let task = rt.spawn(async move {
            let me = mailbox.ops.device_id().to_owned();
            let disk = Disk::new(Store { mailbox, session: Session::default() });
            let mut started = None;
            tokio::select! {
                () = async {
                    let node = start_node(&disk).await;
                    started = node.as_ref().ok().cloned();
                    ready.send_replace(Some(node));
                    Task::new(disk.clone(), me, started.clone(), l.clone(), g.clone(), events.clone()).run().await;
                } => {}
                () = async { while stopped.changed().await.is_ok() && !*stopped.borrow() {} } => {}
            }
            *lock(&g) = None;
            for link in std::mem::take(&mut *lock(&l)).into_values() {
                node::close(&link.conn, Close::Bye);
            }
            disk.close().await;
            if let Some(node) = started {
                node.close().await;
            }
            events.send(Event::Devices);
        });
        Self { links, gate, node, stop, task }
    }

    pub(super) async fn stop(self) {
        self.stop.send_replace(true);
        if let Err(e) = self.task.await {
            tracing::error!("the devices' task did not end well: {e}");
        }
    }

    /// This device's endpoint, once it has started. Err says why it has not.
    pub(super) fn node(&self) -> impl Future<Output = Result<Node, String>> + use<> {
        let mut node = self.node.clone();
        async move {
            match node.wait_for(Option::is_some).await {
                Ok(node) => node.clone().expect("it was waited for"),
                Err(_) => Err("stopped".into()),
            }
        }
    }

    pub(super) fn gate(&self) -> Gate {
        self.gate.clone()
    }

    /// The devices connected now.
    pub fn connected(&self) -> HashSet<String> {
        lock(&self.links).keys().cloned().collect()
    }

    /// How data reaches a device now. None if it is not connected.
    pub fn path(&self, device: &str) -> Option<Path> {
        node::path(&lock(&self.links).get(device)?.conn)
    }
}

async fn start_node(disk: &Disk<Store>) -> Result<Node, String> {
    let options = disk.run(|s| s.mailbox.write(|w| Options::load(w))).await.map_err(|e| e.to_string())?;
    let mut attempts = 0;
    loop {
        // A fixed port may still be taken by the endpoint that was stopped
        // just now: the system frees it a moment later.
        match Node::start(options.clone()).await {
            Ok(node) => return Ok(node),
            Err(e) if attempts == 10 => {
                tracing::error!("devices: {e}");
                return Err(e.to_string());
            }
            Err(_) => sleep(Duration::from_millis(200)).await,
        }
        attempts += 1;
    }
}

struct Task {
    disk: Disk<Store>,
    links: Links,
    events: Events,
    /// None if there is no endpoint: then changes only go by mail.
    context: Option<Context>,
    inputs: mpsc::Receiver<Input>,
    tasks: JoinSet<()>,
    dialing: HashSet<String>,
    known: HashSet<String>,
    dial_at: Option<Instant>,
    dial_wait: Duration,
    mail_at: Option<Instant>,
}

/// Whether a new connection to a device takes the place of the one there is,
/// by who dialed them. If both dialed at once, both keep the one that the
/// endpoint with the smaller id dialed, so they agree without talking. Two
/// from the same one mean that it lost the first, whatever it looks like here.
fn replaces(new: &str, old: &str) -> bool {
    new <= old
}

/// Never, if there is no time.
async fn at(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time).await,
        None => std::future::pending().await,
    }
}

impl Task {
    fn new(disk: Disk<Store>, me: String, node: Option<Node>, links: Links, gate: Gate, events: Events) -> Self {
        let (input, inputs) = mpsc::channel(64);
        let context = node.map(|node| Context {
            disk: disk.clone(),
            me,
            node,
            input,
            gate,
            fetches: Arc::new(Semaphore::new(FETCHES)),
            serials: Arc::default(),
        });
        Self {
            disk,
            links,
            events,
            context,
            inputs,
            tasks: JoinSet::new(),
            dialing: HashSet::new(),
            known: HashSet::new(),
            dial_at: None,
            dial_wait: FIRST_DIAL,
            mail_at: None,
        }
    }

    async fn run(mut self) {
        let touched = self.events.touched.clone();
        self.review().await;
        loop {
            let accept = async {
                match &self.context {
                    Some(c) => c.node.accept().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                incoming = accept => match (incoming, &self.context) {
                    (Some(incoming), Some(c)) => drop(self.tasks.spawn(admit(c.clone(), incoming))),
                    _ => self.context = None,
                },
                Some(input) = self.inputs.recv() => self.take(input).await,
                () = touched.notified() => {
                    // First, so that nothing goes to a device just removed.
                    self.review().await;
                    let pushed = self.disk.run(|s| s.session.push(&s.mailbox)).await;
                    self.react(pushed).await;
                }
                () = at(self.dial_at) => self.dial().await,
                () = at(self.mail_at) => self.mail().await,
            }
            while self.tasks.try_join_next().is_some() {}
        }
    }

    async fn take(&mut self, input: Input) {
        match input {
            Input::Up { device, link, addr } => {
                self.dialing.remove(&device);
                {
                    let mut links = lock(&self.links);
                    if links.get(&device).is_some_and(|old| !replaces(&link.dialer, &old.dialer)) {
                        node::close(&link.conn, Close::Bye);
                        return;
                    }
                    if let Some(old) = links.insert(device.clone(), link) {
                        node::close(&old.conn, Close::Bye);
                    }
                }
                tracing::info!(device, "a device is connected");
                let id = device.clone();
                let job = move |s: &mut Store| {
                    s.mailbox.db.run("UPDATE devices SET addr=?1 WHERE id=?2", [&addr, &id])?;
                    // From the start, even if there was a connection: what
                    // went out on that one may be lost with it.
                    s.session.connect(&s.mailbox, &id)
                };
                let r = self.disk.run(job).await;
                self.react(r).await;
                self.events.send(Event::Devices);
            }
            Input::Message { device, serial, data } => {
                if lock(&self.links).get(&device).is_some_and(|l| l.serial == serial) {
                    let r = self.disk.run(move |s| s.session.receive(&mut s.mailbox, &device, &data)).await;
                    self.react(r).await;
                }
            }
            Input::Blob { device, name, data } => {
                let r = self.disk.run(move |s| s.session.stored(&mut s.mailbox, &device, &name, &data)).await;
                self.react(r).await;
            }
            Input::Down { device, serial, refused } => {
                if serial == 0 {
                    self.dialing.remove(&device);
                }
                let current = {
                    let mut links = lock(&self.links);
                    let current = links.get(&device).is_some_and(|l| l.serial == serial);
                    if current {
                        links.remove(&device);
                    }
                    current
                };
                if current {
                    tracing::info!(device, "a device is gone");
                    self.end_session(device.clone()).await;
                    self.dial_soon();
                    self.events.send(Event::Devices);
                }
                if refused {
                    let removed = self.disk.run(move |s| s.mailbox.write(|w| devices::refused_by(w, &device))).await;
                    if removed.unwrap_or(false) {
                        self.events.send(Event::Changed);
                    }
                }
            }
        }
    }

    async fn react(&mut self, r: mail::Result<Reaction>) {
        let r = match r {
            Ok(r) => r,
            Err(e) => return tracing::error!("devices: {e}"),
        };
        for action in r.actions {
            match action {
                Action::Send { device, message } => {
                    if let Some(link) = lock(&self.links).get(&device) {
                        let _ = link.out.send(message);
                    }
                }
                Action::Fetch { device, blob } => {
                    let conn = lock(&self.links).get(&device).map(|l| l.conn.clone());
                    if let (Some(conn), Some(c)) = (conn, &self.context) {
                        self.tasks.spawn(fetch(c.clone(), conn, device, blob));
                    }
                }
            }
        }
        if r.changed {
            // Which also touches: `review` follows.
            self.events.send(Event::Changed);
        }
    }

    async fn end_session(&self, device: String) {
        let end = move |s: &mut Store| {
            s.session.disconnect(&device);
            Ok(())
        };
        let _ = self.disk.run(end).await;
    }

    fn dial_soon(&mut self) {
        self.dial_wait = FIRST_DIAL;
        self.dial_at = Some(Instant::now() + FIRST_DIAL);
    }

    /// Looks who is paired: drops those that no longer are, dials those that
    /// are new, and sees to it that the changes are mailed.
    async fn review(&mut self) {
        let list = match self.disk.run(|s| devices::list(&s.mailbox.db)).await {
            Ok(list) => list,
            Err(e) => return tracing::error!("devices: {e}"),
        };
        let now: HashSet<String> = list.into_iter().map(|d| d.id).collect();
        let gone: Vec<(String, Link)> = lock(&self.links).extract_if(|id, _| !now.contains(id)).collect();
        for (device, link) in gone {
            node::close(&link.conn, Close::NotPaired);
            self.end_session(device).await;
            self.events.send(Event::Devices);
        }
        if !now.is_subset(&self.known) {
            self.dial_wait = FIRST_DIAL;
            self.dial_at = Some(Instant::now());
        }
        if !now.is_empty() && self.mail_at.is_none() {
            self.mail_at = Some(Instant::now() + mail_delay());
        }
        self.known = now;
    }

    /// Dials whoever is not connected, and does so again later: soon at first,
    /// then less often.
    async fn dial(&mut self) {
        self.dial_at = None;
        let Some(c) = &self.context else { return };
        let list = self.disk.run(|s| devices::list(&s.mailbox.db)).await.unwrap_or_default();
        let mut away = false;
        for d in list {
            let Some(node) = d.node else { continue };
            if lock(&self.links).contains_key(&d.id) {
                continue;
            }
            away = true;
            if self.dialing.insert(d.id.clone()) {
                // Where it was last. Without that, its id is looked up.
                let addr = d.addr.filter(|a| !a.is_empty()).unwrap_or(node);
                self.tasks.spawn(call(c.clone(), d.id, addr));
            }
        }
        if away {
            self.dial_at = Some(Instant::now() + self.dial_wait);
            self.dial_wait = (self.dial_wait * 2).min(LONGEST_DIAL);
        }
    }

    async fn mail(&mut self) {
        self.mail_at = None;
        let connected = lock(&self.links).keys().cloned().collect();
        match self.disk.run(move |s| s.mailbox.write(|w| by_mail::queue_if_due(w, &connected))).await {
            Ok(true) => self.events.wake.notify_one(),
            Ok(false) => {}
            Err(e) => tracing::warn!("changes were not mailed to the other devices: {e}"),
        }
    }
}

/// Lets a connection in if it is from one of the account's devices, or from
/// one that wants to be and is expected.
async fn admit(c: Context, incoming: iroh::endpoint::Incoming) {
    let Ok(Ok(conn)) = timeout(GREETING, incoming).await else { return };
    if conn.alpn() == PAIR {
        let gate = lock(&c.gate).clone();
        if gate.is_none_or(|g| g.try_send(conn.clone()).is_err()) {
            node::close(&conn, Close::Refused);
        }
        return;
    }
    let peer = conn.remote_id().to_string();
    match c.disk.run(move |s| devices::by_node(&s.mailbox.db, &peer)).await {
        Ok(Some(device)) => converse(c, conn, device, false).await,
        // Before anything is read.
        _ => node::close(&conn, Close::NotPaired),
    }
}

async fn call(c: Context, device: String, addr: String) {
    match c.node.connect(&addr, node::SYNC).await {
        Ok(conn) => {
            let id = conn.remote_id().to_string();
            // The stored address might be another's by now.
            if c.disk.run(move |s| devices::by_node(&s.mailbox.db, &id)).await.ok().flatten().as_ref() == Some(&device)
            {
                return converse(c, conn, device, true).await;
            }
            node::close(&conn, Close::Bye);
        }
        Err(e) => tracing::debug!(device, "a device does not answer: {e}"),
    }
    let _ = c.input.send(Input::Down { device, serial: 0, refused: false }).await;
}

async fn greet(c: &Context, conn: &Connection, dialed: bool) -> node::Result<(SendStream, RecvStream, Hello)> {
    let lost = |e: iroh::endpoint::ConnectionError| node::Error::Lost(e.to_string());
    let (mut send, mut recv) =
        if dialed { conn.open_bi().await.map_err(lost)? } else { conn.accept_bi().await.map_err(lost)? };
    node::write_json(&mut send, &Hello { device: c.me.clone(), addr: c.node.addr() }).await?;
    let hello = node::read_json(&mut recv).await?;
    Ok((send, recv, hello))
}

/// Carries one connection until it ends.
async fn converse(c: Context, conn: Connection, device: String, dialed: bool) {
    let refused = |conn: &Connection| node::close_reason(conn) == Some(Close::NotPaired);
    let (mut send, mut recv, hello) = match timeout(GREETING, greet(&c, &conn, dialed)).await {
        // It says it is who its endpoint belongs to, or something is wrong.
        Ok(Ok(greeted)) if greeted.2.device == device => greeted,
        _ => {
            let refused = refused(&conn);
            node::close(&conn, Close::Bye);
            if dialed {
                let _ = c.input.send(Input::Down { device, serial: 0, refused }).await;
            }
            return;
        }
    };
    let serial = c.serials.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let (out, mut queue) = mpsc::unbounded_channel::<Vec<u8>>();
    let dialer = if dialed { c.node.id() } else { conn.remote_id().to_string() };
    let link = Link { serial, conn: conn.clone(), dialer, out };
    if c.input.send(Input::Up { device: device.clone(), link, addr: hello.addr }).await.is_err() {
        return;
    }
    let write = async {
        while let Some(message) = queue.recv().await {
            if node::write_frame(&mut send, &message).await.is_err() {
                break;
            }
        }
    };
    let read = async {
        while let Ok(Some(data)) = node::read_frame(&mut recv).await {
            if c.input.send(Input::Message { device: device.clone(), serial, data }).await.is_err() {
                break;
            }
        }
    };
    let serve = async {
        let mut serving = JoinSet::new();
        while let Ok((send, recv)) = conn.accept_bi().await {
            while serving.try_join_next().is_some() {}
            // A few at a time: each holds a whole message.
            while serving.len() >= FETCHES {
                serving.join_next().await;
            }
            serving.spawn(serve(c.clone(), device.clone(), send, recv));
        }
    };
    tokio::select! {
        () = write => {}
        () = read => {}
        () = serve => {}
    }
    // The close may come a moment after what it broke.
    let _ = timeout(Duration::from_millis(100), conn.closed()).await;
    let refused = refused(&conn);
    node::close(&conn, Close::Bye);
    let _ = c.input.send(Input::Down { device, serial, refused }).await;
}

/// Answers a request for a blob: with it, or with nothing.
async fn serve(c: Context, device: String, mut send: SendStream, mut recv: RecvStream) {
    let Ok(name) = recv.read_to_end(64).await else { return };
    let Ok(name) = String::from_utf8(name) else { return };
    if let Ok(Some(data)) = c.disk.run(move |s| blob(&s.mailbox, &device, &name)).await {
        let _ = send.write_all(&data).await;
    }
    let _ = send.finish();
    let _ = send.stopped().await; // which is when it has arrived
}

async fn fetch(c: Context, conn: Connection, device: String, name: String) {
    let Ok(_permit) = c.fetches.acquire().await else { return };
    let get = async {
        let (mut send, mut recv) = conn.open_bi().await.ok()?;
        send.write_all(name.as_bytes()).await.ok()?;
        send.finish().ok()?;
        recv.read_to_end(crate::net::MAX_MESSAGE).await.ok().filter(|d| !d.is_empty())
    };
    match get.await {
        Some(data) => drop(c.input.send(Input::Blob { device, name, data }).await),
        None => tracing::debug!(device, "a message was not to be had from a device"),
    }
}

#[cfg(test)]
mod tests {
    use super::replaces;

    #[test]
    fn both_ends_settle_on_the_same_connection() {
        // Whichever connection an end hears of first, it ends with "a"'s.
        assert!(replaces("a", "b") && !replaces("b", "a"));
        assert!(replaces("a", "a"));
    }
}
