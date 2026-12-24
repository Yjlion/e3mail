// SPDX-License-Identifier: MPL-2.0
//! Servers in memory for tests, on 127.0.0.1. They run as tasks on the
//! test's runtime and end with it, or when dropped.
//!
//! This crate does not know e3core, so that e3core's own tests can use it.

mod cloud;
mod mail;
mod oauth;

pub use cloud::FakeCloud;
pub use mail::{Envelope, FakeMailServer, Switches};
pub use oauth::FakeOAuthServer;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

fn b64(bytes: impl AsRef<[u8]>) -> String {
    STANDARD.encode(bytes)
}

fn unb64(text: &[u8]) -> Vec<u8> {
    STANDARD.decode(text.trim_ascii()).unwrap_or_default()
}
