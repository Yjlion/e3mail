// SPDX-License-Identifier: MPL-2.0
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use e3_testsupport::{FakeCloud, FakeOAuthServer};
use tempfile::TempDir;

use super::repository::sort_out;
use super::s3::Signer;
use super::*;
use crate::crypto::seal::{KdfParams, Key, sha256_hex};
use crate::store::BlobStore;
use crate::util::now_ms;

/// Light enough for tests.
pub fn light() -> KdfParams {
    KdfParams { memory_kib: 64, iterations: 1, ..KdfParams::fresh() }
}

fn place(json: serde_json::Value) -> Place {
    serde_json::from_value(json).unwrap()
}

fn folder(path: &Path) -> Destination {
    Destination::Folder(path.to_path_buf())
}

/// What every place has to do.
async fn exercise(d: &Destination) {
    d.prepare().await.unwrap();
    d.prepare().await.unwrap();
    assert_eq!(d.get("key").await.unwrap(), None);
    assert_eq!(d.list("objects").await.unwrap(), []);
    let big: Bytes = (0..11 << 20).map(|i: u32| (i >> 7) as u8).collect::<Vec<_>>().into();
    for (name, data) in [("key", b"k".as_slice().into()), ("objects/a", "one".into()), ("objects/b", big.clone())] {
        d.put(name, data).await.unwrap();
    }
    for name in ["objects/c", "objects/d", "snapshots/s"] {
        d.put(name, name.into()).await.unwrap();
    }
    d.put("objects/a", "three".into()).await.unwrap();
    assert_eq!(d.get("objects/a").await.unwrap().unwrap(), "three");
    assert_eq!(d.get("objects/b").await.unwrap().unwrap(), big);
    assert_eq!(d.get("objects/not-there").await.unwrap(), None);
    let mut all = d.list("objects").await.unwrap();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    let names: Vec<(&str, u64)> = all.iter().map(|e| (e.name.as_str(), e.size)).collect();
    assert_eq!(names, [("a", 5), ("b", 11 << 20), ("c", 9), ("d", 9)]);
    assert!(all.iter().all(|e| e.modified.is_some_and(|t| t > 1_700_000_000_000)));
    d.remove("objects/a").await.unwrap();
    d.remove("objects/a").await.unwrap();
    assert_eq!(d.get("objects/a").await.unwrap(), None);
    assert_eq!(d.list("objects").await.unwrap().len(), 3);
    assert_eq!(d.get("key").await.unwrap().unwrap(), "k");
}

#[tokio::test]
async fn a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("new/place");
    assert!(folder(&at).get("key").await.unwrap().is_none());
    exercise(&place(serde_json::json!({"type": "folder", "path": at})).open("", |_| ()).unwrap()).await;
    // A disk that is not plugged in is not an empty one.
    assert!(matches!(folder(&dir.path().join("gone")).list("objects").await, Err(Error::Io { .. })));
}

#[tokio::test]
async fn webdav() {
    let cloud = FakeCloud::start().await;
    // Asked again when it is busy.
    cloud.set_busy(2);
    let at = format!("{}/dav/e3", cloud.base());
    let p = place(serde_json::json!({"type": "webdav", "url": at, "user": "me"}));
    exercise(&p.open("pw", |_| ()).unwrap()).await;
    assert!(cloud.files().contains(&"/dav/e3/objects/b".to_owned()));
    assert!(matches!(p.open("wrong", |_| ()).unwrap().get("key").await, Err(Error::SignIn(_))));
    let nowhere = place(serde_json::json!({"type": "webdav", "url": "http://127.0.0.1:1/", "user": ""}));
    assert!(matches!(nowhere.open("", |_| ()).unwrap().get("key").await, Err(Error::Lost(_))));
    for bad in ["", "ftp://x.test/", "x.test"] {
        let p = place(serde_json::json!({"type": "webdav", "url": bad, "user": ""}));
        assert!(matches!(p.open("", |_| ()), Err(Error::Address)), "{bad}");
    }
}

