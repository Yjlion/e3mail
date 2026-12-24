// SPDX-License-Identifier: MPL-2.0
//! An account's encrypted backups (ADR 0020): where they go, one a day while
//! e3mail runs, and restoring one as a new device of the account. Each device
//! that backs up is set up on its own, into the same repository.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::disk::Disk;
use super::events::{Event, Events};
use super::{Account, Secret, Staged, Vault, at_rest};
use crate::backup::{About, Error, Manifest, Place, Report, Repository, Result, Source, blocking};
use crate::crypto::seal::{KdfParams, Key};
use crate::mail::mailbox::Query;
use crate::mail::{self, Mailbox, compose};
use crate::store::{BlobStore, Config, Database, config, snapshot};
use crate::util::now_ms;

/// Looked at first when the app has had time to settle, then every hour.
const FIRST_LOOK: Duration = Duration::from_secs(3 * 60);
const LOOK: Duration = Duration::from_secs(3600);
/// A little less than a day, so that it does not come later every day.
const DUE: i64 = 23 * 3600 * 1000;

/// A repository that was opened with its passphrase, for
/// `Account::set_up_backups`, or to restore from.
pub struct Opened {
    place: Place,
    /// As it is by now: a provider may have replaced it.
    secret: Arc<Mutex<String>>,
    repository: Repository,
}

impl Opened {
    pub fn repository(&self) -> &Repository {
        &self.repository
    }
}

fn open_place(place: &Place, secret: &str) -> Result<(crate::backup::Destination, Arc<Mutex<String>>)> {
    let current = Arc::new(Mutex::new(secret.to_owned()));
    let rotated = current.clone();
    let destination = place.open(secret, move |new| {
        new.clone_into(&mut rotated.lock().unwrap_or_else(PoisonError::into_inner));
    })?;
    Ok((destination, current))
}

/// Opens the backups at a place, or begins them if there are none.
pub async fn open_or_create(place: Place, secret: &str, passphrase: &str, kdf: KdfParams) -> Result<Opened> {
    let (destination, secret) = open_place(&place, secret)?;
    let repository = Repository::open_or_create(destination, passphrase, kdf).await?;
    Ok(Opened { place, secret, repository })
}

/// Opens the backups at a place.
pub async fn open(place: Place, secret: &str, passphrase: &str) -> Result<Opened> {
    let (destination, secret) = open_place(&place, secret)?;
    let repository = Repository::unlock(destination, passphrase).await?;
    Ok(Opened { place, secret, repository })
}

/// How the last backup went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Last {
    /// When one last succeeded, in milliseconds since the epoch.
    pub at: Option<i64>,
    /// Why the one after that did not.
    pub problem: Option<String>,
}

impl Account {
    /// Where this device backs the account up to. None if it does not.
    pub fn backup_place(&self) -> mail::Result<Option<Place>> {
        place_of(&self.mailbox)
    }

    /// From now on it is backed up there every day.
    pub fn set_up_backups(&mut self, o: &Opened) -> mail::Result<()> {
        let secret = o.secret.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let place = serde_json::to_string(&o.place).map_err(crate::store::Error::from)?;
        let vault = self.vault().clone();
        self.mailbox.write(|w| {
            let c = w.config();
            c.set(config::BACKUP_DEST, &place)?;
            c.set(config::BACKUP_LAST, "")?;
            c.set(config::BACKUP_LAST_ERROR, "")?;
            vault.write(w, Secret::BackupDestination, &secret)?;
            vault.write(w, Secret::BackupKey, &o.repository.master().to_hex())?;
            Ok(())
        })?;
        self.events().send(Event::Backup);
        Ok(())
    }

    /// Stops backing up. What is there stays there.
    pub fn forget_backups(&mut self) -> mail::Result<()> {
        let vault = self.vault().clone();
        self.mailbox.write(|w| {
            for key in [config::BACKUP_DEST, config::BACKUP_LAST, config::BACKUP_LAST_ERROR] {
                w.run("DELETE FROM config WHERE key=?1", [key])?;
            }
            vault.write(w, Secret::BackupDestination, "")?;
            vault.write(w, Secret::BackupKey, "")?;
            Ok(())
        })?;
        self.events().send(Event::Backup);
        Ok(())
    }

