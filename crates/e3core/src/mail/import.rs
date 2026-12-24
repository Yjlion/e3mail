// SPDX-License-Identifier: MPL-2.0
//! Old mail from files: a single message (.eml) or an mbox of any size.

use std::io::{self, BufRead};

use super::ingest::{self, Arrival};
use super::mailbox::{Mailbox, Result};
use super::{Tag, organize, search};
use crate::mime::{HeaderList, split_header_body};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Imported {
    pub added: usize,
    /// Already here, or purged before.
    pub duplicates: usize,
    /// Not mail.
    pub skipped: usize,
}

/// The messages in a file, one at a time.
pub struct Messages<R> {
    input: R,
    line: Vec<u8>,
    mbox: Option<bool>,
    done: bool,
}

pub fn messages<R: BufRead>(input: R) -> Messages<R> {
    Messages { input, line: Vec::new(), mbox: None, done: false }
}

impl<R: BufRead> Messages<R> {
    fn next_message(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut out = Vec::new();
        let mut after_blank = false;
        while !self.done {
            self.line.clear();
            if self.input.read_until(b'\n', &mut self.line)? == 0 {
                self.done = true;
                break;
            }
            let separator = self.line.starts_with(b"From ");
            // An mbox begins with a separator; a single message never does.
            let first = self.mbox.is_none();
            let mbox = *self.mbox.get_or_insert(separator);
            if mbox && separator && (first || after_blank) {
                if first {
                    continue;
                }
                // The empty line before a separator belongs to it.
                let end = out.strip_suffix(b"\r\n").or(out.strip_suffix(b"\n")).map_or(out.len(), <[u8]>::len);
                out.truncate(end);
                return Ok(Some(out));
            }
            after_blank = self.line.trim_ascii().is_empty();
            // ">From " was "From " before it was put in an mbox.
            let quotes = self.line.iter().take_while(|c| **c == b'>').count();
            let quoted = mbox && quotes > 0 && self.line[quotes..].starts_with(b"From ");
            out.extend_from_slice(&self.line[usize::from(quoted)..]);
        }
        Ok(Some(out).filter(|m| !m.is_empty()))
    }
}

impl<R: BufRead> Iterator for Messages<R> {
    type Item = io::Result<Vec<u8>>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_message().inspect_err(|_| self.done = true).transpose()
    }
}

fn is_mail(raw: &[u8]) -> bool {
    let headers = HeaderList::parse(split_header_body(raw).0);
    headers.has("From") && ["Date", "Message-ID", "Subject", "To", "Received"].iter().any(|n| headers.has(n))
}

/// Takes one old message in, read and archived. None if it is not mail.
pub fn message(m: &mut Mailbox, raw: &[u8]) -> Result<Option<ingest::Outcome>> {
    if !is_mail(raw) {
        return Ok(None);
    }
    let out = ingest::take(m, raw, Arrival::Imported)?;
    if let Some(id) = out.id.filter(|_| !out.duplicate && !out.hidden) {
        // What we sent ourselves is in Sent; only the rest would fill the Inbox.
        m.write(|w| if search::is_in(w, id, Tag::Inbox)? { organize::archive(w, id, true) } else { Ok(()) })?;
    }
    Ok(Some(out))
}

/// Takes in a message another device imported. That it is archived comes as an
/// op of its own.
pub(crate) fn from_device(m: &mut Mailbox, raw: &[u8]) -> Result<ingest::Outcome> {
    ingest::take(m, raw, Arrival::Imported)
}

/// Takes in every message of a file. What came before an error stays.
pub fn file(m: &mut Mailbox, input: impl BufRead) -> Result<Imported, ImportError> {
    let mut r = Imported::default();
    for raw in messages(input) {
        match message(m, &raw?)? {
            None => r.skipped += 1,
            Some(out) if out.duplicate => r.duplicates += 1,
            Some(_) => r.added += 1,
        }
    }
    Ok(r)
}

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("the file cannot be read: {0}")]
    File(#[from] io::Error),
    #[error(transparent)]
    Mail(#[from] super::Error),
}
