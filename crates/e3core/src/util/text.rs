// SPDX-License-Identifier: MPL-2.0
//! Making text from strangers safe to show on one line, or as a paragraph.

use crate::mime::simplified;

/// Invisible marks (Unicode category Cf): bidi overrides, zero-width
/// characters, tags. They can make a line read as something it is not.
fn is_format(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E | 0x200B..=0x200F
        | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD
        | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

fn visible(c: char) -> Option<char> {
    if c.is_whitespace() {
        Some(' ')
    } else if c.is_control() || is_format(c) {
        None
    } else {
        Some(c)
    }
}

/// One line of plain text of at most `limit` characters.
pub fn one_line(s: &str, limit: usize) -> String {
    simplified(&s.chars().filter_map(visible).take(limit).collect::<String>())
}

/// Plain text of at most `limit` characters that keeps its paragraphs, but
/// not runs of blank lines.
pub fn paragraphs(s: &str, limit: usize) -> String {
    let text: String = s
        .chars()
        .filter_map(|c| if c == '\n' { Some(c) } else { visible(c).filter(|_| c != '\r') })
        .take(limit)
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invisible_characters_go_and_paragraphs_stay() {
        assert_eq!(one_line(" a\u{202e}b\u{7}\t c\r\nd ", 100), "ab c d");
        assert_eq!(one_line(&"x".repeat(500), 200).len(), 200);
        assert_eq!(paragraphs("a \r\n\r\n\n\n b\nc\u{200b}\n\n", 100), "a\n\nb\nc");
    }
}
