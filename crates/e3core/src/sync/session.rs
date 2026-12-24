// SPDX-License-Identifier: MPL-2.0
//! Keeps two connected devices in step. On connecting, each says which ops
//! it holds; each sends what the other lacks, and passes on ops of devices
//! the other cannot reach. Messages stored there and not here are fetched as
//! they were received, and stored through the ordinary receive path.
//!
//! No I/O: what arrives goes in, what to send comes out. The transport has
//! already made sure who is speaking.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::apply::wanted;
use super::{Versions, apply, devices, missing, versions};
use crate::mail::mailbox::Query;
use crate::mail::{Mailbox, Result, import, ingest};
use crate::store::Op;
use crate::util::now_ms;

const WIRE_VERSION: u32 = 1;
pub(super) const BATCH: usize = 500;

#[derive(Serialize, Deserialize)]
struct Envelope {
    v: u32,
    #[serde(flatten)]
    message: Message,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Message {
    /// What this device holds; the other answers with what it lacks.
    Hello {
        have: Versions,
    },
    Ops {
        ops: Vec<Op>,
    },
    /// The answer to ops: what this device holds now.
    Have {
        have: Versions,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Send {
        device: String,
        message: Vec<u8>,
    },
    /// Ask a device for a blob; `Session::stored` takes the answer.
    Fetch {
        device: String,
        blob: String,
    },
}

/// What came of an event.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reaction {
    pub actions: Vec<Action>,
    /// The mailbox changed, because of another device.
    pub changed: bool,
}

/// This device's side of its connections to the others.
#[derive(Default)]
pub struct Session {
    /// For each connected device, what it holds once it has read what was
    /// sent; None until it has said.
    peers: HashMap<String, Option<Versions>>,
}

/// A blob another device asked for. None if it is not here, or the device is
/// not one of ours.
pub fn blob(m: &Mailbox, device: &str, name: &str) -> Result<Option<Vec<u8>>> {
    Ok(if devices::is_paired(&m.db, device)? { m.blobs.get(name) } else { None })
}

impl Session {
    pub fn is_connected(&self, device: &str) -> bool {
        self.peers.contains_key(device)
    }

    pub fn connected(&self) -> impl Iterator<Item = &str> {
        self.peers.keys().map(String::as_str)
    }

    pub fn connect(&mut self, m: &Mailbox, device: &str) -> Result<Reaction> {
        let mut out = Reaction::default();
        if !devices::is_paired(&m.db, device)? {
            tracing::warn!(device, "ignoring a device that is not paired");
            return Ok(out);
        }
        self.peers.insert(device.to_owned(), None);
        hello(m, device, &mut out)?;
        out.actions.extend(wanted(&m.db)?.into_iter().map(|blob| Action::Fetch { device: device.to_owned(), blob }));
        Ok(out)
    }

    pub fn disconnect(&mut self, device: &str) {
        self.peers.remove(device);
    }

    /// Sends the connected devices what they lack. For after a change here.
    pub fn push(&mut self, m: &Mailbox) -> Result<Reaction> {
        let mut out = Reaction::default();
        let peers: Vec<String> = self.peers.keys().cloned().collect();
        for device in peers {
            self.send_missing(m, &device, &mut out)?;
        }
        Ok(out)
    }

    pub fn receive(&mut self, m: &mut Mailbox, device: &str, bytes: &[u8]) -> Result<Reaction> {
        let mut out = Reaction::default();
        // Unpaired meanwhile, perhaps.
        if !self.is_connected(device) || !devices::is_paired(&m.db, device)? {
            return Ok(out);
        }
        let message = match serde_json::from_slice::<Envelope>(bytes) {
            Ok(Envelope { v: WIRE_VERSION, message }) => message,
            Ok(Envelope { v, .. }) => {
                tracing::warn!(device, v, "ignoring a sync message of another version");
                return Ok(out);
            }
            Err(e) => {
                tracing::warn!(device, "ignoring a sync message: {e}");
                return Ok(out);
            }
        };
        match message {
            Message::Hello { have } => {
                m.write(|w| devices::set_holds(w, device, &have))?;
                self.peers.insert(device.to_owned(), Some(have));
                self.send_missing(m, device, &mut out)?;
            }
            // Only for the record: more may be on its way to it already.
            Message::Have { have } => m.write(|w| devices::set_holds(w, device, &have))?,
            Message::Ops { ops } => self.take(m, device, &ops, &mut out)?,
        }
        Ok(out)
    }

