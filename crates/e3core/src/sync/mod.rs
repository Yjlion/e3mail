// SPDX-License-Identifier: MPL-2.0
//! Several devices, one mailbox (ADRs 0010, 0013). Each device's changes are
//! ops in its log; here they are exchanged and replayed. Nothing in this
//! module but the transport does any I/O beyond the mailbox itself.

mod apply;
pub mod by_mail;
pub mod devices;
pub mod node;
mod session;
#[cfg(test)]
mod tests;

pub(crate) use apply::replay_for;
pub use apply::{Applied, Versions, apply, missing, versions};
pub use session::{Action, Reaction, Session, blob};
