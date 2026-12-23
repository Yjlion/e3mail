// SPDX-License-Identifier: MPL-2.0
//! The e3mail engine (ADR 0026). No UI and no translated text: results and
//! errors are typed, and the app puts them into words (ADR 0030).

#[cfg(target_os = "android")]
pub mod android;
pub mod backup;
pub mod crypto;
pub mod engine;
pub mod mail;
pub mod mime;
pub mod net;
pub mod store;
pub mod sync;
pub mod util;
