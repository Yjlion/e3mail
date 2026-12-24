// SPDX-License-Identifier: MPL-2.0
//! Per-account settings in the `config` table. Every key and its default is
//! declared here and nowhere else, so a reader can see the whole surface.

use rusqlite::{Connection, OptionalExtension};

use super::Result;

// Identity
pub const ADDR: &str = "addr";
pub const DISPLAY_NAME: &str = "display_name";
/// + id: {"name", "html", "text"}, empty when removed
pub const SIGNATURE_PREFIX: &str = "signature:";
/// an id, or empty for none
pub const SIGNATURE_DEFAULT: &str = "signature_default";
// Incoming server
/// "imap" | "pop3"
pub const PROTOCOL: &str = "protocol";
pub const IN_HOST: &str = "in_host";
pub const IN_PORT: &str = "in_port";
/// "ssl" | "starttls" | "plain"
pub const IN_SECURITY: &str = "in_security";
pub const IN_USER: &str = "in_user";
/// a pinned certificate (ADR 0017)
pub const IN_CERT_SHA256: &str = "in_cert_sha256";
// Outgoing server
pub const SMTP_HOST: &str = "smtp_host";
pub const SMTP_PORT: &str = "smtp_port";
pub const SMTP_SECURITY: &str = "smtp_security";
pub const SMTP_USER: &str = "smtp_user";
pub const SMTP_CERT_SHA256: &str = "smtp_cert_sha256";
// Every certificate accepted, from e3mail-cli --insecure only; never set by the app.
pub const ACCEPT_INVALID_CERTS: &str = "accept_invalid_certs";
// Fallback secret storage when no OS keyring is available. See SecretStore.
pub const IN_PASSWORD: &str = "in_password";
pub const SMTP_PASSWORD: &str = "smtp_password";
// How the account signs in: "password" (or unset), or "oauth:google" /
// "oauth:microsoft" (ADR 0019), with the client the refresh token belongs to.
pub const AUTH: &str = "auth";
pub const OAUTH_CLIENT_ID: &str = "oauth_client_id";
pub const OAUTH_CLIENT_SECRET: &str = "oauth_client_secret";
/// where it was issued
pub const OAUTH_TOKEN_URL: &str = "oauth_token_url";
// The refresh token, when no OS keyring is available (as the passwords).
pub const OAUTH_REFRESH: &str = "oauth_refresh";
// Encrypted backups (ADR 0020), per device: where (JSON, no secret), and,
// without an OS keyring, the destination's secret and the master key; then
// how the last one went.
pub const BACKUP_DEST: &str = "backup_dest";
pub const BACKUP_DEST_SECRET: &str = "backup_dest_secret";
pub const BACKUP_KEY: &str = "backup_key";
/// when one last succeeded, in milliseconds since the epoch
pub const BACKUP_LAST: &str = "backup_last";
pub const BACKUP_LAST_ERROR: &str = "backup_last_error";
// Policy
/// 0 lenient, 1 opportunistic, 2 strict
pub const ENCRYPTION_MODE: &str = "encryption_mode";
/// "delete" | "keep" | "never"
pub const SERVER_RETENTION: &str = "server_retention";
pub const SERVER_KEEP_DAYS: &str = "server_keep_days";
/// 0 off, N days, -1 forever
pub const RAW_MIME_DAYS: &str = "raw_mime_days";
/// 0 destroys at once
pub const TRASH_PURGE_DAYS: &str = "trash_purge_days";
/// 0 never sweeps
pub const UNVERIFIED_TRASH_DAYS: &str = "unverified_trash_days";
/// hold strangers' mail
pub const GATING: &str = "gating";
/// read receipts: "trusted" | "never"
pub const MDN_SEND: &str = "mdn_send";
/// minutes before an event, -1 none (ADR 0025)
pub const CALENDAR_REMINDER: &str = "calendar_reminder";
pub const POLL_SECONDS: &str = "poll_seconds";
// Engine state
pub const DEVICE_ID: &str = "device_id";
pub const SELF_FINGERPRINT: &str = "self_fingerprint";
pub const IMAP_UID_VALIDITY: &str = "imap_uidvalidity";
pub const FIRST_SYNC_DONE: &str = "first_sync_done";
// IMAP cursors, per UIDVALIDITY: UIDs below the baseline were on the server
// before e3mail first looked; high is the newest UID handled, and backfill
// (newest first) has handled everything from low up.
pub const IMAP_BASELINE: &str = "imap_baseline";
pub const IMAP_HIGH: &str = "imap_high";
pub const IMAP_LOW: &str = "imap_low";
pub const CONFIGURED: &str = "configured";
// Devices (ADR 0010). Per device: never synced, never copied when pairing.
/// this device's Iroh key, hex
pub const P2PSECRET: &str = "p2p_secret";
/// "default" | "off" | a relay URL
pub const P2PRELAY: &str = "p2p_relay";
/// a fixed UDP port, or 0 for any
pub const P2PPORT: &str = "p2p_port";
/// 1: this machine only (tests, screenshots)
pub const P2PLOOPBACK: &str = "p2p_loopback";
/// 1: no direct paths, the relay only (tests)
pub const P2PRELAY_ONLY: &str = "p2p_relay_only";
// The name of the device that refused this one as no longer paired, until
// the person has seen it.
pub const P2PREMOVED_BY: &str = "p2p_removed_by";
// Device sync by mail: how many of its ops this device has mailed, whether
// the rest of a full batch is due, and whether its last mail was full.
pub const P2PMAILED: &str = "p2p_mailed_seq";
pub const P2PMAIL_OWED: &str = "p2p_mail_owed";
pub const P2PMAIL_FULL: &str = "p2p_mail_full";
/// what other devices call this one
pub const DEVICE_NAME: &str = "device_name";