/// A server cannot pass on what it is given to another one.
#[tokio::test]
async fn a_redirect_elsewhere_is_not_followed() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (first, second) =
        tokio::join!(tokio::net::TcpListener::bind("127.0.0.1:0"), tokio::net::TcpListener::bind("127.0.0.1:0"));
    let (first, second) = (first.unwrap(), second.unwrap());
    let (url, to) = (first.local_addr().unwrap(), second.local_addr().unwrap());
    let p = place(serde_json::json!({"type": "webdav", "url": format!("http://{url}/"), "user": "me"}));
    let answer = async {
        let (mut socket, _) = first.accept().await.unwrap();
        let mut request = [0; 4096];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        let head = format!("HTTP/1.1 307 X\r\nLocation: http://{to}/\r\nContent-Length: 0\r\n\r\n");
        socket.write_all(head.as_bytes()).await.unwrap();
    };
    let d = p.open("pw", |_| ()).unwrap();
    let (r, ()) = tokio::join!(tokio::time::timeout(Duration::from_secs(5), d.put("key", "k".into())), answer);
    assert!(matches!(r, Ok(Err(Error::Refused { answer, .. })) if answer == "307"));
    assert!(tokio::time::timeout(Duration::from_millis(50), second.accept()).await.is_err());
}

#[tokio::test]
async fn s3() {
    let cloud = FakeCloud::start().await;
    let s3 = serde_json::json!({"type": "s3", "endpoint": format!("{}/s3", cloud.base()), "bucket": "b1",
        "prefix": "/my mail/", "accessKey": "me"});
    exercise(&place(s3.clone()).open("secret", |_| ()).unwrap()).await;
    assert!(cloud.files().contains(&"/s3/b1/my mail/objects/b".to_owned()));
    let mut other = s3;
    other["accessKey"] = "you".into();
    assert!(matches!(place(other).open("secret", |_| ()).unwrap().get("key").await, Err(Error::SignIn(_))));
}

/// Drive and OneDrive, with an access token that runs out and a refresh token
/// that is replaced.
#[tokio::test]
async fn clouds() {
    for kind in ["gdrive", "onedrive"] {
        let (provider, cloud) = (FakeOAuthServer::start().await, Arc::new(FakeCloud::start().await));
        let c = cloud.clone();
        provider.on_issued(move |_, access| c.allow(access));
        provider.add_refresh_token("first", "me@x.test");
        provider.set_rotate(true);
        let api = if kind == "gdrive" { cloud.base() } else { format!("{}/v1.0", cloud.base()) };
        let p = place(serde_json::json!({"type": kind, "folder": "it's mine", "api": api,
            "clientId": "test-client", "tokenUrl": provider.token_url()}));
        let newest = Arc::new(Mutex::new("first".to_owned()));
        let n = newest.clone();
        let d = p.open("first", move |new| new.clone_into(&mut n.lock().unwrap())).unwrap();
        exercise(&d).await;
        cloud.expire_tokens();
        assert_eq!(d.get("key").await.unwrap().unwrap(), "k", "{kind}");
        assert_eq!(provider.refreshes(), 2);
        assert_eq!(cloud.upload_sessions(), u32::from(kind == "onedrive"));
        assert_eq!(cloud.drive_files(), if kind == "gdrive" { 8 } else { 0 });
        let last = newest.lock().unwrap().clone();
        assert_ne!(last, "first");
        let gone = p.open("first", |_| ()).unwrap();
        assert!(matches!(gone.get("key").await, Err(Error::SignIn(_))), "the old one has been replaced");
        assert_eq!(p.open(&last, |_| ()).unwrap().get("key").await.unwrap().unwrap(), "k");
    }
}

/// AWS's published tests: get-vanilla and get-vanilla-query-order-key-case.
#[test]
fn signature_version_4() {
    let signer = Signer {
        region: "us-east-1".into(),
        service: "service",
        access_key: "AKIDEXAMPLE".into(),
        secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
    };
    let headers = [("host", "example.amazonaws.com"), ("x-amz-date", "20150830T123600Z")];
    for (url, signature) in [
        ("https://example.amazonaws.com/", "5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"),
        (
            "https://example.amazonaws.com/?Param2=value2&Param1=value1",
            "b97d918cfa904a5beff61c982a1b6f458b799221646efd99d3219ec94cdf2500",
        ),
    ] {
        let auth = signer.authorization("GET", &url.parse().unwrap(), &headers, &sha256_hex(b""), "20150830T123600Z");
        let expected = format!(
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
             SignedHeaders=host;x-amz-date, Signature={signature}"
        );
        assert_eq!(auth, expected);
    }
}

