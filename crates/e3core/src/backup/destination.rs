// SPDX-License-Identifier: MPL-2.0
//! The places a backup can go. To the code above they are all the same:
//! somewhere that keeps named objects, in "objects/", in "snapshots/", or
//! beside both.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use bytes::Bytes;
use serde::{Deserialize, Serialize};

use super::cloud::{Drive, DriveFolder, OneDrive};
use super::s3::{Bucket, S3};
use super::sftp::{Sftp, SshFolder};
use super::webdav::{DavFolder, WebDav};
use super::{Error, Result, blocking, io};
use crate::net::oauth;

/// Where to, as stored in the account's settings and given on the command
/// line. The secret, which is a password, an S3 secret key, the passphrase of
/// a key file or an OAuth refresh token, is not in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Place {
    Folder(Folder),
    WebDav(DavFolder),
    S3(Bucket),
    Sftp(SshFolder),
    GDrive(DriveFolder),
    OneDrive(Client),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub path: PathBuf,
}

/// The OAuth client a refresh token was issued to. What is empty is as this
/// build has it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Client {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub client_secret: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub token_url: String,
    /// Where the storage is, for tests.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api: String,
}

impl Client {
    pub(super) fn tokens(
        &self,
        provider: &str,
        refresh: &str,
        rotated: impl Fn(&str) + Send + Sync + 'static,
    ) -> oauth::TokenSource {
        let mut p = oauth::known(provider).expect("a provider that is built in");
        if !self.client_id.is_empty() {
            p.client_id.clone_from(&self.client_id);
            p.client_secret.clone_from(&self.client_secret);
        }
        if !self.token_url.is_empty() {
            p.token_url.clone_from(&self.token_url);
        }
        oauth::TokenSource::new(p, refresh, rotated)
    }
}

/// `rotated` gets the new refresh token when a provider replaces it. It has
/// to be stored, or the next backup cannot sign in.
impl Place {
    pub fn open(&self, secret: &str, rotated: impl Fn(&str) + Send + Sync + 'static) -> Result<Destination> {
        Ok(match self {
            Self::Folder(f) => Destination::Folder(f.path.clone()),
            Self::WebDav(p) => Destination::WebDav(WebDav::new(p, secret)?),
            Self::S3(p) => Destination::S3(S3::new(p, secret)?),
            Self::Sftp(p) => Destination::Sftp(Sftp::new(p, secret)),
            Self::GDrive(p) => Destination::Drive(Drive::new(p, p.client.tokens("google", secret, rotated))?),
            Self::OneDrive(p) => Destination::OneDrive(OneDrive::new(p, p.tokens("microsoft", secret, rotated))?),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Without its directory.
    pub name: String,
    pub size: u64,
    /// Milliseconds since the epoch, by the place's clock. None if it does
    /// not say.
    pub modified: Option<i64>,
}

pub enum Destination {
    Folder(PathBuf),
    WebDav(WebDav),
    S3(S3),
    Sftp(Sftp),
    Drive(Drive),
    OneDrive(OneDrive),
}

macro_rules! each {
    ($self:ident, $folder:expr, $d:ident => $e:expr) => {
        match $self {
            Self::Folder(root) => $folder(root).await,
            Self::WebDav($d) => $e.await,
            Self::S3($d) => $e.await,
            Self::Sftp($d) => $e.await,
            Self::Drive($d) => $e.await,
            Self::OneDrive($d) => $e.await,
        }
    };
}

impl Destination {
    /// Makes what has to be there first.
    pub async fn prepare(&self) -> Result<()> {
        each!(self, folder::prepare, d => d.prepare())
    }

    /// Stores it under this name, in place of what was there. Never leaves
    /// half of it there, as far as the place can promise that.
    pub async fn put(&self, name: &str, data: Bytes) -> Result<()> {
        each!(self, |root| folder::put(root, name, data), d => d.put(name, data))
    }

    /// None if there is nothing of that name.
    pub async fn get(&self, name: &str) -> Result<Option<Bytes>> {
        each!(self, |root| folder::get(root, name), d => d.get(name))
    }

    pub async fn list(&self, dir: &str) -> Result<Vec<Entry>> {
        each!(self, |root| folder::list(root, dir), d => d.list(dir))
    }

    /// Fine if it is not there.
    pub async fn remove(&self, name: &str) -> Result<()> {
        each!(self, |root| folder::remove(root, name), d => d.remove(name))
    }
}

mod folder {
    use super::*;

    pub async fn prepare(root: &Path) -> Result<()> {
        for dir in ["objects", "snapshots"] {
            let dir = root.join(dir);
            blocking(move || std::fs::create_dir_all(&dir).map_err(io(&dir))).await?;
        }
        Ok(())
    }

    pub async fn put(root: &Path, name: &str, data: Bytes) -> Result<()> {
        let path = root.join(name);
        let write = move || {
            let write = || -> std::io::Result<()> {
                // An unfinished one is swept like any object nobody needs.
                let mut f = tempfile::NamedTempFile::new_in(path.parent().expect("it is in a folder"))?;
                f.write_all(&data)?;
                f.as_file().sync_all()?;
                f.persist(&path)?;
                Ok(())
            };
            write().map_err(io(&path))
        };
        blocking(write).await
    }

    pub async fn get(root: &Path, name: &str) -> Result<Option<Bytes>> {
        let path = root.join(name);
        blocking(move || match std::fs::read(&path) {
            Ok(data) => Ok(Some(data.into())),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(io(&path)(e)),
        })
        .await
    }

    pub async fn list(root: &Path, dir: &str) -> Result<Vec<Entry>> {
        let dir = root.join(dir);
        let read = move || -> std::io::Result<Vec<Entry>> {
            let mut out = Vec::new();
            for e in std::fs::read_dir(&dir)? {
                let e = e?;
                let (m, name) = (e.metadata()?, e.file_name());
                let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                if let (true, Some(name)) = (m.is_file(), name.to_str()) {
                    let modified = modified.map(|d| d.as_millis() as i64);
                    out.push(Entry { name: name.to_owned(), size: m.len(), modified });
                }
            }
            Ok(out)
        };
        blocking(read).await.map_err(io(root))
    }

    pub async fn remove(root: &Path, name: &str) -> Result<()> {
        let path = root.join(name);
        blocking(move || match std::fs::remove_file(&path) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(Error::Io { path, source: e }),
            _ => Ok(()),
        })
        .await
    }
}