    pub fn last_backup(&self) -> mail::Result<Last> {
        let c = self.mailbox.config();
        let problem = Some(c.get(config::BACKUP_LAST_ERROR)?).filter(|p| !p.is_empty());
        Ok(Last { at: c.get(config::BACKUP_LAST)?.parse().ok(), problem })
    }

    pub fn is_backing_up(&self) -> bool {
        self.backup.running.try_lock().is_err()
    }

    /// Backs up now. The future needs no access to the account. `progress`
    /// gets how many parts of how many are done.
    pub fn back_up<P: Fn(usize, usize) + Send + Sync>(
        &self,
        progress: P,
    ) -> Result<impl Future<Output = Result<Report>> + Send + use<P>> {
        let job = self.backup_job()?;
        Ok(async move {
            let _running = job.running.clone().try_lock_owned().map_err(|_| Error::Busy)?;
            let out = job.run(progress).await;
            job.disk.close().await;
            out
        })
    }

    /// The backups of this account, also those of its other devices.
    pub fn backups(&self) -> Result<Repository> {
        repository(&self.mailbox, self.vault())
    }

    fn backup_job(&self) -> mail::Result<Job> {
        Ok(Job {
            disk: Disk::new(Mailbox::open(self.dir(), self.key())?),
            dir: self.dir().to_path_buf(),
            key: self.key().clone(),
            vault: self.vault().clone(),
            events: self.events().clone(),
            running: self.backup.running.clone(),
        })
    }

    pub(super) fn start_backups(&mut self) -> mail::Result<()> {
        if self.backup.daily.is_none() {
            self.backup.daily = Some(Daily::start(self.runtime(), self.backup_job()?, FIRST_LOOK));
        }
        Ok(())
    }

    pub(super) async fn stop_backups(&mut self) {
        if let Some(daily) = self.backup.daily.take() {
            daily.stop().await;
        }
    }
}

fn place_of(m: &Mailbox) -> mail::Result<Option<Place>> {
    let stored = m.config().get(config::BACKUP_DEST)?;
    Ok(if stored.is_empty() { None } else { Some(serde_json::from_str(&stored).map_err(crate::store::Error::from)?) })
}

fn repository(m: &Mailbox, vault: &Vault) -> Result<Repository> {
    let place = place_of(m)?.ok_or(Error::NotSetUp)?;
    let master = Key::from_hex(&vault.read(&m.db, Secret::BackupKey)?).ok_or(Error::NotSetUp)?;
    let secret = vault.read(&m.db, Secret::BackupDestination)?;
    let vault = vault.clone();
    // Stored at once: the old one no longer works.
    let destination = place.open(&secret, move |new| {
        if let Err(e) = vault.write_now(Secret::BackupDestination, new) {
            tracing::error!("the new sign-in token for backups is not stored: {e}");
        }
    })?;
    Ok(Repository::new(destination, master))
}

/// An account's backups while it is open.
#[derive(Default)]
pub(super) struct Backups {
    /// Held by the one that runs.
    running: Arc<tokio::sync::Mutex<()>>,
    daily: Option<Daily>,
}

/// What making a backup needs.
struct Job {
    disk: Disk,
    dir: PathBuf,
    key: Key,
    vault: Vault,
    events: Events,
    running: Arc<tokio::sync::Mutex<()>>,
}

impl Job {
    /// Once `running` is held. Remembers how it went.
    async fn run(&self, progress: impl Fn(usize, usize) + Send + Sync) -> Result<Report> {
        self.events.send(Event::Backup);
        let out = self.make(progress).await;
        let problem = match &out {
            Ok(_) => String::new(),
            Err(e) => {
                tracing::warn!("a backup failed: {e}");
                e.to_string()
            }
        };
        let noted = self.disk.run(move |m| {
            let c = m.config();
            // Forgotten meanwhile, perhaps.
            if c.is_set(config::BACKUP_DEST)? {
                if problem.is_empty() {
                    c.set(config::BACKUP_LAST, &now_ms().to_string())?;
                }
                c.set(config::BACKUP_LAST_ERROR, &problem)?;
            }
            Ok(())
        });
        noted.await?;
        self.events.send(Event::Backup);
        out
    }

