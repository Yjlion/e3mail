// SPDX-License-Identifier: MPL-2.0
//! Settings that are the person's, not one device's: changing one here
//! changes it on their other devices.

use super::mailbox::{Query, Result, Write};
use crate::payload;
use crate::store::config;
use crate::store::oplog::kind;

const SYNCED: &[&str] = &[
    config::DISPLAY_NAME,
    config::SIGNATURE_DEFAULT,
    config::ENCRYPTION_MODE,
    config::SERVER_RETENTION,
    config::SERVER_KEEP_DAYS,
    config::TRASH_PURGE_DAYS,
    config::UNVERIFIED_TRASH_DAYS,
    config::GATING,
    config::MDN_SEND,
    config::CALENDAR_REMINDER,
];

pub fn is_synced(key: &str) -> bool {
    // Each signature is a setting of its own, so two devices editing
    // different ones both keep their edit.
    SYNCED.contains(&key) || key.starts_with(config::SIGNATURE_PREFIX)
}

pub fn set(w: &Write<'_>, key: &str, value: &str) -> Result<()> {
    apply(w, key, value)?;
    if is_synced(key) {
        w.record(kind::SETTING, &payload! {"key": key, "value": value})?;
    }
    Ok(())
}

/// Without telling the other devices.
pub fn apply(w: &Write<'_>, key: &str, value: &str) -> Result<()> {
    w.config().set(key, value)?;
    // Turning gating off releases everything waiting.
    if key == config::GATING && !w.config().get_bool(key)? {
        w.run("DELETE FROM held", [])?;
    }
    Ok(())
}
