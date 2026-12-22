// SPDX-License-Identifier: MPL-2.0
use super::{Database, Error, Result};

/// Never edit a migration that has shipped; add a new one. Migration 1 is the
/// union of the C++ version's eight (ADR 0028).
const MIGRATIONS: &[&str] = &[include_str!("schema_001.sql")];

pub const CURRENT: usize = MIGRATIONS.len();

/// Brings the database up to `CURRENT`, one transaction per step. A database
/// from a newer e3mail is refused rather than written to.
pub fn migrate(db: &mut Database) -> Result<()> {
    let version = db.user_version()?;
    let pending = MIGRATIONS.get(version..).ok_or(Error::NewerSchema(version))?;
    for (i, sql) in pending.iter().enumerate() {
        let to = version + i + 1;
        let tx = db.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", to as i64)?;
        tx.commit()?;
        tracing::info!(schema = to, "migrated {}", db.path().display());
    }
    Ok(())
}