    /// Takes a blob that was asked for: a whole message.
    pub fn stored(&mut self, m: &mut Mailbox, device: &str, name: &str, data: &[u8]) -> Result<Reaction> {
        let mut out = Reaction::default();
        if !self.is_connected(device) {
            return Ok(out);
        }
        if hex::encode(Sha256::digest(data)) != name {
            tracing::warn!(device, "discarding a blob that is not what its name says");
            return Ok(out);
        }
        out.changed = store(m, name, data)?;
        Ok(out)
    }

    fn take(&mut self, m: &mut Mailbox, device: &str, ops: &[Op], out: &mut Reaction) -> Result<()> {
        let applied = m.write(|w| {
            w.run("UPDATE devices SET last_seen=?1 WHERE id=?2", (now_ms(), device))?;
            apply(w, ops)
        })?;
        // The sender holds what it sent.
        if let Some(Some(have)) = self.peers.get_mut(device) {
            for o in ops {
                let last = have.entry(o.device.clone()).or_default();
                *last = (*last).max(o.seq);
            }
        }
        out.changed = applied.changed;
        for name in applied.wanted {
            match m.blobs.get(&name) {
                Some(data) => out.changed |= store(m, &name, &data)?,
                None => out.actions.push(Action::Fetch { device: device.to_owned(), blob: name }),
            }
        }
        if applied.gap {
            hello(m, device, out)?; // again, from where we are
        } else {
            send(device, Message::Have { have: versions(&m.db)? }, out)?;
        }
        if applied.accepted > 0 {
            // News for the others.
            let others: Vec<String> = self.peers.keys().filter(|p| *p != device).cloned().collect();
            for other in others {
                self.send_missing(m, &other, out)?;
            }
        }
        Ok(())
    }

    fn send_missing(&mut self, m: &Mailbox, device: &str, out: &mut Reaction) -> Result<()> {
        // Until it has said what it holds, sending would only be a guess.
        let Some(Some(have)) = self.peers.get_mut(device) else { return Ok(()) };
        loop {
            let ops = missing(&m.db, have, BATCH)?;
            if ops.is_empty() {
                return Ok(());
            }
            for o in &ops {
                have.insert(o.device.clone(), o.seq);
            }
            send(device, Message::Ops { ops }, out)?;
        }
    }
}

fn hello(m: &Mailbox, device: &str, out: &mut Reaction) -> Result<()> {
    send(device, Message::Hello { have: versions(&m.db)? }, out)
}

fn send(device: &str, message: Message, out: &mut Reaction) -> Result<()> {
    let message = serde_json::to_vec(&Envelope { v: WIRE_VERSION, message }).map_err(crate::store::Error::from)?;
    out.actions.push(Action::Send { device: device.to_owned(), message });
    Ok(())
}

/// Stores a message another device has, as that device got it: from the
/// server, or from a file. True if it is new here.
fn store(m: &mut Mailbox, name: &str, raw: &[u8]) -> Result<bool> {
    let imported = m.db.has(
        "SELECT 1 FROM ops WHERE kind='msg.add' AND payload ->> '$.raw' = ?1 AND payload ->> '$.imported'",
        [name],
    )?;
    Ok(if imported { !import::from_device(m, raw)?.duplicate } else { !ingest::process(m, raw)?.duplicate })
}
