// SPDX-License-Identifier: MPL-2.0
//! What a backup looks like where it is kept:
//!
//! - `key`: the master key, sealed with a key from the passphrase;
//! - `objects/<hex>`: each blob, and the database in pieces, sealed and bound
//!   to their names, which are an HMAC of the content's SHA-256. So the place
//!   cannot test whether it holds a message it knows;
//! - `snapshots/<device>-<time>`: a sealed manifest for each backup.
//!
//! Only what is not there yet is sent.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD as BASE64;
use bytes::Bytes;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinSet;

use super::{Destination, Error, Result, blocking, io};
use crate::crypto::seal::{self, KdfParams, Key, sha256_hex};
use crate::store::BlobStore;
use crate::util::time::date_utc;

/// The C++ version's are 1 (ADR 0028).
const VERSION: u32 = 2;
const KEY: &str = "key";
const KEY_AD: &[u8] = b"e3backup key v2";
const OBJECTS: &str = "objects";
const SNAPSHOTS: &str = "snapshots";
/// The database goes up in pieces of this size.
const PIECE: usize = if cfg!(test) { 64 << 10 } else { 8 << 20 };
/// Requests at once. Each may hold a whole message in memory.
const AT_ONCE: usize = 6;
/// How many messages are read back after each backup.
const SAMPLE: usize = 16;

#[derive(Serialize, Deserialize)]
struct KeyFile {
    v: u32,
    #[serde(default)]
    kdf: Kdf,
    #[serde(default)]
    key: String,
    /// Made with the master key over the rest, so that a device that has only
    /// that can tell that the passphrase would still give it.
    #[serde(default)]
    proof: String,
}

impl KeyFile {
    fn proof(&self, master: &Key) -> String {
        let of = serde_json::to_vec(&(self.v, &self.kdf, &self.key)).expect("plain JSON");
        hex::encode(seal::hmac(&master.derive("e3backup proof"), &of))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Kdf {
    alg: String,
    /// KiB.
    m: u32,
    t: u32,
    p: u32,
    salt: String,
}

/// What a backup is of, for its manifest.
#[derive(Clone)]
pub struct About {
    pub account: String,
    pub device: String,
    pub device_name: String,
    /// Milliseconds since the epoch.
    pub created: i64,
    /// What a restored account needs to connect again.
    pub secrets: Vec<(String, String)>,
}

/// What to back up: a copy of the database, and the blobs it refers to.
#[derive(Clone)]
pub struct Source {
    pub db: PathBuf,
    /// The copy's own.
    pub db_key: Key,
    pub blobs: BlobStore,
    pub names: Vec<String>,
    pub about: About,
}

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    v: u32,
    pub account: String,
    pub device: String,
    pub device_name: String,
    pub created: i64,
    pub secrets: Vec<(String, String)>,
    pub db_key: String,
    /// The database's pieces, in order. As everything here is sealed and each
    /// piece is checked by itself, all of them together need no checking.
    db: Vec<String>,
    /// By SHA-256.
    blobs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub name: String,
    /// Tells devices apart. Only `Manifest` says which one it is.
    pub device: String,
    /// Milliseconds since the epoch.
    pub created: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub snapshot: String,
    pub sent: usize,
    pub reused: usize,
    /// Of what was sent, before it was sealed.
    pub bytes: u64,
    /// Messages or attachments that are damaged here, and so not in it.
    pub damaged: usize,
}

/// How many snapshots of each device stay. The newest is one of its days, so
/// it always does.
#[derive(Debug, Clone, Copy)]
pub struct Keep {
    pub days: usize,
    pub weeks: usize,
    pub months: usize,
    /// Objects that nothing needs stay this long: another device's backup may
    /// be writing just now.
    pub grace: Duration,
}

pub const KEEP: Keep = Keep { days: 7, weeks: 4, months: 6, grace: Duration::from_secs(24 * 3600) };

struct Keys {
    master: Key,
    names: Key,
    objects: Key,
    snapshots: Key,
}

#[derive(Clone)]
pub struct Repository {
    place: Arc<Destination>,
    keys: Arc<Keys>,
}

/// Runs `job` for each of them, a few at a time. The first error stops all.
async fn each<T, F>(items: impl IntoIterator<Item = T>, mut job: impl FnMut(T) -> F) -> Result<()>
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    let mut running = JoinSet::new();
    for item in items {
        if running.len() >= AT_ONCE {
            joined(running.join_next().await)?;
        }
        running.spawn(job(item));
    }
    while !running.is_empty() {
        joined(running.join_next().await)?;
    }
    Ok(())
}

