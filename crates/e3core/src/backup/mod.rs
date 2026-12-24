// SPDX-License-Identifier: MPL-2.0
//! Encrypted backups to a place the person chooses (ADR 0020). Everything is
//! sealed here, before it leaves the device: the place sees ciphertext,
//! sizes, times, and how many devices back up.

mod cloud;
mod destination;
mod http;
mod repository;
mod s3;
mod sftp;
#[cfg(test)]
mod tests;
mod webdav;

use std::path::{Path, PathBuf};

pub use destination::{Client, Destination, Entry, Folder, Place};
pub use repository::{About, KEEP, Keep, Manifest, Report, Repository, Snapshot, Source};
pub use {cloud::DriveFolder, s3::Bucket, sftp::SshFolder, webdav::DavFolder};

use crate::crypto::seal;
use crate::{mail, net};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the passphrase does not open the backups there")]
    Passphrase,
    #[error("there are no backups there")]
    Nothing,
    #[error("the backups there are from another version of e3mail")]
    Version,
    /// What a backup needs is missing there or was changed.
    #[error("a backup is damaged: {0}")]
    Damaged(String),
    #[error("backups are not set up")]
    NotSetUp,
    #[error("a backup is running already")]
    Busy,
    #[error("the address of the place is not valid")]
    Address,
    #[error("the place refused the sign-in: {0}")]
    SignIn(String),
    /// To be shown and, if the person agrees, pinned (ADR 0017).
    #[error("{0}")]
    Certificate(Box<net::CertInfo>),
    /// The same for an SSH server's key: "SHA256:…", as ssh-keygen shows it.
    #[error("the server's host key is not the one trusted: {fingerprint}")]
    HostKey { fingerprint: String, changed: bool },
    /// It answered, with something else than what was needed.
    #[error("the place cannot {doing} ({answer})")]
    Refused { doing: &'static str, answer: String },
    #[error("the place cannot be reached: {0}")]
    Lost(String),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    #[error(transparent)]
    Mail(#[from] mail::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl From<crate::store::Error> for Error {
    fn from(e: crate::store::Error) -> Self {
        Self::Mail(e.into())
    }
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error {
    let path = path.to_path_buf();
    move |source| Error::Io { path, source }
}

/// Runs what takes a while, or touches the disk, off the async threads.
pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(out) => out,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

/// Something to write down instead of thinking up a passphrase: 125 bits.
pub fn recovery_code() -> String {
    // Crockford's base 32: no I, L, O or U to misread.
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let letters = seal::random::<25>().map(|b| ALPHABET[usize::from(b % 32)] as char);
    let groups: Vec<String> = letters.chunks(5).map(|g| g.iter().collect()).collect();
    groups.join("-")
}
