// SPDX-License-Identifier: MPL-2.0
//! Pairing a new device with an account that is on another one already (ADR
//! 0010, amended 2026-10-11). The device that has it makes a one-time code.
//! The new one dials it, says who it is, and waits; a person at the first
//! allows it. The new device then copies the database, every blob, each
//! checked by its SHA-256, and the passwords over the authenticated
//! connection, and becomes a device of the account with an id and a key of
//! its own. A `device.pair` op tells the others.
//!
//! On the wire: the new device opens the first stream and sends `Request`,
//! gets a `Manifest`, and sends `Done` when it has everything; the answer to
//! that is the end of the stream, when it is paired. Each file goes over a
//! stream of its own: its name there, a byte that says whether it exists and
//! its content back. A refusal is how the connection is closed.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD as BASE64;
use iroh::SecretKey;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::{JoinSet, spawn_blocking};
use tokio::time::{Instant, sleep_until, timeout};

use super::devices::lock;
use super::disk::Disk;
use super::events::{Event, Events};
use super::{Account, Secret, at_rest};
use crate::crypto::seal::{self, Key};
use crate::mail::mailbox::Query;
use crate::mail::{self, Mailbox};
use crate::mime::headers::normalize_addr;
use crate::payload;
use crate::store::oplog::kind;
use crate::store::{BlobStore, Config, Database, config, snapshot};
use crate::sync::devices;
use crate::sync::node::{self, Close, Node, Options, PAIR, Reach, Relay};

/// How long a code can be used.
pub const VALID: Duration = Duration::from_secs(10 * 60);
/// For everything that no person has to answer.
const ANSWER: Duration = Duration::from_secs(30);
const PREFIX: &str = "E3PAIR2:";
const VERSION: u32 = 1;
/// The name of the database on the wire; blobs go by their SHA-256.
const DATABASE: &str = "db";
/// Files copied at once.
const AT_ONCE: usize = 8;
const PIECE: usize = 256 * 1024;
const NAME_LENGTH: usize = 64;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("this is not a pairing code")]
    Code,
    /// Used, too old, or not this device's.
    #[error("the code is not valid any more")]
    Refused,
    #[error("the code expired")]
    Expired,
    #[error("the person at the other device did not allow it")]
    Denied,
    #[error("the other device offered another account")]
    OtherAccount,
    #[error("something was damaged, here or on the way")]
    Damaged,
    #[error(transparent)]
    Node(node::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    AtRest(#[from] at_rest::Error),
    #[error(transparent)]
    Mail(#[from] mail::Error),
}

impl From<node::Error> for Error {
    fn from(e: node::Error) -> Self {
        match e {
            node::Error::Closed(Close::Denied) => Self::Denied,
            node::Error::Closed(Close::Refused | Close::NotPaired) => Self::Refused,
            node::Error::Closed(Close::Damaged) => Self::Damaged,
            e => Self::Node(e),
        }
    }
}

impl From<crate::store::Error> for Error {
    fn from(e: crate::store::Error) -> Self {
        Self::Mail(e.into())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

fn lost(e: impl fmt::Display) -> Error {
    Error::Node(node::Error::Lost(e.to_string()))
}

/// What the new device needs to know, as text to scan or paste.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Code {
    #[serde(rename = "a")]
    addr: String,
    #[serde(rename = "t")]
    token: String,
    /// The account's address, to show before joining.
    #[serde(rename = "m")]
    pub account: String,
    /// The relay setting of the device that made it.
    #[serde(rename = "r")]
    relay: String,
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let json = serde_json::to_vec(self).map_err(|_| fmt::Error)?;
        write!(f, "{PREFIX}{}", BASE64.encode(json))
    }
}

impl FromStr for Code {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let read = || {
            let json = BASE64.decode(s.trim().strip_prefix(PREFIX)?).ok()?;
            serde_json::from_slice::<Self>(&json).ok()
        };
        read().filter(|c| !c.addr.is_empty() && !c.token.is_empty() && c.account.contains('@')).ok_or(Error::Code)
    }
}

#[derive(Serialize, Deserialize)]
struct Request {
    token: String,
    name: String,
    device: String,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    v: u32,
    account: String,
    device: String,
    name: String,
    addr: String,
    db: File,
    /// The copy's own key (ADR 0023). Like the passwords, it travels nowhere
    /// but inside this connection.
    db_key: String,
    blobs: Vec<File>,
    secrets: Vec<(String, String)>,
}

#[derive(Clone, Serialize, Deserialize)]
struct File {
    /// Its SHA-256.
    name: String,
    size: u64,
}

#[derive(Serialize, Deserialize)]
struct Done {}

/// Secrets the other device should have too. Backups are each device's own.
const SHARED: [(Secret, &str); 3] =
    [(Secret::IncomingPassword, "incoming"), (Secret::SmtpPassword, "smtp"), (Secret::OAuthRefresh, "oauth")];

/// How far a copy has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// The other device has been asked: the person there has to allow it.
    Asked,
    Copied {
        done: u64,
        total: u64,
    },
}