fn joined(done: Option<Result<Result<()>, tokio::task::JoinError>>) -> Result<()> {
    match done {
        Some(Ok(r)) => r,
        Some(Err(e)) => std::panic::resume_unwind(e.into_panic()),
        None => Ok(()),
    }
}

/// Marks how what follows is packed.
const PLAIN: u8 = 0;
const DEFLATED: u8 = 1;

/// The database is encrypted: there is nothing to gain from `deflate`.
fn pack(data: &[u8], deflate: bool) -> Vec<u8> {
    if !deflate {
        return [&[PLAIN], data].concat();
    }
    let mut out = vec![DEFLATED];
    let mut z = flate2::write::DeflateEncoder::new(&mut out, Compression::default());
    // Writing to memory does not fail.
    let packed = std::io::Write::write_all(&mut z, data).and_then(|()| z.finish().map(|_| ()));
    if packed.is_ok() && out.len() <= data.len() { out } else { pack(data, false) }
}

fn unpack(data: &[u8]) -> Option<Vec<u8>> {
    match data.split_first()? {
        (&PLAIN, data) => Some(data.to_vec()),
        (&DEFLATED, data) => {
            let mut out = Vec::new();
            std::io::Read::read_to_end(&mut flate2::read::DeflateDecoder::new(data), &mut out).ok()?;
            Some(out)
        }
        _ => None,
    }
}

async fn stretch(passphrase: &str, p: KdfParams) -> Option<Key> {
    let passphrase = zeroize::Zeroizing::new(passphrase.to_owned());
    blocking(move || seal::argon2id(&passphrase, &p)).await
}

impl Repository {
    /// With the master key, as this device keeps it.
    pub fn new(place: Destination, master: Key) -> Self {
        Self::with(Arc::new(place), master)
    }

    fn with(place: Arc<Destination>, master: Key) -> Self {
        let keys = Keys {
            names: master.derive("e3backup names"),
            objects: master.derive("e3backup objects"),
            snapshots: master.derive("e3backup snapshots"),
            master,
        };
        Self { place, keys: Arc::new(keys) }
    }

    pub fn master(&self) -> &Key {
        &self.keys.master
    }

    #[cfg(test)]
    pub(super) fn place_for_tests(&self) -> &Destination {
        &self.place
    }

    /// The backups that are there. `Nothing` if there are none.
    pub async fn unlock(place: Destination, passphrase: &str) -> Result<Self> {
        let place = Arc::new(place);
        let file = place.get(KEY).await?.ok_or(Error::Nothing)?;
        Self::unlock_with(place, &file, passphrase).await
    }

    async fn unlock_with(place: Arc<Destination>, file: &[u8], passphrase: &str) -> Result<Self> {
        let damaged = || Error::Damaged(KEY.into());
        let file: KeyFile = serde_json::from_slice(file).map_err(|_| damaged())?;
        if file.v != VERSION || file.kdf.alg != "argon2id" {
            return Err(Error::Version);
        }
        let k = file.kdf;
        // Whoever has the place can write this file. It must not cost this
        // device gigabytes, or minutes.
        if !(8..=1024 * 1024).contains(&k.m) || !(1..=20).contains(&k.t) || !(1..=8).contains(&k.p) {
            return Err(damaged());
        }
        let salt = BASE64.decode(&k.salt).map_err(|_| damaged())?;
        let sealed = BASE64.decode(&file.key).map_err(|_| damaged())?;
        let params = KdfParams { memory_kib: k.m, iterations: k.t, parallelism: k.p, salt };
        let key = stretch(passphrase, params).await.ok_or_else(damaged)?;
        let master = seal::open(&key, &sealed, KEY_AD).and_then(|m| Key::from_slice(&m)).ok_or(Error::Passphrase)?;
        Ok(Self::with(place, master))
    }