/// An answer to PROPFIND as Nextcloud gives it.
#[test]
fn a_listing_from_nextcloud() {
    let xml = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:s="http://sabredav.org/ns">
 <d:response><d:href>/remote.php/dav/files/me/e3/objects/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat></d:response>
 <d:response><d:href>/remote.php/dav/files/me/e3/objects/ab%20cd</d:href>
  <d:propstat><d:prop><d:getcontentlength>42</d:getcontentlength>
  <d:getlastmodified>Fri, 16 Oct 2026 09:00:00 GMT</d:getlastmodified><d:resourcetype/></d:prop></d:propstat></d:response>
</d:multistatus>"#;
    let modified = "2026-10-16T09:00:00Z".parse::<jiff::Timestamp>().unwrap().as_millisecond();
    let expected = Entry { name: "ab cd".into(), size: 42, modified: Some(modified) };
    assert_eq!(webdav::parse_multistatus(xml), Some(vec![expected]));
}

/// Real servers, if E3MAIL_TEST_DESTINATIONS names a JSON file of
/// [{"config": …, "secret": …}]. `server/compose` has some, with
/// `--profile backup`.
#[tokio::test]
async fn real_servers() {
    #[derive(serde::Deserialize)]
    struct One {
        config: Place,
        secret: String,
    }
    let Some(file) = std::env::var_os("E3MAIL_TEST_DESTINATIONS") else { return };
    let all: Vec<One> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert!(!all.is_empty());
    for One { config, secret } in all {
        println!("{config:?}");
        exercise(&config.open(&secret, |_| ()).unwrap()).await;
    }
}

/// OpenSSH's own server, where there is one, run as this user. It takes keys
/// only: checking a password needs root.
#[cfg(unix)]
#[tokio::test]
async fn sftp() {
    use std::process::{Child, Command, Stdio};

    struct Server(Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let Some(sshd) = ["/usr/sbin/sshd", "/usr/bin/sshd"].into_iter().find(|p| Path::new(p).exists()) else {
        return println!("no sshd here");
    };
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    for (name, passphrase) in [("host", ""), ("me", "open sesame"), ("stranger", "")] {
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", passphrase, "-f", &at(name)])
            .stdout(Stdio::null())
            .status();
        assert!(made.unwrap().success());
    }
    std::fs::copy(at("me.pub"), at("allowed")).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let config = format!(
        "ListenAddress 127.0.0.1:{port}\nHostKey {}\nAuthorizedKeysFile {}\nPidFile none\nStrictModes no\n\
         UsePAM no\nSubsystem sftp internal-sftp\n",
        at("host"),
        at("allowed")
    );
    std::fs::write(at("config"), config).unwrap();
    let server = Command::new(sshd).args(["-D", "-e", "-f", &at("config")]).stderr(Stdio::null()).spawn();
    let _server = Server(server.unwrap());
    while tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let me = Command::new("id").arg("-un").output().unwrap().stdout;
    let mut p = SshFolder {
        host: "127.0.0.1".into(),
        port,
        user: String::from_utf8(me).unwrap().trim().into(),
        path: at("backups"),
        key_file: at("me"),
        host_key: String::new(),
    };
    let open = |p: &SshFolder, secret: &str| Place::Sftp(p.clone()).open(secret, |_| ()).unwrap();
    // Its key is shown first, and has to stay the same.
    let shown = match open(&p, "open sesame").get("key").await {
        Err(Error::HostKey { fingerprint, changed: false }) => fingerprint,
        other => panic!("{other:?}"),
    };
    let listed = Command::new("ssh-keygen").args(["-l", "-f", &at("host.pub")]).output().unwrap().stdout;
    assert!(String::from_utf8(listed).unwrap().contains(&shown));
    p.host_key = "SHA256:another".into();
    assert!(matches!(open(&p, "open sesame").get("key").await, Err(Error::HostKey { changed: true, .. })));
    p.host_key = shown;

    exercise(&open(&p, "open sesame")).await;
    let left: Vec<_> = std::fs::read_dir(dir.path().join("backups/objects")).unwrap().collect();
    assert_eq!(left.len(), 3, "nothing half written is left");
    assert!(matches!(open(&p, "wrong").get("key").await, Err(Error::SignIn(_))));
    p.key_file = at("stranger");
    assert!(matches!(open(&p, "").get("key").await, Err(Error::SignIn(_))));
}

// --------------------------------------------------------------- repository

struct Setup {
    dir: TempDir,
    source: Source,
    repo: Repository,
}

fn files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    out.sort();
    out
}

fn damage(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(path, bytes).unwrap();
}