// ------------------------------------------------------------------ offering

/// A code that is waiting for a new device. Dropping it takes it back.
pub struct Offer {
    code: Code,
    expires: Instant,
    /// Closed when this is dropped, and then whoever has the code is refused.
    arrivals: mpsc::Receiver<Connection>,
    side: Offering,
}

/// What the offering side works with.
struct Offering {
    disk: Disk,
    dir: PathBuf,
    key: Key,
    node: Node,
    account: String,
    secrets: Vec<(String, String)>,
    events: Events,
}

impl Account {
    /// Makes a code with which one other device can join this account. The
    /// future needs no access to the account.
    pub fn offer(&mut self) -> Result<impl Future<Output = Result<Offer>> + use<>> {
        let vault = self.vault();
        let secrets = SHARED
            .iter()
            .map(|(s, name)| Ok(((*name).to_owned(), vault.read(&self.mailbox.db, *s)?)))
            .collect::<Result<Vec<_>>>()?;
        let account = self.mailbox.config().get(config::ADDR)?;
        let relay = self.mailbox.config().get(config::P2PRELAY)?;
        let (dir, key, events) = (self.dir().to_path_buf(), self.key().clone(), self.events().clone());
        let devices = self.start_devices()?;
        let (starting, gate) = (devices.node(), devices.gate());
        Ok(async move {
            let node = starting.await.map_err(|e| Error::Node(node::Error::Start(e)))?;
            // So that the code has a relay in it. Without one the addresses
            // are known at once.
            if Relay::from_setting(&relay) != Relay::Off {
                node.online(Duration::from_secs(3)).await;
            }
            let mailbox = Mailbox::open(&dir, &key)?;
            let token = hex::encode(seal::random::<16>());
            let code = Code { addr: node.addr(), token, account: account.clone(), relay };
            let (arrive, arrivals) = mpsc::channel(4);
            *lock(&gate) = Some(arrive);
            let side = Offering { disk: Disk::new(mailbox), dir, key, node, account, secrets, events };
            Ok(Offer { code, expires: Instant::now() + VALID, arrivals, side })
        })
    }
}

impl Offer {
    pub fn code(&self) -> &Code {
        &self.code
    }

    /// Waits for a device that has the code. There is one device for each
    /// code: the next is refused.
    pub async fn requested(mut self) -> Result<Requested> {
        loop {
            let conn = tokio::select! {
                () = sleep_until(self.expires) => return Err(Error::Expired),
                conn = self.arrivals.recv() => conn.ok_or(Error::Refused)?,
            };
            let ask = async {
                let (send, mut recv) = conn.accept_bi().await.map_err(lost)?;
                Ok::<_, Error>((send, node::read_json::<Request>(&mut recv).await?, recv))
            };
            match timeout(Duration::from_secs(10), ask).await {
                // Compared by their hashes, which tells nobody how much of a
                // guess was right.
                Ok(Ok((send, r, recv)))
                    if Sha256::digest(&r.token) == Sha256::digest(&self.code.token) && !r.device.is_empty() =>
                {
                    let name: String = r.name.trim().chars().take(NAME_LENGTH).collect();
                    return Ok(Requested { name, device: r.device, conn, send, recv, side: self.side });
                }
                _ => node::close(&conn, Close::Refused),
            }
        }
    }
}