    /// Opens what is there, or makes a new one. Another device of the account
    /// may have made it: then both back up into it, and the passphrase has to
    /// be the same.
    pub async fn open_or_create(place: Destination, passphrase: &str, params: KdfParams) -> Result<Self> {
        let place = Arc::new(place);
        if let Some(file) = place.get(KEY).await? {
            return Self::unlock_with(place, &file, passphrase).await;
        }
        let kdf = Kdf {
            alg: "argon2id".into(),
            m: params.memory_kib,
            t: params.iterations,
            p: params.parallelism,
            salt: BASE64.encode(&params.salt),
        };
        let key = stretch(passphrase, params).await.ok_or(Error::Passphrase)?;
        let master = Key::random();
        let sealed = seal::seal(&key, master.as_bytes(), KEY_AD);
        let mut file = KeyFile { v: VERSION, kdf, key: BASE64.encode(sealed), proof: String::new() };
        file.proof = file.proof(&master);
        let file = serde_json::to_vec(&file).expect("plain JSON");
        place.prepare().await?;
        place.put(KEY, file.into()).await?;
        // As it is there now: another device may have done the same at once,
        // and one of the two keys is gone. Should that be this one, and only
        // after this, then `check_key` finds out.
        let file = place.get(KEY).await?.ok_or(Error::Nothing)?;
        Self::unlock_with(place, &file, passphrase).await
    }

    /// Without the key file nobody could open what is backed up, and another
    /// one would not open it either. Two devices that set up at once, for
    /// example, leave one key.
    async fn check_key(&self) -> Result<()> {
        let Some(file) = self.place.get(KEY).await? else {
            // Where even the folder is gone, such as a disk that is not
            // plugged in, that is what is wrong.
            self.objects().await?;
            return Err(Error::Nothing);
        };
        let file: KeyFile = serde_json::from_slice(&file).map_err(|_| Error::Damaged(KEY.into()))?;
        if file.v != VERSION {
            return Err(Error::Version);
        }
        if file.proof(&self.keys.master) == file.proof { Ok(()) } else { Err(Error::Passphrase) }
    }

    fn object(&self, sha256: &str) -> String {
        let name = seal::hmac(&self.keys.names, format!("object:{sha256}").as_bytes());
        format!("{OBJECTS}/{}", hex::encode(name))
    }

    /// What `Snapshot::device` is for this device.
    pub fn device_tag(&self, device: &str) -> String {
        let tag = seal::hmac(&self.keys.names, format!("device:{device}").as_bytes());
        hex::encode(&tag[..8])
    }

    async fn put(
        &self,
        name: &str,
        key: impl Fn(&Keys) -> &Key + Send + 'static,
        plain: Vec<u8>,
        deflate: bool,
    ) -> Result<()> {
        let (keys, ad) = (self.keys.clone(), name.to_owned());
        let sealed = blocking(move || seal::seal(key(&keys), &pack(&plain, deflate), ad.as_bytes())).await;
        self.place.put(name, sealed.into()).await
    }

    async fn open(&self, name: &str, key: impl Fn(&Keys) -> &Key + Send + 'static, sealed: Bytes) -> Result<Vec<u8>> {
        let (keys, ad) = (self.keys.clone(), name.to_owned());
        let plain = blocking(move || unpack(&seal::open(key(&keys), &sealed, ad.as_bytes())?)).await;
        plain.ok_or_else(|| Error::Damaged(name.to_owned()))
    }

    /// The content, if it is there and is what its name says.
    async fn content(&self, name: &str) -> Result<Vec<u8>> {
        let damaged = || Error::Damaged(name.to_owned());
        let sealed = self.place.get(name).await?.ok_or_else(damaged)?;
        let plain = self.open(name, |k| &k.objects, sealed).await?;
        let (sha256, plain) = blocking(move || (sha256_hex(&plain), plain)).await;
        if self.object(&sha256) == name { Ok(plain) } else { Err(damaged()) }
    }