impl Setup {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobStore::open(&dir.path().join("blobs"), &Key::random()).unwrap();
        let names = (0..20).map(|i| blobs.put(format!("message {i}").as_bytes()).unwrap()).collect();
        // More than one piece, which do not compress.
        let mut db = Vec::with_capacity(100 << 10);
        while db.len() < 100 << 10 {
            db.extend(seal::random::<4096>());
        }
        std::fs::write(dir.path().join("copy.db"), db).unwrap();
        let about = About {
            account: "alice@x.test".into(),
            device: "device-a".into(),
            device_name: "Laptop".into(),
            created: now_ms(),
            secrets: vec![("incoming".into(), "hunter2".into())],
        };
        let db = dir.path().join("copy.db");
        let source = Source { db, db_key: Key::random(), blobs, names, about };
        let repo = Repository::open_or_create(folder(&dir.path().join("repo")), "pass", light()).await.unwrap();
        Self { dir, source, repo }
    }

    fn objects(&self) -> std::path::PathBuf {
        self.dir.path().join("repo/objects")
    }

    fn change_db(&self) {
        damage(&self.source.db);
    }

    async fn run(&self) -> Result<Report> {
        self.repo.run(&self.source, |_, _| ()).await
    }

    async fn restore(&self, name: &str) -> Result<(Vec<u8>, BlobStore, usize)> {
        let to = tempfile::tempdir_in(self.dir.path()).unwrap().keep();
        let blobs = BlobStore::open(&to.join("blobs"), &Key::random()).unwrap();
        let m = self.repo.manifest(name).await?;
        let lost = self.repo.restore(&m, &to.join("mail.db"), &blobs, |_, _| ()).await?;
        Ok((std::fs::read(to.join("mail.db")).unwrap(), blobs, lost))
    }
}

#[tokio::test]
async fn what_goes_in_comes_out_and_only_changes_are_sent() {
    let mut t = Setup::new().await;
    let steps = Mutex::new(Vec::new());
    let first = t.repo.run(&t.source, |done, total| steps.lock().unwrap().push((done, total))).await.unwrap();
    assert_eq!((first.sent, first.reused, first.damaged), (22, 0, 0));
    let steps = steps.into_inner().unwrap();
    assert!(steps.is_sorted() && steps.last() == Some(&(22, 22)));
    let (db, blobs, lost) = t.restore(&first.snapshot).await.unwrap();
    assert!(db == std::fs::read(&t.source.db).unwrap());
    assert_eq!(lost, 0);
    assert_eq!(blobs.get(&t.source.names[7]).unwrap(), b"message 7");
    let m = t.repo.manifest(&first.snapshot).await.unwrap();
    assert_eq!((m.account.as_str(), m.device_name.as_str()), ("alice@x.test", "Laptop"));
    assert_eq!(m.secrets, t.source.about.secrets);
    assert_eq!(m.db_key, *t.source.db_key.to_hex());

    t.source.names.push(t.source.blobs.put(b"one more").unwrap());
    t.source.about.created += 1;
    let second = t.run().await.unwrap();
    assert_eq!((second.sent, second.reused), (1, 22));
    // One a day stays, and the newest.
    let left: Vec<String> = t.repo.snapshots().await.unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(left, [second.snapshot]);
}

#[tokio::test]
async fn the_place_learns_nothing() {
    let t = Setup::new().await;
    t.run().await.unwrap();
    for f in files(&t.objects()).into_iter().chain(files(&t.dir.path().join("repo/snapshots"))) {
        let name = f.file_name().unwrap().to_str().unwrap();
        assert!(!t.source.names.iter().any(|n| n == name) && !name.contains("device-a"));
        let data = std::fs::read(&f).unwrap();
        for secret in ["alice@x.test", "message ", "hunter2", "Laptop"] {
            assert!(!data.windows(secret.len()).any(|w| w == secret.as_bytes()));
        }
    }
}

#[tokio::test]
async fn only_the_passphrase_opens_it() {
    let t = Setup::new().await;
    let at = t.dir.path().join("repo");
    let open = |pass: &'static str| Repository::unlock(folder(&at), pass);
    assert!(matches!(open("Pass").await, Err(Error::Passphrase)));
    assert!(open("pass").await.unwrap().master() == t.repo.master());
    // A second device gets the same key, or none.
    let again = Repository::open_or_create(folder(&at), "pass", light()).await.unwrap();
    assert!(again.master() == t.repo.master());
    assert!(matches!(Repository::open_or_create(folder(&at), "other", light()).await, Err(Error::Passphrase)));
    let nothing = Repository::unlock(folder(&t.dir.path().join("none")), "pass").await;
    assert!(matches!(nothing, Err(Error::Nothing)));

    let key = at.join("key");
    let good: serde_json::Value = serde_json::from_slice(&std::fs::read(&key).unwrap()).unwrap();
    // Nor does a file somebody changed cost gigabytes.
    for (field, value) in [("m", 4 << 20), ("t", 1000), ("p", 64)] {
        let mut bad = good.clone();
        bad["kdf"][field] = value.into();
        std::fs::write(&key, bad.to_string()).unwrap();
        assert!(matches!(open("pass").await, Err(Error::Damaged(_))), "{field}");
    }
    let mut old = good;
    old["v"] = 1.into();
    std::fs::write(&key, old.to_string()).unwrap();
    assert!(matches!(open("pass").await, Err(Error::Version)));
}