/// A new device that has the code, waiting to be allowed.
pub struct Requested {
    /// What it calls itself. Empty if it has not said.
    pub name: String,
    device: String,
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    side: Offering,
}

impl Requested {
    /// Completes when the other device gives up.
    pub async fn gone(&self) {
        self.conn.closed().await;
    }

    pub fn deny(self) {
        node::close(&self.conn, Close::Denied);
    }

    /// Lets it copy the account. When this returns it is one of its devices.
    pub async fn allow(mut self, progress: impl Fn(Progress)) -> Result<()> {
        let out = self.copy(progress).await;
        if let Err(e) = &out {
            tracing::warn!("pairing failed: {e}");
            node::close(&self.conn, if matches!(e, Error::Damaged) { Close::Damaged } else { Close::Bye });
        }
        self.side.disk.close().await;
        out
    }

    async fn copy(&mut self, progress: impl Fn(Progress)) -> Result<()> {
        // Beside the account, which is on a disk that has room for it.
        let tmp = tempfile::Builder::new().prefix(".pairing-").tempdir_in(&self.side.dir)?;
        let path = tmp.path().join("copy.db");
        let copy_key = Key::random();
        let (to, key, new) = (path.clone(), self.side.key.clone(), copy_key.clone());
        let (blobs, name) = self
            .side
            .disk
            .run(move |m| {
                snapshot(&m.db, &key, &to, &new)?;
                // What the copy refers to, whatever happens here meanwhile.
                let names = BlobStore::referenced(&*Database::open(&to, &new)?)?;
                let blobs = names.into_iter().filter_map(|name| Some(File { size: m.blobs.size(&name)?, name }));
                Ok((blobs.collect::<Vec<_>>(), m.config().get(config::DEVICE_NAME)?))
            })
            .await?;
        let db = hash_file(&path).await?;
        let total = db.size + blobs.iter().map(|b| b.size).sum::<u64>();
        let manifest = Manifest {
            v: VERSION,
            account: self.side.account.clone(),
            device: self.side.disk.run(|m| Ok(m.ops.device_id().to_owned())).await?,
            name,
            addr: self.side.node.addr(),
            db,
            db_key: copy_key.to_hex().to_string(),
            blobs,
            secrets: self.side.secrets.clone(),
        };
        node::write_json(&mut self.send, &manifest).await?;

        let sent = Arc::new(AtomicU64::new(0));
        let mut serving = JoinSet::new();
        let mut done = std::pin::pin!(node::read_json::<Done>(&mut self.recv));
        loop {
            tokio::select! {
                done = &mut done => {
                    done.map_err(|e| node::explain(&self.conn, e))?;
                    break;
                }
                stream = self.conn.accept_bi(), if serving.len() < AT_ONCE => {
                    let (send, recv) = stream.map_err(|e| node::explain(&self.conn, node::Error::Lost(e.to_string())))?;
                    serving.spawn(serve(self.side.disk.clone(), path.clone(), send, recv, sent.clone()));
                }
                Some(served) = serving.join_next() => {
                    served.map_err(lost)??;
                    progress(Progress::Copied { done: sent.load(Ordering::Relaxed), total });
                }
            }
        }

        let (device, name, node) = (self.device.clone(), self.name.clone(), self.conn.remote_id().to_string());
        self.side.disk.run(move |m| m.write(|w| devices::pair(w, &device, &name, Some(&node)))).await?;
        self.side.events.send(Event::Changed);
        let _ = self.send.finish();
        // The other side closes when it has heard.
        let _ = timeout(ANSWER, self.conn.closed()).await;
        Ok(())
    }
}