    async fn make(&self, progress: impl Fn(usize, usize) + Send + Sync) -> Result<Report> {
        // Beside the account, which is on a disk that has room for it.
        let tmp = tempfile::Builder::new().prefix(".backup-").tempdir_in(&self.dir);
        let tmp = tmp.map_err(|source| Error::Io { path: self.dir.clone(), source })?;
        let (copy, key, vault) = (tmp.path().join("copy.db"), self.key.clone(), self.vault.clone());
        let prepare = move |m: &mut Mailbox| {
            // Inside a mail::Result, as the disk's jobs have it.
            Ok(repository(m, &vault).and_then(|repo| Ok((repo, source(m, &key, &vault, copy)?))))
        };
        let (repo, source) = self.disk.run(prepare).await??;
        let report = repo.run(&source, progress).await;
        blocking(move || drop(tmp)).await;
        report
    }

    async fn is_due(&self) -> bool {
        let due = |m: &mut Mailbox| {
            let last = m.config().get(config::BACKUP_LAST)?.parse::<i64>().ok();
            // In the future: the clock was wrong.
            Ok(place_of(m)?.is_some() && last.is_none_or(|t| !(0..DUE).contains(&(now_ms() - t))))
        };
        self.disk.run(due).await.unwrap_or(false)
    }
}

/// A copy of the mailbox at `copy`, and what is in it.
fn source(m: &Mailbox, key: &Key, vault: &Vault, copy: PathBuf) -> mail::Result<Source> {
    let db_key = Key::random();
    snapshot(&m.db, key, &copy, &db_key)?;
    let names = BlobStore::referenced(&*Database::open(&copy, &db_key)?)?;
    let about = About {
        account: m.config().get(config::ADDR)?,
        device: m.ops.device_id().to_owned(),
        device_name: m.config().get(config::DEVICE_NAME)?,
        created: now_ms(),
        secrets: vault.shared(&m.db)?,
    };
    Ok(Source { db: copy, db_key, blobs: m.blobs.clone(), names, about })
}

/// The task that backs up once a day.
struct Daily {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Daily {
    fn start(rt: &Handle, job: Job, first: Duration) -> Self {
        let (stop, mut stopped) = watch::channel(false);
        let task = rt.spawn(async move {
            let every_day = async {
                sleep(first).await;
                loop {
                    let _running = job.running.lock().await;
                    if job.is_due().await {
                        // What went wrong is noted, and tried again in an hour.
                        let _ = job.run(|_, _| ()).await;
                    }
                    drop(_running);
                    sleep(LOOK).await;
                }
            };
            tokio::select! {
                () = every_day => {}
                () = async { while stopped.changed().await.is_ok() && !*stopped.borrow() {} } => {}
            }
            job.disk.close().await;
        });
        Self { stop, task }
    }

