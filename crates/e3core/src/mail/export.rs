// SPDX-License-Identifier: MPL-2.0
//! What leaves e3mail as a file at the person's request. Writing a file is
//! not network traffic, so ADR 0009's barriers are not involved.

use super::mailbox::{Mailbox, Query, Result};
use crate::mime::{parse, simplified, source};

/// A message's original.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Source {
    /// Exactly as received or sent.
    pub raw: Vec<u8>,
    pub encrypted: bool,
    /// The decrypted entity, when encrypted, or why it cannot be read.
    pub inner: Option<Result<Vec<u8>, String>>,
}

impl Source {
    /// A cleartext .eml of an encrypted message. None when it was not
    /// encrypted, or cannot be decrypted.
    pub fn decrypted_eml(&self) -> Option<Vec<u8>> {
        let inner = self.inner.as_ref()?.as_ref().ok()?;
        Some(source::decrypted_eml(&self.raw, inner))
    }
}

/// None when the original is not kept any more.
pub fn source(m: &Mailbox, id: i64) -> Result<Option<Source>> {
    let blob: Option<Option<String>> = m.db.one("SELECT raw_blob FROM messages WHERE id=?1", [id])?;
    let Some(raw) = blob.flatten().and_then(|b| m.blobs.get(&b)) else { return Ok(None) };
    let p = parse(&raw);
    let mut inner = None;
    if p.mime_type == "multipart/encrypted" && p.children.len() >= 2 {
        inner = Some(m.pgp.decrypt(&p.children[1].body).map(|d| d.data).map_err(|e| e.to_string()));
    } else if m.db.one("SELECT encrypted FROM messages WHERE id=?1", [id])?.unwrap_or(false) {
        // Inline PGP: what was decrypted on arrival is the text.
        let text: Option<String> = m.db.one("SELECT body_text FROM messages WHERE id=?1", [id])?;
        let text = text.unwrap_or_default().replace("\r\n", "\n").replace('\n', "\r\n");
        let headers = "Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n";
        inner = Some(Ok((headers.to_owned() + &text).into_bytes()));
    }
    Ok(Some(Source { encrypted: inner.is_some(), inner, raw }))
}

/// A file name for the message, from its subject; never a path.
pub fn file_name(m: &Mailbox, id: i64, extension: &str) -> Result<String> {
    let subject: Option<String> = m.db.one("SELECT subject FROM messages WHERE id=?1", [id])?;
    Ok(safe_file_name(&subject.unwrap_or_default(), "message", extension))
}

/// `base` made safe as a file name on every system, or `fallback`.
pub fn safe_file_name(base: &str, fallback: &str, extension: &str) -> String {
    let unsafe_char = |c: char| c.is_control() || "\\/:*?\"<>|".contains(c);
    let base: String = simplified(&base.replace(unsafe_char, " ")).chars().take(80).collect();
    let base = base.trim_start_matches(['.', ' ']).trim_end();
    // Names Windows keeps for devices, whatever follows the first dot.
    let stem = base.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || stem.strip_prefix("COM").or(stem.strip_prefix("LPT")).is_some_and(|n| n.len() == 1 && n != "0");
    let prefix = if device { "_" } else { "" };
    format!("{prefix}{}.{extension}", if base.is_empty() { fallback } else { base })
}