async fn hash_file(path: &Path) -> std::io::Result<File> {
    let mut f = tokio::fs::File::open(path).await?;
    let (mut hash, mut size, mut piece) = (Sha256::new(), 0, vec![0; PIECE]);
    loop {
        let n = f.read(&mut piece).await?;
        if n == 0 {
            return Ok(File { name: hex::encode(hash.finalize()), size });
        }
        hash.update(&piece[..n]);
        size += n as u64;
    }
}

/// Sends the file that is asked for. A blob that is gone by now is said to
/// be: the message it belonged to is, too, and the new device will hear that.
/// One that is there but does not open stops the copy.
async fn serve(
    disk: Disk,
    db: PathBuf,
    mut send: SendStream,
    mut recv: RecvStream,
    sent: Arc<AtomicU64>,
) -> Result<()> {
    let name = recv.read_to_end(NAME_LENGTH).await.map_err(lost)?;
    let name = String::from_utf8(name).map_err(|_| Error::Node(node::Error::Unexpected))?;
    if name == DATABASE {
        let mut f = tokio::fs::File::open(&db).await?;
        send.write_all(&[1]).await.map_err(lost)?;
        let mut piece = vec![0; PIECE];
        loop {
            let n = f.read(&mut piece).await?;
            if n == 0 {
                break;
            }
            send.write_all(&piece[..n]).await.map_err(lost)?;
            sent.fetch_add(n as u64, Ordering::Relaxed);
        }
    } else {
        let (exists, data) = disk.run(move |m| Ok((m.blobs.exists(&name), m.blobs.get(&name)))).await?;
        match (exists, data) {
            (true, None) => return Err(Error::Damaged),
            (_, None) => send.write_all(&[0]).await.map_err(lost)?,
            (_, Some(data)) => {
                send.write_all(&[1]).await.map_err(lost)?;
                send.write_all(&data).await.map_err(lost)?;
                sent.fetch_add(data.len() as u64, Ordering::Relaxed);
            }
        }
    }
    send.finish().map_err(lost)
}

// ------------------------------------------------------------------- joining

/// A copied account, for `Engine::adopt_joined`. Dropped, it is deleted.
pub struct Joined {
    _work: TempDir,
    staged: PathBuf,
    secrets: Vec<(Secret, String)>,
}

impl Joined {
    pub(super) fn parts(&self) -> (&Path, &[(Secret, String)]) {
        (&self.staged, &self.secrets)
    }
}

/// Copies the account a code is for into a directory under `root`, which is
/// the engine's, as a device called `name`.
pub async fn join(root: &Path, code: &Code, name: &str, progress: impl Fn(Progress)) -> Result<Joined> {
    let relay = Relay::from_setting(&code.relay);
    // An offer that can only be reached on this machine is answered from it.
    let here = relay == Relay::Off && node::only_loopback(&code.addr);
    let reach = if here { Reach::Loopback } else { Reach::Any };
    // From now on this is the account's endpoint on this device.
    let secret = SecretKey::generate();
    let node = Node::start(Options { secret: secret.clone(), relay, port: 0, reach }).await?;
    let new = Joining { root, code, name: name.trim(), secret, reach };
    let out = async {
        let conn = timeout(ANSWER, node.connect(&code.addr, PAIR)).await.map_err(lost)??;
        let out = new.copy(&conn, &progress).await.map_err(|e| match e {
            Error::Node(e) => node::explain(&conn, e).into(),
            e => e,
        });
        node::close(&conn, Close::Bye);
        out
    };
    let out = out.await;
    // Before the account starts its own with the same key.
    node.close().await;
    out
}

struct Joining<'a> {
    root: &'a Path,
    code: &'a Code,
    name: &'a str,
    secret: SecretKey,
    reach: Reach,
}