    async fn stop(self) {
        self.stop.send_replace(true);
        if let Err(e) = self.task.await {
            tracing::error!("the backups' task did not end well: {e}");
        }
    }
}

/// An account from a backup, for `Engine::take_in`.
pub struct Restored {
    pub staged: Staged,
    pub account: String,
    /// The one it came from.
    pub snapshot: String,
    /// How many messages or attachments the backup had lost.
    pub lost: usize,
}

/// Brings a backup into a directory under `root`, which is the engine's, as a
/// device called `name`: the snapshot given, or the newest. `progress` gets
/// how many parts of how many are done.
pub async fn restore(
    root: &Path,
    repository: &Repository,
    snapshot: Option<&str>,
    name: &str,
    progress: impl Fn(usize, usize) + Send + Sync,
) -> Result<Restored> {
    let (snapshot, manifest) = match snapshot {
        Some(name) => (name.to_owned(), repository.manifest(name).await?),
        None => newest(repository).await?,
    };
    let staged = Staged::new(root, ".restore-").map_err(|source| Error::Io { path: root.to_path_buf(), source })?;
    let dir = staged.dir().to_path_buf();
    let stage = move || -> Result<_> {
        let key =
            at_rest::stage(&dir).map_err(|e| Error::Io { path: dir.clone(), source: std::io::Error::other(e) })?;
        Ok((BlobStore::open(&dir.join("blobs"), &key)?, key))
    };
    let (blobs, key) = blocking(stage).await?;
    let db = staged.dir().join("mail.db");
    let lost = repository.restore(&manifest, &db, &blobs, progress).await?;
    let (its_key, name) = (Key::from_hex(&manifest.db_key), name.trim().to_owned());
    let its_key = its_key.ok_or_else(|| Error::Damaged("the database's key".into()))?;
    let settle = move || -> mail::Result<()> {
        let mut db = Database::open(&db, &its_key)?;
        db.rekey(&key)?;
        // A device of its own, with a new id, made when it is first opened.
        // The others do not know it. It can be paired again.
        db.run("DELETE FROM devices", [])?;
        Config::new(&db).set(config::DEVICE_NAME, &name)?;
        // It may have been sent since. The person can tell, and send it again.
        compose::let_go(&db, mail::MessageState::Failed)
    };
    blocking(settle).await?;
    Ok(Restored { staged: staged.with_secrets(&manifest.secrets), account: manifest.account, snapshot, lost })
}

/// The newest that can be read.
async fn newest(repository: &Repository) -> Result<(String, Manifest)> {
    let mut first = Error::Nothing;
    for s in repository.snapshots().await? {
        match repository.manifest(&s.name).await {
            Err(e @ Error::Damaged(_)) if matches!(first, Error::Nothing) => first = e,
            Err(Error::Damaged(_)) => {}
            other => return Ok((s.name, other?)),
        }
    }
    Err(first)
}

#[cfg(test)]
mod tests {
    use e3_testsupport::{FakeCloud, FakeMailServer, FakeOAuthServer};
    use tempfile::TempDir;

    use super::super::tests::{dir, engine, number, settings, until};
    use super::super::{Engine, Incoming, Secrets};
    use super::*;
    use crate::mail::tests::{ALICE, BOB, draft};
    use crate::mail::{MessageState, search};
    use crate::sync::devices;

    fn light() -> KdfParams {
        KdfParams { memory_kib: 64, iterations: 1, ..KdfParams::fresh() }
    }

    struct Setup {
        srv: FakeMailServer,
        dir: TempDir,
        a: Engine,
    }

    impl Setup {
        /// Alice's account, with a note to herself.
        async fn new() -> Self {
            let srv = FakeMailServer::start().await;
            srv.add_user(ALICE, "pw");
            let dir = dir();
            let mut a = engine(&dir.path().join("A"), Secrets::none());
            let account = a.create().unwrap();
            account.configure(&settings(ALICE, Incoming::Imap, srv.imap_port, srv.smtp_port)).unwrap();
            account.mailbox.config().set(config::DEVICE_NAME, "Laptop").unwrap();
            let mut t = Self { srv, dir, a };
            t.write(ALICE, "a note");
            t.pass().await;
            t
        }

        fn account(&mut self) -> &mut Account {
            &mut self.a.accounts_mut()[0]
        }

        fn write(&mut self, to: &str, subject: &str) {
            let d = draft(to, subject, &format!("text of {subject}"));
            self.account().mailbox.write(|w| compose::queue(w, &d)).unwrap();
        }

        async fn pass(&mut self) {
            self.account().pass().unwrap().once().await.unwrap();
        }

        fn place(&self) -> Place {
            Place::Folder(crate::backup::Folder { path: self.dir.path().join("backups") })
        }

        async fn set_up(&mut self) {
            let o = open_or_create(self.place(), "", "pass", light()).await.unwrap();
            self.account().set_up_backups(&o).unwrap();
        }

