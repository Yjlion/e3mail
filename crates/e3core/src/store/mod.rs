// SPDX-License-Identifier: MPL-2.0
//! One account's mailbox on disk: an encrypted SQLite database, a directory
//! of sealed blobs beside it, and the log of changes other devices replay.

mod blobs;
pub mod config;
mod database;
pub mod oplog;
pub mod schema;
mod snapshot;

pub use blobs::BlobStore;
pub use config::Config;
pub use database::{Database, Tx};
pub use oplog::{Op, OpLog};
pub use snapshot::snapshot;

/// Every failure is reported: a store that half-fails quietly is how mail
/// gets lost.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error("the database does not open with this key")]
    WrongKey,
    #[error("the database was written by a newer e3mail (schema {0})")]
    NewerSchema(usize),
    #[error("{}: {source}", path.display())]
    Io { path: std::path::PathBuf, source: std::io::Error },
    #[error("a stored value is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub(crate) fn io(path: &std::path::Path) -> impl FnOnce(std::io::Error) -> Self {
        let path = path.to_path_buf();
        move |source| Self::Io { path, source }
    }
}