impl Joining<'_> {
    async fn copy(self, conn: &Connection, progress: &impl Fn(Progress)) -> Result<Joined> {
        let device = uuid::Uuid::new_v4().to_string();
        let (mut send, mut recv) = conn.open_bi().await.map_err(lost)?;
        let name: String = self.name.chars().take(NAME_LENGTH).collect();
        let request = Request { token: self.code.token.clone(), name: name.clone(), device: device.clone() };
        node::write_json(&mut send, &request).await?;
        progress(Progress::Asked);
        // As long as it takes the person there.
        let manifest: Manifest = timeout(VALID, node::read_json(&mut recv)).await.map_err(|_| Error::Expired)??;
        if manifest.v != VERSION {
            return Err(Error::Node(node::Error::Unexpected));
        }
        if normalize_addr(&manifest.account) != normalize_addr(&self.code.account) {
            return Err(Error::OtherAccount);
        }

        let work = tempfile::Builder::new().prefix(".join-").tempdir_in(self.root)?;
        let staged = work.path().join("account");
        std::fs::create_dir(&staged)?;
        let key = at_rest::stage(&staged)?;
        let blobs = BlobStore::open(&staged.join("blobs"), &key)?;
        let total = manifest.db.size + manifest.blobs.iter().map(|b| b.size).sum::<u64>();
        let done = Arc::new(AtomicU64::new(0));
        let mut copying = JoinSet::new();
        copying.spawn(copy_database(conn.clone(), staged.join("mail.db"), manifest.db.clone(), done.clone()));
        let mut left = manifest.blobs.iter().cloned();
        loop {
            while copying.len() < AT_ONCE
                && let Some(file) = left.next()
            {
                copying.spawn(copy_blob(conn.clone(), blobs.clone(), file, done.clone()));
            }
            let Some(copied) = copying.join_next().await else { break };
            copied.map_err(lost)??;
            progress(Progress::Copied { done: done.load(Ordering::Relaxed), total });
        }

        let from = conn.remote_id().to_string();
        let (secret, relay, reach) = (hex::encode(self.secret.to_bytes()), self.code.relay.clone(), self.reach);
        let secrets = SHARED.iter().filter_map(|(s, name)| {
            let (_, value) = manifest.secrets.iter().find(|(n, _)| n == name)?;
            Some((*s, value.clone()))
        });
        let secrets = secrets.collect();
        let dir = staged.clone();
        let settle = move || -> Result<()> {
            let its_key = Key::from_hex(&manifest.db_key).ok_or(Error::Damaged)?;
            let mut db = Database::open(&dir.join("mail.db"), &its_key)?;
            db.rekey(&key)?;
            let c = Config::new(&db);
            c.set(config::DEVICE_ID, &device)?;
            c.set(config::DEVICE_NAME, &name)?;
            c.set(config::P2PSECRET, &secret)?;
            c.set(config::P2PRELAY, &relay)?;
            c.set_int(config::P2PLOOPBACK, (reach == Reach::Loopback).into())?;
            drop(db);
            let mut m = Mailbox::open(&dir, &key)?;
            m.write(|w| {
                // The one it came from is the first it knows, besides those
                // that one knew.
                devices::remember(w, &manifest.device, &manifest.name, Some(&from))?;
                w.run("UPDATE devices SET addr=?1 WHERE id=?2", [&manifest.addr, &manifest.device])?;
                // What the copy holds is here now. Unless that is said, the
                // others keep it on the server for good.
                for key in w.column::<String>("SELECT remote_key FROM server_msgs WHERE deleted=0", [])? {
                    w.record(kind::SERVER_ACK, &payload! {"key": key})?;
                }
                Ok(())
            })?;
            Ok(())
        };
        spawn_blocking(settle).await.map_err(lost)??;

        // Everything is in place. Once the other side has taken this device
        // in, which is when it ends the stream, the account can be used.
        node::write_json(&mut send, &Done {}).await?;
        match timeout(ANSWER, node::read_frame(&mut recv)).await.map_err(lost)?? {
            None => Ok(Joined { _work: work, staged, secrets }),
            Some(_) => Err(Error::Node(node::Error::Unexpected)),
        }
    }
}