    async fn objects(&self) -> Result<Vec<super::Entry>> {
        self.place.list(OBJECTS).await
    }

    async fn names(&self) -> Result<HashSet<String>> {
        Ok(self.objects().await?.into_iter().map(|e| format!("{OBJECTS}/{}", e.name)).collect())
    }

    /// Backs up, reads back what it wrote, and removes what is no longer
    /// needed. A backup that cannot be read back is not one: it is made again,
    /// once, without what was damaged there.
    pub async fn run(&self, source: &Source, progress: impl Fn(usize, usize)) -> Result<Report> {
        self.check_key().await?;
        let mut again = true;
        loop {
            let report = self.send(source, &progress).await?;
            let bad = match self.check(&report.snapshot, SAMPLE).await {
                Ok(bad) => bad,
                Err(Error::Damaged(name)) => vec![name],
                Err(e) => return Err(e),
            };
            let Some(first) = bad.first() else {
                self.prune(&KEEP, source.about.created, Some(&source.about.device)).await?;
                return Ok(report);
            };
            let e = Error::Damaged(first.clone());
            tracing::warn!("{} objects do not read back, such as: {e}", bad.len());
            // Gone, they are sent again. Left there, each backup would take
            // them for good.
            self.place.remove(&report.snapshot).await?;
            for name in &bad {
                self.place.remove(name).await?;
            }
            if !std::mem::take(&mut again) {
                return Err(e);
            }
        }
    }

