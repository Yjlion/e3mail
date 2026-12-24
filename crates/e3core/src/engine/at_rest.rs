// SPDX-License-Identifier: MPL-2.0
//! The key that encrypts an account's database and blobs (ADR 0023): 32
//! random bytes per account, made on first use, and kept in `key.json`,
//! guarded one of three ways:
//!
//! - by the system's keyring, which then holds it;
//! - by a passphrase (Argon2id, then XChaCha20-Poly1305), if one is set:
//!   e3mail then asks for it before opening anything;
//! - by nothing, where there is neither. Settings says so (ADR 0012).

use std::collections::HashMap;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use base64::Engine as _;
use base64::prelude::BASE64_STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::Secrets;
use crate::crypto::seal::{self, KdfParams, Key};

const FILE: &str = "key.json";
const PURPOSE: &[u8] = b"e3mail database key v1";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("this account is guarded by a passphrase that is not the one given")]
    Passphrase,
    #[error("the keyring did not give this account's key")]
    Keyring,
    /// Without the key the mailbox cannot be read; a backup can.
    #[error("this account's key is missing or damaged")]
    Damaged,
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard {
    Keyring,
    Passphrase,
    None,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "guard", rename_all = "lowercase")]
enum Kept {
    /// Under this name.
    Keyring {
        entry: String,
    },
    Passphrase {
        salt: String,
        m: u32,
        t: u32,
        p: u32,
        wrapped: String,
    },
    None {
        key: Zeroizing<String>,
    },
}

impl Kept {
    fn guard(&self) -> Guard {
        match self {
            Self::Keyring { .. } => Guard::Keyring,
            Self::Passphrase { .. } => Guard::Passphrase,
            Self::None { .. } => Guard::None,
        }
    }
}

/// How the accounts' keys are guarded, for as long as the app runs.
pub struct AtRest {
    secrets: Secrets,
    passphrase: Option<Zeroizing<String>>,
    /// Argon2id is slow on purpose: once for each salt.
    stretched: Mutex<HashMap<Vec<u8>, Key>>,
}

impl AtRest {
    pub fn new(secrets: Secrets) -> Self {
        Self { secrets, passphrase: None, stretched: Mutex::default() }
    }

    pub fn secrets(&self) -> &Secrets {
        &self.secrets
    }

    /// For every account opened or guarded again from now on. Empty for none.
    pub fn set_passphrase(&mut self, passphrase: &str) {
        self.passphrase = Some(passphrase).filter(|p| !p.is_empty()).map(|p| Zeroizing::new(p.to_owned()));
        self.stretched().clear();
    }

    pub fn has_passphrase(&self) -> bool {
        self.passphrase.is_some()
    }

    /// The key of the account in `dir`, made if the account is new.
    pub fn open(&self, dir: &Path) -> Result<Key, Error> {
        let io = |source| Error::Io { path: dir.to_path_buf(), source };
        std::fs::create_dir_all(dir).map_err(io)?;
        let Some(kept) = read(dir)? else {
            // A mailbox without its key file: a new key would not open it,
            // and would hide that the old one is gone.
            if dir.join("mail.db").exists() {
                return Err(Error::Damaged);
            }
            let key = Key::random();
            self.guard(dir, &key)?;
            return Ok(key);
        };
        let key = match &kept {
            Kept::Keyring { entry } => {
                let hex = Zeroizing::new(self.secrets.read(entry).ok_or(Error::Keyring)?);
                Key::from_hex(&hex).ok_or(Error::Damaged)?
            }
            Kept::Passphrase { .. } => {
                let given = self.passphrase.as_ref().ok_or(Error::Passphrase)?;
                self.unwrap(&kept, given).ok_or(Error::Passphrase)?
            }
            Kept::None { key } => Key::from_hex(key).ok_or(Error::Damaged)?,
        };
        // A copy just staged, a machine that has a keyring now, a passphrase
        // set or removed: guarded as asked from here on.
        if kept.guard() != self.wanted() {
            self.guard(dir, &key)?;
        }
        Ok(key)
    }

