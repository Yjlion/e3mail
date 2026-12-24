// SPDX-License-Identifier: MPL-2.0
//! Reading and writing mail as bytes. Parsing never fails: malformed input
//! yields the best reading it can, because the alternative is losing
//! someone's mail.

pub mod builder;
pub mod encoding;
pub mod headers;
pub mod html;
mod markup;
mod part;
pub mod source;

pub use builder::{Attachment, OutgoingMail};
pub use headers::{Address, HeaderList};
pub use part::{Part, parse, split_header_body};

/// Collapses runs of whitespace to one space and trims both ends.
pub(crate) fn simplified(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}
