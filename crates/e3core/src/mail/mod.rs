// SPDX-License-Identifier: MPL-2.0
//! What e3mail knows about mail: receiving, writing, sorting and searching
//! it, and the people and dates in it.

pub mod calendar_layout;
pub mod contacts_csv;
mod contentline;
pub mod ical;
pub mod structured;
pub mod types;
pub mod vcard;
mod zones;

pub use types::*;