    /// Sends what is not there yet, and then the manifest.
    pub(super) async fn send(&self, source: &Source, progress: impl Fn(usize, usize)) -> Result<Report> {
        let there = Arc::new(Mutex::new(self.names().await?));
        let (sent, bytes) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicU64::new(0)));
        let is_new = {
            let there = there.clone();
            move |name: &str| there.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_owned())
        };
        let mut reused = 0;

        let mut db = tokio::fs::File::open(&source.db).await.map_err(io(&source.db))?;
        let size = db.metadata().await.map_err(io(&source.db))?.len();
        let count = usize::try_from(size.div_ceil(PIECE as u64)).unwrap_or(0);
        let total = count + source.names.len();
        let mut pieces = Vec::new();
        for _ in 0..count {
            let mut piece = Vec::new();
            (&mut db).take(PIECE as u64).read_to_end(&mut piece).await.map_err(io(&source.db))?;
            let name = self.object(&sha256_hex(&piece));
            if is_new(&name) {
                bytes.fetch_add(piece.len() as u64, Ordering::Relaxed);
                self.put(&name, |k| &k.objects, piece, false).await?;
                sent.fetch_add(1, Ordering::Relaxed);
            } else {
                reused += 1;
            }
            pieces.push(name);
            progress(pieces.len(), total);
        }

        // Blobs, by the names they have here already.
        let unreadable = Arc::new(Mutex::new(HashSet::new()));
        let mut done = pieces.len();
        let mut missing = Vec::new();
        for sha256 in &source.names {
            if is_new(&self.object(sha256)) {
                missing.push(sha256.clone());
            } else {
                reused += 1;
                done += 1;
            }
        }
        let finished = Arc::new(AtomicUsize::new(done));
        let job = |sha256: String| {
            // Told at the start of the next, which is soon enough.
            progress(finished.load(Ordering::Relaxed), total);
            let (repo, blobs, finished) = (self.clone(), source.blobs.clone(), finished.clone());
            let (sent, bytes, unreadable) = (sent.clone(), bytes.clone(), unreadable.clone());
            async move {
                let name = repo.object(&sha256);
                let from = sha256.clone();
                // Never back up what is damaged here as if it were fine.
                match blocking(move || blobs.get(&from).ok_or(blobs.exists(&from))).await {
                    Ok(data) => {
                        let size = data.len() as u64;
                        repo.put(&name, |k| &k.objects, data, true).await?;
                        bytes.fetch_add(size, Ordering::Relaxed);
                        sent.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(damaged) => {
                        unreadable.lock().unwrap_or_else(PoisonError::into_inner).insert((sha256, damaged));
                    }
                }
                finished.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        };
        each(missing, job).await?;
        progress(total, total);

        let unreadable = std::mem::take(&mut *unreadable.lock().unwrap_or_else(PoisonError::into_inner));
        let left_out: HashSet<&str> = unreadable.iter().map(|(name, _)| name.as_str()).collect();
        let about = source.about.clone();
        let snapshot = format!("{SNAPSHOTS}/{}-{}", self.device_tag(&about.device), about.created);
        let manifest = Manifest {
            v: VERSION,
            account: about.account,
            device: about.device,
            device_name: about.device_name,
            created: about.created,
            secrets: about.secrets,
            db_key: source.db_key.to_hex().to_string(),
            db: pieces,
            blobs: source.names.iter().filter(|n| !left_out.contains(n.as_str())).cloned().collect(),
        };
        let manifest = serde_json::to_vec(&manifest).expect("plain JSON");
        self.put(&snapshot, |k| &k.snapshots, manifest, true).await?;
        Ok(Report {
            snapshot,
            sent: sent.load(Ordering::Relaxed),
            reused,
            bytes: bytes.load(Ordering::Relaxed),
            // Those that are gone were collected here meanwhile.
            damaged: unreadable.iter().filter(|(_, damaged)| *damaged).count(),
        })
    }

    /// Newest first.
    pub async fn snapshots(&self) -> Result<Vec<Snapshot>> {
        let parse = |e: super::Entry| {
            let (device, created) = e.name.split_once('-')?;
            let created = created.parse().ok()?;
            Some(Snapshot { device: device.to_owned(), created, name: format!("{SNAPSHOTS}/{}", e.name) })
        };
        let mut out: Vec<Snapshot> = self.place.list(SNAPSHOTS).await?.into_iter().filter_map(parse).collect();
        out.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name)));
        Ok(out)
    }

    pub async fn manifest(&self, snapshot: &str) -> Result<Manifest> {
        #[derive(Deserialize)]
        struct Any {
            v: u32,
        }
        let damaged = || Error::Damaged(snapshot.to_owned());
        let sealed = self.place.get(snapshot).await?.ok_or_else(damaged)?;
        let plain = self.open(snapshot, |k| &k.snapshots, sealed).await?;
        let any: Any = serde_json::from_slice(&plain).map_err(|_| damaged())?;
        if any.v != VERSION {
            return Err(Error::Version);
        }
        serde_json::from_slice(&plain).map_err(|_| damaged())
    }

    /// The objects of a backup that are missing or damaged: all of them are
    /// looked for; the database and `sample` of the blobs are read.
    pub async fn check(&self, snapshot: &str, sample: usize) -> Result<Vec<String>> {
        let m = self.manifest(snapshot).await?;
        let there = self.names().await?;
        let mut blobs: Vec<String> = m.blobs.iter().map(|sha256| self.object(sha256)).collect();
        let missing: Vec<String> = m.db.iter().chain(&blobs).filter(|n| !there.contains(*n)).cloned().collect();
        let mut read = m.db;
        for _ in 0..sample.min(blobs.len()) {
            let any = u64::from_ne_bytes(seal::random()) % blobs.len() as u64;
            read.push(blobs.swap_remove(any as usize));
        }
        read.retain(|name| there.contains(name));
        let bad = Arc::new(Mutex::new(missing));
        each(read, |name| {
            let (repo, bad) = (self.clone(), bad.clone());
            async move {
                match repo.content(&name).await {
                    Err(Error::Damaged(name)) => bad.lock().unwrap_or_else(PoisonError::into_inner).push(name),
                    other => drop(other?),
                }
                Ok(())
            }
        })
        .await?;
        Ok(std::mem::take(&mut *bad.lock().unwrap_or_else(PoisonError::into_inner)))
    }

    /// Brings a backup back: the database to `db`, under the manifest's key,
    /// and what it refers to into `blobs`. Returns how many blobs could not be
    /// had. The mail that is there is worth having without them.
    pub async fn restore(
        &self,
        m: &Manifest,
        db: &Path,
        blobs: &BlobStore,
        progress: impl Fn(usize, usize),
    ) -> Result<usize> {
        let total = m.db.len() + m.blobs.len();
        let mut f = tokio::fs::File::create(db).await.map_err(io(db))?;
        for (i, name) in m.db.iter().enumerate() {
            let piece = self.content(name).await?;
            f.write_all(&piece).await.map_err(io(db))?;
            progress(i + 1, total);
        }
        f.sync_all().await.map_err(io(db))?;
        let (done, lost) = (Arc::new(AtomicUsize::new(m.db.len())), Arc::new(AtomicUsize::new(0)));
        each(m.blobs.iter().cloned(), |sha256| {
            progress(done.load(Ordering::Relaxed), total);
            let (repo, blobs, done, lost) = (self.clone(), blobs.clone(), done.clone(), lost.clone());
            async move {
                match repo.content(&repo.object(&sha256)).await {
                    Ok(data) => drop(blocking(move || blobs.put(&data)).await?),
                    Err(Error::Damaged(name)) => {
                        tracing::warn!("lost from the backup: {name}");
                        lost.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => return Err(e),
                }
                done.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
        })
        .await?;
        progress(total, total);
        Ok(lost.load(Ordering::Relaxed))
    }

    /// Removes snapshots that are too many, and then the objects that no
    /// snapshot needs. Returns how many of those. `me` is this device.
    pub async fn prune(&self, keep: &Keep, now: i64, me: Option<&str>) -> Result<usize> {
        let (kept, dropped) = sort_out(self.snapshots().await?, keep);
        for s in &dropped {
            self.place.remove(&s.name).await?;
        }
        let me = me.map(|me| self.device_tag(me));
        let mut needed = HashSet::new();
        for s in &kept {
            match self.manifest(&s.name).await {
                Ok(m) => {
                    needed.extend(m.blobs.iter().map(|sha256| self.object(sha256)));
                    needed.extend(m.db);
                }
                // Ours, and beyond help: it needs nothing any more.
                Err(Error::Damaged(name)) if me.as_ref() == Some(&s.device) => {
                    tracing::warn!("a backup is damaged: {name}");
                }
                // Another device's might be fine for that one. Objects it
                // needs are not known, so all of them stay.
                Err(Error::Damaged(name)) => {
                    tracing::warn!("nothing is swept, as this is not to be read: {name}");
                    return Ok(0);
                }
                Err(Error::Version) => return Ok(0),
                Err(e) => return Err(e),
            }
        }
        let oldest = now - keep.grace.as_millis() as i64;
        let mut removed = 0;
        for e in self.objects().await? {
            let name = format!("{OBJECTS}/{}", e.name);
            if !needed.contains(&name) && e.modified.is_some_and(|t| t < oldest) {
                self.place.remove(&name).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Which snapshots stay and which go: of each device the newest of each of
/// the last days, weeks and months that have any. `all` is newest first.
pub(super) fn sort_out(all: Vec<Snapshot>, keep: &Keep) -> (Vec<Snapshot>, Vec<Snapshot>) {
    #[derive(Default)]
    struct Seen {
        days: HashSet<jiff::civil::Date>,
        weeks: HashSet<(i16, i8)>,
        months: HashSet<(i16, i8)>,
    }
    fn first<T: std::hash::Hash + Eq>(seen: &mut HashSet<T>, this: T, limit: usize) -> bool {
        seen.len() < limit && seen.insert(this)
    }
    let mut devices: HashMap<String, Seen> = HashMap::new();
    all.into_iter().partition(|s| {
        let seen = devices.entry(s.device.clone()).or_default();
        let date = date_utc(s.created);
        let week = date.iso_week_date();
        let day = first(&mut seen.days, date, keep.days);
        let week = first(&mut seen.weeks, (week.year(), week.week()), keep.weeks);
        let month = first(&mut seen.months, (date.year(), date.month()), keep.months);
        day || week || month
    })
}
