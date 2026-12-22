// SPDX-License-Identifier: MPL-2.0
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::StatusCode;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tokio::time::timeout;

use super::http::lost;
use super::{Entry, Error, Result};
use crate::crypto::seal;

/// A folder on an SSH server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SshFolder {
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Empty is the directory one arrives in.
    pub path: String,
    /// A private key, whose passphrase is the secret. Without one the secret
    /// is a password.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub key_file: String,
    /// The one trusted: "SHA256:…".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host_key: String,
}

impl Default for SshFolder {
    fn default() -> Self {
        let s = String::new;
        Self { host: s(), port: 22, user: s(), path: s(), key_file: s(), host_key: s() }
    }
}

pub struct Sftp {
    p: SshFolder,
    secret: String,
    open: Mutex<Option<Arc<Session>>>,
}

struct Session {
    ssh: Handle<HostKey>,
    sftp: SftpSession,
}

/// Compares the server's key with the one pinned, never with the person's
/// known_hosts, where this server may not be.
struct HostKey(String);

#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("{0}")]
    Key(String),
    #[error(transparent)]
    Ssh(#[from] russh::Error),
}

impl client::Handler for HostKey {
    type Error = Refusal;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Refusal> {
        let shown = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256),
            // Its authority says nothing here; the key in it is what is pinned.
            PublicKeyOrCertificate::Certificate(c) => c.public_key().fingerprint(HashAlg::Sha256),
        };
        let shown = shown.to_string();
        if shown == self.0 { Ok(true) } else { Err(Refusal::Key(shown)) }
    }
}

fn is(e: &SftpError, code: StatusCode) -> bool {
    matches!(e, SftpError::Status(s) if s.status_code == code)
}

/// The server said no, or there is no server any more.
fn failed(doing: &'static str) -> impl FnOnce(SftpError) -> Error {
    move |e| match e {
        SftpError::Status(s) => Error::Refused { doing, answer: format!("{}: {}", s.status_code, s.error_message) },
        e => lost(e),
    }
}

impl Sftp {
    pub fn new(p: &SshFolder, secret: &str) -> Self {
        Self { p: p.clone(), secret: secret.to_owned(), open: Mutex::default() }
    }

    fn path(&self, name: &str) -> String {
        match self.p.path.trim_end_matches('/') {
            "" if self.p.path.starts_with('/') => format!("/{name}"),
            "" => name.to_owned(),
            base => format!("{base}/{name}"),
        }
    }

    async fn session(&self) -> Result<Arc<Session>> {
        let mut open = self.open.lock().await;
        if let Some(s) = open.as_ref().filter(|s| !s.ssh.is_closed()) {
            return Ok(s.clone());
        }
        let connected = timeout(Duration::from_secs(60), self.connect()).await;
        let s = Arc::new(connected.map_err(|_| Error::Lost("timed out".into()))??);
        *open = Some(s.clone());
        Ok(s)
    }

    async fn connect(&self) -> Result<Session> {
        let config = client::Config {
            keepalive_interval: Some(Duration::from_secs(30)),
            nodelay: true,
            ..client::Config::default()
        };
        let to = (self.p.host.as_str(), self.p.port);
        let mut ssh =
            client::connect(config.into(), to, HostKey(self.p.host_key.clone())).await.map_err(|e| match e {
                Refusal::Key(fingerprint) => Error::HostKey { fingerprint, changed: !self.p.host_key.is_empty() },
                Refusal::Ssh(e) => lost(e),
            })?;
        let user = self.p.user.as_str();
        let let_in = if self.p.key_file.is_empty() {
            ssh.authenticate_password(user, self.secret.as_str()).await
        } else {
            let path = PathBuf::from(&self.p.key_file);
            let passphrase = Some(self.secret.as_str()).filter(|s| !s.is_empty());
            let key = load_secret_key(&path, passphrase).map_err(|e| Error::SignIn(format!("{e}")))?;
            let hash = ssh.best_supported_rsa_hash().await.map_err(lost)?.flatten();
            ssh.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await
        };
        if !let_in.map_err(lost)?.success() {
            return Err(Error::SignIn("the name, password or key was refused".into()));
        }
        let channel = ssh.channel_open_session().await.map_err(lost)?;
        channel.request_subsystem(true, "sftp").await.map_err(lost)?;
        let sftp = SftpSession::new(channel.into_stream()).await.map_err(failed("do SFTP"))?;
        sftp.set_timeout(120);
        Ok(Session { ssh, sftp })
    }

    pub async fn prepare(&self) -> Result<()> {
        let s = self.session().await?;
        let top = self.path("");
        for dir in [top.trim_end_matches('/'), &self.path("objects"), &self.path("snapshots")] {
            // What it says of a directory that is there differs.
            if !dir.is_empty()
                && let Err(e) = s.sftp.create_dir(dir).await
                && s.sftp.metadata(dir).await.is_err()
            {
                return Err(failed("make the folder")(e));
            }
        }
        Ok(())
    }

    pub async fn put(&self, name: &str, data: Bytes) -> Result<()> {
        let s = self.session().await?;
        // Written beside, then renamed. What is left of one that breaks off is
        // swept like any object nobody needs.
        let path = self.path(name);
        let part = format!("{path}.{}.part", hex::encode(seal::random::<4>()));
        let mut f = s.sftp.create(&part).await.map_err(failed("store that"))?;
        f.write_all(&data).await.map_err(lost)?;
        f.close().await.map_err(lost)?;
        // SFTP's rename does not replace.
        match s.sftp.remove_file(&path).await {
            Err(e) if !is(&e, StatusCode::NoSuchFile) => return Err(failed("store that")(e)),
            _ => {}
        }
        if let Err(e) = s.sftp.rename(&part, &path).await {
            let _ = s.sftp.remove_file(&part).await;
            // Another device may have stored the same just now.
            if !s.sftp.try_exists(&path).await.unwrap_or(false) {
                return Err(failed("store that")(e));
            }
        }
        Ok(())
    }

    pub async fn get(&self, name: &str) -> Result<Option<Bytes>> {
        match self.session().await?.sftp.read(self.path(name)).await {
            Ok(data) => Ok(Some(data.into())),
            Err(e) if is(&e, StatusCode::NoSuchFile) => Ok(None),
            Err(e) => Err(failed("read that")(e)),
        }
    }

    pub async fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        let s = self.session().await?;
        let files = s.sftp.read_dir(self.path(dir)).await.map_err(failed("list what is there"))?;
        let entry = |f: russh_sftp::client::fs::DirEntry| {
            let m = f.metadata();
            let modified = m.mtime.map(|t| i64::from(t) * 1000);
            f.file_type().is_file().then(|| Entry { name: f.file_name(), size: m.size.unwrap_or(0), modified })
        };
        Ok(files.filter_map(entry).collect())
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        match self.session().await?.sftp.remove_file(self.path(name)).await {
            Err(e) if !is(&e, StatusCode::NoSuchFile) => Err(failed("remove that")(e)),
            _ => Ok(()),
        }
    }
}