/// Nothing is backed up that the passphrase would not open again: not without
/// the key file, and not beside that of another device which began at the same
/// time.
#[tokio::test]
async fn no_backup_without_its_key() {
    let t = Setup::new().await;
    let at = t.dir.path().join("repo");
    let ours = std::fs::read(at.join("key")).unwrap();
    std::fs::remove_file(at.join("key")).unwrap();
    assert!(matches!(t.run().await, Err(Error::Nothing)));
    let other = Repository::open_or_create(folder(&at), "pass", light()).await.unwrap();
    assert!(other.master() != t.repo.master());
    assert!(matches!(t.run().await, Err(Error::Passphrase)));
    assert!(files(&t.objects()).is_empty());
    // Changed by anybody else, it no longer opens, either.
    let mut changed: serde_json::Value = serde_json::from_slice(&ours).unwrap();
    changed["kdf"]["t"] = 7.into();
    std::fs::write(at.join("key"), changed.to_string()).unwrap();
    assert!(matches!(t.run().await, Err(Error::Passphrase)));
    std::fs::write(at.join("key"), ours).unwrap();
    t.run().await.unwrap();
}

/// Any object damaged, swapped or gone is noticed.
#[tokio::test]
async fn damage_is_found() {
    let t = Setup::new().await;
    let name = t.run().await.unwrap().snapshot;
    assert_eq!(t.repo.check(&name, 1000).await.unwrap(), Vec::<String>::new());
    let all = files(&t.objects());
    for (i, path) in all.iter().enumerate().step_by(5) {
        let good = std::fs::read(path).unwrap();
        damage(path);
        assert_eq!(t.repo.check(&name, 1000).await.unwrap().len(), 1);
        // Another's place does not make it another.
        std::fs::copy(&all[(i + 1) % all.len()], path).unwrap();
        assert_eq!(t.repo.check(&name, 1000).await.unwrap().len(), 1);
        std::fs::remove_file(path).unwrap();
        assert_eq!(t.repo.check(&name, 0).await.unwrap().len(), 1);
        std::fs::write(path, good).unwrap();
    }
    damage(&t.dir.path().join("repo").join(&name));
    assert!(matches!(t.repo.check(&name, 0).await, Err(Error::Damaged(_))));
}

/// Mail that is lost does not take the rest with it. The database does.
#[tokio::test]
async fn a_damaged_backup_gives_what_it_has() {
    let t = Setup::new().await;
    let name = t.run().await.unwrap().snapshot;
    let (small, large): (Vec<_>, Vec<_>) =
        files(&t.objects()).into_iter().partition(|f| f.metadata().unwrap().len() < 1000);
    damage(&small[0]);
    std::fs::remove_file(&small[1]).unwrap();
    let (_, blobs, lost) = t.restore(&name).await.unwrap();
    assert_eq!(lost, 2);
    assert_eq!(t.source.names.iter().filter(|n| blobs.exists(n)).count(), 18);
    damage(&large[0]);
    assert!(matches!(t.restore(&name).await, Err(Error::Damaged(_))));
}

/// What does not read back is sent again, and not taken for good by every
/// backup that follows.
#[tokio::test]
async fn damage_heals_with_the_next_backup() {
    let mut t = Setup::new().await;
    // Few enough for all to be read back.
    t.source.names.truncate(10);
    t.run().await.unwrap();
    for f in files(&t.objects()) {
        damage(&f);
    }
    t.source.about.created += 1;
    let r = t.run().await.unwrap();
    assert_eq!(r.sent, 12);
    assert_eq!(t.repo.check(&r.snapshot, 1000).await.unwrap(), Vec::<String>::new());
    assert_eq!(t.restore(&r.snapshot).await.unwrap().2, 0);
}