/// Asks for a file. None if it does not exist any more.
async fn ask(conn: &Connection, name: &str) -> Result<Option<RecvStream>> {
    let (mut send, mut recv) = conn.open_bi().await.map_err(lost)?;
    send.write_all(name.as_bytes()).await.map_err(lost)?;
    send.finish().map_err(lost)?;
    let mut exists = [0];
    recv.read_exact(&mut exists).await.map_err(lost)?;
    Ok((exists[0] == 1).then_some(recv))
}

async fn copy_database(conn: Connection, to: PathBuf, file: File, done: Arc<AtomicU64>) -> Result<()> {
    let mut recv = ask(&conn, DATABASE).await?.ok_or(Error::Damaged)?;
    let mut f = tokio::fs::File::create(&to).await?;
    let (mut hash, mut size) = (Sha256::new(), 0);
    while let Some(chunk) = recv.read_chunk(PIECE).await.map_err(lost)? {
        hash.update(&chunk);
        f.write_all(&chunk).await?;
        size += chunk.len() as u64;
        if size > file.size {
            return Err(Error::Damaged);
        }
        done.fetch_add(chunk.len() as u64, Ordering::Relaxed);
    }
    f.sync_all().await?;
    if hex::encode(hash.finalize()) == file.name { Ok(()) } else { Err(Error::Damaged) }
}

async fn copy_blob(conn: Connection, blobs: BlobStore, file: File, done: Arc<AtomicU64>) -> Result<()> {
    let Some(mut recv) = ask(&conn, &file.name).await? else { return Ok(()) };
    let data = recv.read_to_end(usize::try_from(file.size).map_err(|_| Error::Damaged)?).await.map_err(lost)?;
    let size = data.len() as u64;
    // It is named by its content: anything else was changed on the way, or
    // is not what it claims to be.
    let name = spawn_blocking(move || blobs.put(&data)).await.map_err(lost)??;
    if name != file.name {
        return Err(Error::Damaged);
    }
    done.fetch_add(size, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Another device that offers `db` and one blob under names that may not
    /// be theirs.
    async fn offer(db: (&str, &[u8]), blob: (&str, &[u8])) -> Result<Joined> {
        let options = Options { secret: SecretKey::generate(), relay: Relay::Off, port: 0, reach: Reach::Loopback };
        let node = Node::start(options).await.unwrap();
        let code = Code { addr: node.addr(), token: "t".into(), account: "a@x.test".into(), relay: "off".into() };
        let file = |(name, data): (&str, &[u8])| File { name: name.to_owned(), size: data.len() as u64 };
        let manifest = Manifest {
            v: VERSION,
            account: "a@x.test".into(),
            device: "d".into(),
            name: String::new(),
            addr: String::new(),
            db: file(db),
            db_key: Key::random().to_hex().to_string(),
            blobs: vec![file(blob)],
            secrets: Vec::new(),
        };
        let answer = async {
            let conn = node.accept().await.unwrap().await.unwrap();
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            node::read_json::<Request>(&mut recv).await.unwrap();
            node::write_json(&mut send, &manifest).await.unwrap();
            while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                let asked = recv.read_to_end(NAME_LENGTH).await.unwrap();
                let data = if asked == DATABASE.as_bytes() { db.1 } else { blob.1 };
                let _ = send.write_all(&[&[1], data].concat()).await;
                let _ = send.finish();
            }
        };
        let root = tempfile::tempdir().unwrap();
        let (joined, ()) = tokio::join!(join(root.path(), &code, "x", |_| ()), answer);
        joined
    }

    #[tokio::test]
    async fn what_is_not_what_its_name_says_is_not_taken() {
        let good = seal::sha256_hex(b"content");
        let other = seal::sha256_hex(b"other");
        let blob = offer((&good, b"content"), (&other, b"content")).await;
        assert!(matches!(blob, Err(Error::Damaged)));
        let db = offer((&other, b"content"), (&good, b"content")).await;
        assert!(matches!(db, Err(Error::Damaged)));
        // Named rightly, these get as far as being opened.
        let neither = offer((&good, b"content"), (&good, b"content")).await;
        assert!(matches!(neither, Err(Error::Mail(_))));
    }
}