/// Settings that belong to one device and never travel in a snapshot
/// (pairing, backups): its identity, its secrets, how it reaches the others.
pub const DEVICE_ONLY: &[&str] = &[
    DEVICE_ID,
    P2PSECRET,
    P2PPORT,
    P2PLOOPBACK,
    P2PRELAY_ONLY,
    P2PREMOVED_BY,
    P2PMAILED,
    P2PMAIL_OWED,
    P2PMAIL_FULL,
    DEVICE_NAME,
    IN_PASSWORD,
    SMTP_PASSWORD,
    OAUTH_REFRESH,
    BACKUP_DEST,
    BACKUP_DEST_SECRET,
    BACKUP_KEY,
    BACKUP_LAST,
    BACKUP_LAST_ERROR,
];

/// What nobody should see on a screen or in a log.
pub fn is_secret(key: &str) -> bool {
    matches!(
        key,
        IN_PASSWORD | SMTP_PASSWORD | OAUTH_CLIENT_SECRET | OAUTH_REFRESH | BACKUP_DEST_SECRET | BACKUP_KEY | P2PSECRET
    )
}

pub fn default_for(key: &str) -> &'static str {
    // UNVERIFIED_TRASH_DAYS and TRASH_PURGE_DAYS read 0 in opposite ways on
    // purpose: 0 days in Trash means "destroy at once", while 0 days in
    // Unverified means "never sweep" (someone who wants strangers' mail gone
    // at once turns gating off instead).
    match key {
        PROTOCOL => "imap",
        IN_SECURITY => "ssl",
        SMTP_SECURITY => "ssl",
        ENCRYPTION_MODE => "1",
        SERVER_RETENTION => "delete",
        SERVER_KEEP_DAYS => "30",
        RAW_MIME_DAYS => "30",
        TRASH_PURGE_DAYS => "30",
        UNVERIFIED_TRASH_DAYS => "30",
        GATING => "1",
        MDN_SEND => "trusted",
        CALENDAR_REMINDER => "15",
        POLL_SECONDS => "300",
        P2PRELAY => "default",
        _ => "",
    }
}

#[derive(Clone, Copy)]
pub struct Config<'a>(&'a Connection);

impl<'a> Config<'a> {
    pub fn new(conn: &'a Connection) -> Self {
        Self(conn)
    }

    /// The stored value, or the key's default.
    pub fn get(&self, key: &str) -> Result<String> {
        let stored = self
            .0
            .prepare_cached("SELECT value FROM config WHERE key=?1")?
            .query_row([key], |r| r.get::<_, Option<String>>(0))
            .optional()?;
        Ok(stored.flatten().unwrap_or_else(|| default_for(key).to_owned()))
    }

    /// 0 for anything that is not a number, as for a key without a default.
    pub fn get_int(&self, key: &str) -> Result<i64> {
        Ok(self.get(key)?.trim().parse().unwrap_or(0))
    }

    pub fn get_bool(&self, key: &str) -> Result<bool> {
        Ok(self.get_int(key)? != 0)
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.0
            .prepare_cached(
                "INSERT INTO config(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            )?
            .execute([key, value])?;
        Ok(())
    }

    pub fn set_int(&self, key: &str, value: i64) -> Result<()> {
        self.set(key, &value.to_string())
    }

    pub fn is_set(&self, key: &str) -> Result<bool> {
        Ok(self.0.prepare_cached("SELECT 1 FROM config WHERE key=?1")?.exists([key])?)
    }
}