        async fn back_up(&mut self) -> Result<Report> {
            self.account().back_up(|_, _| ())?.await
        }
    }

    fn state(a: &Account, subject: &str) -> MessageState {
        let id: i64 = a.mailbox.db.one("SELECT id FROM messages WHERE subject=?1", [subject]).unwrap().unwrap();
        search::detail(&a.mailbox.db, id).unwrap().unwrap().state
    }

    #[tokio::test]
    async fn a_backup_becomes_a_new_device() {
        let mut t = Setup::new().await;
        t.account().mailbox.write(|w| devices::remember(w, "another", "Phone", None)).unwrap();
        t.write(BOB, "not sent yet");
        t.set_up().await;
        t.back_up().await.unwrap();
        t.pass().await;
        let sent = t.srv.envelopes().len();

        let mut b = engine(&t.dir.path().join("B"), Secrets::none());
        let o = open(t.place(), "", "pass").await.unwrap();
        let steps = Mutex::new((0, 0));
        let r = restore(b.root(), o.repository(), None, " New ", |done, total| *steps.lock().unwrap() = (done, total));
        let r = r.await.unwrap();
        assert_eq!((r.account.as_str(), r.lost), (ALICE, 0));
        let (done, total) = steps.into_inner().unwrap();
        assert!(done == total && total > 1);
        let b = b.take_in(r.staged).unwrap();
        let a = t.account();
        assert!(b.settings().unwrap() == a.settings().unwrap(), "it can connect at once");
        assert_ne!(b.mailbox.ops.device_id(), a.mailbox.ops.device_id());
        assert!(b.key() != a.key());
        assert_eq!(b.mailbox.config().get(config::DEVICE_NAME).unwrap(), "New");
        assert_eq!(devices::list(&b.mailbox.db).unwrap(), []);
        assert_eq!(b.backup_place().unwrap(), None, "that is for the person to say");
        let id = b.mailbox.db.one("SELECT id FROM messages WHERE subject='a note'", []).unwrap().unwrap();
        let note = search::detail(&b.mailbox.db, id).unwrap().unwrap();
        assert_eq!(note.body_text.trim(), "text of a note");

        // It goes on by itself, but does not send again what the first one
        // has sent since.
        b.pass().unwrap().once().await.unwrap();
        assert_eq!(t.srv.envelopes().len(), sent);
        assert_eq!(state(b, "not sent yet"), MessageState::Failed);
        assert_eq!(state(t.account(), "not sent yet"), MessageState::Sent);
        // Nothing is left of the copying.
        let left = |e: &Path| {
            std::fs::read_dir(e)
                .unwrap()
                .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with('.'))
                .count()
        };
        assert_eq!(left(&t.dir.path().join("B/accounts-2")) + left(t.account().dir()), 0);
    }

    #[tokio::test]
    async fn how_it_went_is_remembered() {
        let mut t = Setup::new().await;
        assert!(matches!(t.back_up().await, Err(Error::NotSetUp)));
        assert_eq!(t.account().last_backup().unwrap(), Last::default());
        t.set_up().await;
        std::fs::rename(t.dir.path().join("backups"), t.dir.path().join("away")).unwrap();
        assert!(matches!(t.back_up().await, Err(Error::Io { .. })));
        let last = t.account().last_backup().unwrap();
        assert!(last.at.is_none() && last.problem.is_some());
        std::fs::rename(t.dir.path().join("away"), t.dir.path().join("backups")).unwrap();
        let first = t.account().back_up(|_, _| ()).unwrap();
        let second = t.account().back_up(|_, _| ()).unwrap();
        let (first, second) = tokio::join!(first, second);
        assert!(first.is_ok() && matches!(second, Err(Error::Busy)));
        let last = t.account().last_backup().unwrap();
        assert!(last.at.is_some_and(|at| (0..60_000).contains(&(now_ms() - at))) && last.problem.is_none());
        assert_eq!(t.account().backups().unwrap().snapshots().await.unwrap().len(), 1);
        t.account().forget_backups().unwrap();
        assert!(matches!(t.back_up().await, Err(Error::NotSetUp)));
        assert_eq!(t.account().last_backup().unwrap(), Last::default());
        assert!(t.dir.path().join("backups/key").exists());
    }

