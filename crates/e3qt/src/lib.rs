// SPDX-License-Identifier: MPL-2.0
//! What the QML app sees of the engine (ADR 0026): the objects its pages
//! bind to, and the words for what the engine reports (ADR 0030).
//!
//! The engine lives on the GUI thread (`session`). Reading the database happens
//! there; anything that waits runs on tokio's threads and comes back through
//! the object's `CxxQtThread`.

#[macro_use]
mod text;
#[macro_use]
mod value;

pub mod backups;
pub mod composer;
pub mod locale;
mod log;
pub mod mail_app;
pub mod message_list;
pub mod qobjects;
pub mod session;
pub mod setup;
pub mod shim;
pub mod sign_in;
pub mod start;
pub mod words;

#[cfg(test)]
mod tests;
