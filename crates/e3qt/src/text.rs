// SPDX-License-Identifier: MPL-2.0
//! Translated text. lupdate cannot read Rust, so scripts/rust-strings.py
//! collects these macros' strings into a C++ file for it: context and text
//! must be literals.

use std::fmt::Display;

use crate::shim::ffi;

/// `n` below 0: not counted.
pub fn translate(context: &str, text: &str, n: i32) -> String {
    ffi::translate(context, text, n).to_string()
}

/// Puts the arguments in for %1 to %9, once: what looks like a placeholder in
/// an argument stays as it is.
pub fn fill(text: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        let digit = rest[at + 1..].chars().next().and_then(|c| c.to_digit(10));
        let arg = digit.and_then(|d| (d as usize).checked_sub(1)).and_then(|i| args.get(i));
        rest = if let Some(arg) = arg {
            out += &arg.to_string();
            &rest[at + 2..]
        } else {
            out.push('%');
            &rest[at + 1..]
        };
    }
    out + rest
}

/// `tr!("MailApp", "Blocked %1.", addr)`
#[macro_export]
macro_rules! tr {
    ($context:literal, $text:literal $(, $arg:expr)* $(,)?) => {
        $crate::text::fill(&$crate::text::translate($context, $text, -1), &[$(&$arg as &dyn std::fmt::Display),*])
    };
}

/// The same with a count for %n: `trn!("MailApp", "%n day(s)", days)`
#[macro_export]
macro_rules! trn {
    ($context:literal, $text:literal, $n:expr $(, $arg:expr)* $(,)?) => {
        $crate::text::fill(
            &$crate::text::translate($context, $text, i32::try_from($n).unwrap_or(i32::MAX)),
            &[$(&$arg as &dyn std::fmt::Display),*],
        )
    };
}

#[cfg(test)]
mod tests {
    use super::{Display, fill};

    #[test]
    fn placeholders() {
        let args: [&dyn Display; 2] = [&"%2", &"b"];
        assert_eq!(fill("%2, %1 at 100% (%3) %", &args), "b, %2 at 100% (%3) %");
        assert_eq!(fill("…%0é%1", &args), "…%0é%2");
        assert_eq!(fill("", &[]), "");
    }
}