#[tokio::test]
async fn what_is_damaged_here_is_not_backed_up_as_if_it_were_fine() {
    let t = Setup::new().await;
    let blobs = files(&t.dir.path().join("blobs"));
    damage(&blobs[0]);
    std::fs::remove_file(&blobs[1]).unwrap();
    let r = t.run().await.unwrap();
    assert_eq!((r.sent, r.damaged), (20, 1));
    assert_eq!(t.restore(&r.snapshot).await.unwrap().2, 0);
}

#[tokio::test]
async fn sweeping_spares_what_is_needed_or_new() {
    let mut t = Setup::new().await;
    let me = t.source.about.device.clone();
    let day = 24 * 3600 * 1000;
    let first = t.repo.send(&t.source, |_, _| ()).await.unwrap();
    let now = t.source.about.created;
    // The same day: the first snapshot goes, and with it one message.
    t.source.names.remove(0);
    t.change_db();
    t.source.about.created += 1;
    let second = t.repo.send(&t.source, |_, _| ()).await.unwrap();
    assert_eq!(t.repo.prune(&KEEP, now, Some(&me)).await.unwrap(), 0, "all of it is new");
    assert_eq!(files(&t.objects()).len(), 23);
    assert_eq!(t.repo.prune(&KEEP, now + 2 * day, Some(&me)).await.unwrap(), 2);
    assert!(matches!(t.repo.manifest(&first.snapshot).await, Err(Error::Damaged(_))));
    assert_eq!(t.repo.check(&second.snapshot, 1000).await.unwrap(), Vec::<String>::new());

    // Another device's: what it needs stays, and if that cannot be known,
    // everything does.
    let mut theirs = t.source.clone();
    theirs.about.device = "device-b".into();
    theirs.names = vec![t.source.blobs.put(b"only on b").unwrap()];
    let theirs = t.repo.send(&theirs, |_, _| ()).await.unwrap();
    t.repo.place_for_tests().put("objects/unneeded", "x".into()).await.unwrap();
    let path = t.dir.path().join("repo").join(&theirs.snapshot);
    let good = std::fs::read(&path).unwrap();
    damage(&path);
    assert_eq!(t.repo.prune(&KEEP, now + 2 * day, Some(&me)).await.unwrap(), 0);
    std::fs::write(&path, good).unwrap();
    assert_eq!(t.repo.prune(&KEEP, now + 2 * day, Some(&me)).await.unwrap(), 1);
    assert_eq!(t.repo.check(&theirs.snapshot, 1000).await.unwrap(), Vec::<String>::new());
    // Ours, beyond repair, holds nothing back.
    damage(&t.dir.path().join("repo").join(&second.snapshot));
    assert_eq!(t.repo.prune(&KEEP, now + 2 * day, Some(&me)).await.unwrap(), 19);
}

#[test]
fn some_of_each_day_week_and_month_stay() {
    let at = |s: &str| s.parse::<jiff::Timestamp>().unwrap().as_millisecond();
    let one = |device: &str, created: i64| Snapshot { name: created.to_string(), device: device.into(), created };
    let newest = at("2026-12-22T12:00:00Z");
    // Two a day for 300 days, and another device that stopped long ago.
    let mut all: Vec<Snapshot> = (0..600).map(|i| one("a", newest - i * 12 * 3600 * 1000)).collect();
    all.push(one("b", at("2020-01-01T00:00:00Z")));
    let (kept, dropped) = sort_out(all, &KEEP);
    assert_eq!(kept.len() + dropped.len(), 601);
    let dates: Vec<String> =
        kept.iter().map(|s| jiff::Timestamp::from_millisecond(s.created).unwrap().strftime("%F").to_string()).collect();
    let expected = [
        "2026-12-22",
        "2026-12-21",
        "2026-12-20",
        "2026-12-19",
        "2026-12-18",
        "2026-12-17",
        "2026-12-16",
        // Weeks end on Sundays; the 20th and the 22nd are there already.
        "2026-12-13",
        "2026-12-06",
        // November to July: the last of each.
        "2026-11-30",
        "2026-10-31",
        "2026-09-30",
        "2026-08-31",
        "2026-07-31",
        "2020-01-01",
    ];
    assert_eq!(dates, expected);
}

#[test]
fn recovery_codes() {
    let code = recovery_code();
    assert_eq!(code.len(), 29);
    assert!(code.split('-').all(|g| g.len() == 5 && g.bytes().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase())));
    assert!(!code.contains(['I', 'L', 'O', 'U']));
    assert_ne!(code, recovery_code());
}
