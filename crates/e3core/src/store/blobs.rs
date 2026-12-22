// SPDX-License-Identifier: MPL-2.0
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;

use super::{Error, Result};
use crate::crypto::seal::{self, Key, sha256_hex};

/// A sealed file starts with this, then nonce, ciphertext and tag.
const MAGIC: &[u8; 4] = b"E3B1";
/// A blob is written before the row that references it commits, possibly on
/// another thread; anything this young may still be on its way in.
const GC_GRACE: Duration = Duration::from_secs(3600);

/// Content-addressed file store for attachments and retained originals. A blob
/// is named by the SHA-256 of its content, so storing the same bytes twice
/// costs nothing and two devices name the same attachment the same way.
///
/// Each file is sealed, bound to its name, and stored under an HMAC of the
/// name (ADR 0023), so the disk shows neither content nor which known file is
/// present.
#[derive(Debug, Clone)]
pub struct BlobStore {
    dir: PathBuf,
    key: Key,
}

impl BlobStore {
    /// `db_key` is the account's database key; the blob key is derived from it.
    pub fn open(dir: &Path, db_key: &Key) -> Result<Self> {
        std::fs::create_dir_all(dir).map_err(Error::io(dir))?;
        Ok(Self { dir: dir.to_path_buf(), key: db_key.derive("e3mail blobs v1") })
    }

    /// Stores `data` and returns its name.
    pub fn put(&self, data: &[u8]) -> Result<String> {
        let name = sha256_hex(data);
        let path = self.path(&name);
        if !path.exists() {
            let write = || -> std::io::Result<()> {
                let mut f = tempfile::NamedTempFile::new_in(&self.dir)?;
                f.write_all(MAGIC)?;
                f.write_all(&seal::seal(&self.key, data, name.as_bytes()))?;
                f.as_file().sync_all()?;
                f.persist(&path)?;
                Ok(())
            };
            write().map_err(Error::io(&path))?;
        }
        Ok(name)
    }

    /// The content, checked against its name; None if missing or damaged.
    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        if !is_valid_name(name) {
            return None;
        }
        let file = std::fs::read(self.path(name)).ok()?;
        let plain = file.strip_prefix(MAGIC).and_then(|sealed| seal::open(&self.key, sealed, name.as_bytes()));
        if plain.is_none() {
            tracing::warn!("blob {} does not open: damaged or not ours", &name[..12]);
        }
        plain
    }

    pub fn exists(&self, name: &str) -> bool {
        self.size(name).is_some()
    }

    /// The size of the content, without reading it.
    pub fn size(&self, name: &str) -> Option<u64> {
        if !is_valid_name(name) {
            return None;
        }
        let len = std::fs::metadata(self.path(name)).ok()?.len();
        Some(len.saturating_sub((MAGIC.len() + seal::OVERHEAD) as u64))
    }

    pub fn remove(&self, name: &str) -> bool {
        is_valid_name(name) && std::fs::remove_file(self.path(name)).is_ok()
    }

    /// Removes every blob that is not in `referenced` and not brand new.
    /// Returns how many.
    pub fn collect_garbage(&self, referenced: &[String]) -> Result<usize> {
        self.collect_garbage_before(referenced, SystemTime::now() - GC_GRACE)
    }

    fn collect_garbage_before(&self, referenced: &[String], cutoff: SystemTime) -> Result<usize> {
        let keep: HashSet<String> = referenced.iter().map(|n| self.file_name(n)).collect();
        let mut removed = 0;
        for entry in std::fs::read_dir(&self.dir).map_err(Error::io(&self.dir))? {
            let entry = entry.map_err(Error::io(&self.dir))?;
            let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < cutoff);
            let name = entry.file_name();
            let ours = name.to_str().is_some_and(|n| is_valid_name(n) && !keep.contains(n));
            if ours && old && std::fs::remove_file(entry.path()).is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            tracing::info!(removed, "blob garbage collection");
        }
        Ok(removed)
    }

    /// Every blob the database refers to, by name: what is worth keeping,
    /// copying to a new device or backing up.
    pub fn referenced(conn: &Connection) -> Result<Vec<String>> {
        let mut st = conn
            .prepare("SELECT raw_blob FROM messages WHERE raw_blob IS NOT NULL UNION SELECT blob FROM attachments")?;
        let names = st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(names)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(self.file_name(name))
    }

    fn file_name(&self, name: &str) -> String {
        hex::encode(seal::hmac(&self.key, name.as_bytes()))
    }
}

/// Names arrive from other devices, so they are checked before they are used.
fn is_valid_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, BlobStore) {
        let dir = tempfile::tempdir().unwrap();
        let blobs = BlobStore::open(dir.path(), &Key::random()).unwrap();
        (dir, blobs)
    }

    fn files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect()
    }

    #[test]
    fn the_disk_shows_neither_content_nor_name() {
        let (dir, blobs) = store();
        let name = blobs.put(b"attachment content").unwrap();
        assert_eq!(name, sha256_hex(b"attachment content"));
        assert_eq!(blobs.put(b"attachment content").unwrap(), name);
        let on_disk = files(dir.path());
        assert_eq!(on_disk.len(), 1);
        assert!(!on_disk[0].ends_with(&name));
        assert!(!std::fs::read(&on_disk[0]).unwrap().windows(10).any(|w| w == b"attachment"));
        assert_eq!(blobs.get(&name).unwrap(), b"attachment content");
        assert_eq!(blobs.size(&name), Some(18));
        let other = BlobStore::open(dir.path(), &Key::random()).unwrap();
        assert!(!other.exists(&name));
    }

    #[test]
    fn damaged_missing_and_hostile_names() {
        let (dir, blobs) = store();
        let name = blobs.put(b"").unwrap();
        assert_eq!(blobs.get(&name).unwrap(), b"", "an empty blob is not a missing one");
        let path = files(dir.path()).remove(0);
        let mut bytes = std::fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&path, bytes).unwrap();
        assert!(blobs.get(&name).is_none());
        assert!(blobs.get(&"0".repeat(64)).is_none());
        for bad in ["../../etc/passwd", "", "é"] {
            assert!(blobs.get(bad).is_none() && !blobs.exists(bad) && !blobs.remove(bad));
        }
        assert!(blobs.remove(&name) && !blobs.exists(&name));
    }

    #[test]
    fn garbage_collection_spares_the_young_and_the_referenced() {
        let (_dir, blobs) = store();
        let (kept, lost) = (blobs.put(b"kept").unwrap(), blobs.put(b"lost").unwrap());
        let referenced = [kept.clone()];
        assert_eq!(blobs.collect_garbage(&referenced).unwrap(), 0);
        let later = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(blobs.collect_garbage_before(&referenced, later).unwrap(), 1);
        assert!(blobs.exists(&kept) && !blobs.exists(&lost));
    }
}