    #[tokio::test]
    async fn once_a_day() {
        let mut t = Setup::new().await;
        let job = t.account().backup_job().unwrap();
        assert!(!job.is_due().await, "not set up");
        t.set_up().await;
        assert!(job.is_due().await, "never made");
        let hour = 3600 * 1000;
        for (ago, due) in [(0, false), (22 * hour, false), (24 * hour, true), (-hour, true)] {
            t.account().mailbox.config().set(config::BACKUP_LAST, &(now_ms() - ago).to_string()).unwrap();
            assert_eq!(job.is_due().await, due, "{ago}");
        }
        let mut events = t.a.subscribe();
        let daily = Daily::start(&Handle::current(), job, Duration::ZERO);
        let account = &t.a.accounts()[0];
        until("it is made", || account.last_backup().unwrap().at.is_some_and(|at| at <= now_ms())).await;
        until("it is over", || !account.is_backing_up()).await;
        daily.stop().await;
        assert!(matches!(events.recv().await, Ok((_, Event::Backup))));
    }

    /// The refresh token that a provider hands out in place of the last is the
    /// only one that works.
    #[tokio::test]
    async fn a_new_token_is_stored() {
        let mut t = Setup::new().await;
        let (provider, cloud) = (FakeOAuthServer::start().await, Arc::new(FakeCloud::start().await));
        let c = cloud.clone();
        provider.on_issued(move |_, access| c.allow(access));
        provider.add_refresh_token("first", ALICE);
        provider.set_rotate(true);
        let place = serde_json::json!({"type": "onedrive", "api": format!("{}/v1.0", cloud.base()),
            "clientId": "test-client", "tokenUrl": provider.token_url()});
        let place: Place = serde_json::from_value(place).unwrap();
        let o = open_or_create(place.clone(), "first", "pass", light()).await.unwrap();
        t.account().set_up_backups(&o).unwrap();
        assert_eq!(t.account().backup_place().unwrap(), Some(place));
        t.back_up().await.unwrap();
        t.back_up().await.unwrap();
        assert_eq!(provider.refreshes(), 3);
        let a = t.account();
        let shown = a.mailbox.config().get(config::BACKUP_DEST).unwrap();
        assert!(!shown.contains("refresh") && !shown.contains("first"));
        assert_eq!(number(a, "SELECT count(*) FROM config WHERE key='backup_dest_secret' AND value='first'"), 0);
    }

    #[tokio::test]
    async fn what_a_crash_left_is_swept() {
        let mut t = Setup::new().await;
        let in_account = t.account().dir().to_path_buf();
        let root = t.a.root().to_path_buf();
        let old = std::time::SystemTime::now() - Duration::from_secs(48 * 3600);
        let make = |dir: &Path, name: &str, old: Option<std::time::SystemTime>| {
            let path = dir.join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::write(path.join("copy.db"), "x").unwrap();
            if let Some(old) = old {
                let mut open = std::fs::OpenOptions::new();
                open.read(true);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    // FILE_WRITE_ATTRIBUTES, and FILE_FLAG_BACKUP_SEMANTICS,
                    // without which a directory does not open.
                    open.access_mode(0x100).custom_flags(0x0200_0000);
                }
                open.open(&path).unwrap().set_modified(old).unwrap();
            }
            path
        };
        let gone = [make(&in_account, ".backup-x", Some(old)), make(&root, ".restore-x", Some(old))];
        let kept = [make(&in_account, ".pairing-x", None), make(&root, "other", Some(old))];
        drop(t.a);
        let a = engine(&t.dir.path().join("A"), Secrets::none());
        assert_eq!(a.accounts().len(), 1);
        assert!(gone.iter().all(|p| !p.exists()) && kept.iter().all(|p| p.exists()));
    }
}