    /// Guards the key: by the passphrase if one is set, else by the keyring
    /// if there is one, else by nothing. Returns by what.
    pub fn guard(&self, dir: &Path, key: &Key) -> Result<Guard, Error> {
        let before = read(dir)?;
        let kept = match self.wanted() {
            Guard::Passphrase => self.wrap(key),
            Guard::Keyring => {
                let entry = format!("database-{}", uuid::Uuid::new_v4());
                let taken = self.secrets.write(&entry, &key.to_hex());
                if taken { Kept::Keyring { entry } } else { Kept::None { key: key.to_hex() } }
            }
            Guard::None => Kept::None { key: key.to_hex() },
        };
        write(dir, &kept)?;
        // Only now: a crash in between leaves the key in two places, never
        // in none.
        if let Some(Kept::Keyring { entry }) = before {
            self.secrets.remove(&entry);
        }
        Ok(kept.guard())
    }

    /// Removes what the keyring holds for an account that is being deleted.
    pub fn forget(&self, dir: &Path) {
        if let Ok(Some(Kept::Keyring { entry })) = read(dir) {
            self.secrets.remove(&entry);
        }
    }

    fn wanted(&self) -> Guard {
        match () {
            () if self.has_passphrase() => Guard::Passphrase,
            () if self.secrets.available() => Guard::Keyring,
            () => Guard::None,
        }
    }

    fn stretched(&self) -> MutexGuard<'_, HashMap<Vec<u8>, Key>> {
        self.stretched.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stretch(&self, passphrase: &str, params: &KdfParams) -> Option<Key> {
        // By passphrase too: a wrong one may have been tried earlier.
        let id = [params.salt.as_slice(), seal::sha256_hex(passphrase.as_bytes()).as_bytes()].concat();
        if let Some(key) = self.stretched().get(&id) {
            return Some(key.clone());
        }
        let key = seal::argon2id(passphrase, params)?;
        self.stretched().insert(id, key.clone());
        Some(key)
    }

    fn wrap(&self, key: &Key) -> Kept {
        let params = KdfParams::fresh();
        let passphrase = self.passphrase.as_deref().map_or("", String::as_str);
        let kek = self.stretch(passphrase, &params).expect("our own parameters are within bounds");
        Kept::Passphrase {
            salt: BASE64.encode(&params.salt),
            m: params.memory_kib,
            t: params.iterations,
            p: params.parallelism,
            wrapped: BASE64.encode(seal::seal(&kek, key.as_bytes(), PURPOSE)),
        }
    }

    fn unwrap(&self, kept: &Kept, passphrase: &str) -> Option<Key> {
        let Kept::Passphrase { salt, m, t, p, wrapped } = kept else { return None };
        let params = KdfParams { memory_kib: *m, iterations: *t, parallelism: *p, salt: BASE64.decode(salt).ok()? };
        let kek = self.stretch(passphrase, &params)?;
        Key::from_slice(&Zeroizing::new(seal::open(&kek, &BASE64.decode(wrapped).ok()?, PURPOSE)?))
    }

    /// Whether `passphrase` opens the account in `dir`. True if none is asked.
    pub fn opens(&self, dir: &Path, passphrase: &str) -> bool {
        match read(dir) {
            Ok(Some(kept @ Kept::Passphrase { .. })) => self.unwrap(&kept, passphrase).is_some(),
            _ => true,
        }
    }
}

/// How the account in `dir` is guarded. None if it has no key yet.
pub fn guard(dir: &Path) -> Result<Option<Guard>, Error> {
    Ok(read(dir)?.map(|k| k.guard()))
}

/// Makes a key for a directory being filled (a restore, a device joining),
/// guarded by nothing until the account is opened.
pub fn stage(dir: &Path) -> Result<Key, Error> {
    let key = Key::random();
    write(dir, &Kept::None { key: key.to_hex() })?;
    Ok(key)
}

fn read(dir: &Path) -> Result<Option<Kept>, Error> {
    let path = dir.join(FILE);
    match std::fs::read(&path) {
        Ok(json) => serde_json::from_slice(&json).map(Some).map_err(|_| Error::Damaged),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Io { path, source }),
    }
}

/// Whole or not at all, and only for this user: a temporary file is.
fn write(dir: &Path, kept: &Kept) -> Result<(), Error> {
    let path = dir.join(FILE);
    let save = || -> std::io::Result<()> {
        let json = Zeroizing::new(serde_json::to_vec_pretty(kept)?);
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        f.write_all(&json)?;
        f.as_file().sync_all()?;
        f.persist(&path)?;
        Ok(())
    };
    save().map_err(|source| Error::Io { path: path.clone(), source })
}
