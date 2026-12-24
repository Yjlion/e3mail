// SPDX-License-Identifier: MPL-2.0
//! What e3mail knows about mail: receiving, writing, sorting and searching
//! it, and the people and dates in it.

pub mod calendar;
pub mod calendar_layout;
pub mod compose;
pub mod contacts;
pub mod contacts_csv;
mod contentline;
pub mod export;
pub mod ical;
pub mod import;
pub mod ingest;
pub mod keyring;
pub(crate) mod mailbox;
pub mod organize;
pub mod policy;
pub mod preferences;
mod receipts;
pub mod search;
pub mod securejoin;
pub mod signatures;
pub mod structured;
#[cfg(test)]
pub(crate) mod tests;
mod threading;
pub mod types;
pub mod vcard;
mod words;
pub mod zones;

pub use mailbox::{Error, Mailbox, Result, Write};
pub use types::*;
pub use words::{Invite, InviteText, Words};
