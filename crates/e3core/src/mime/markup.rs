// SPDX-License-Identifier: MPL-2.0
//! HTML as a balanced sequence of opens, texts and closes.
//!
//! The tokenizer is html5ever's, so tags, attributes and entities are read as
//! a browser reads them. The nesting is ours: a conforming tree builder walks
//! its whole stack of open elements for every tag, which let one message of
//! nested divs hang the app for a minute, and it repairs far more than mail
//! needs. Nothing here has to be right for safety, since the sanitizer
//! writes out only what it knows, whatever the nesting.

use std::cell::{Cell, RefCell};

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{BufferQueue, Tag, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};

/// Tags nested deeper than this are ignored, keeping their text. Browsers
/// stop at 512; mail that means it stays far below.
const MAX_OPEN: usize = 256;

/// Attributes past this many are ignored. The tokenizer compares each with
/// all before it, so one tag with 100,000 of them took ten seconds.
const MAX_ATTRS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    attrs: Vec<(String, StrTendril)>,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs().find(|(n, _)| *n == name).map(|(_, v)| v)
    }

    pub fn attrs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.attrs.iter().map(|(n, v)| (n.as_str(), &**v))
    }
}

/// Every `Open` has its `Close`, properly nested; `Close` holds the index of
/// the `Open`. Elements that cannot have content are closed at once.
#[derive(Debug)]
pub enum Event {
    Open(Element),
    Text(StrTendril),
    Close(usize),
}

fn is_void(tag: &str) -> bool {
    matches!(
        tag,
        "area"
            | "base"
            | "basefont"
            | "bgsound"
            | "br"
            | "col"
            | "embed"
            | "frame"
            | "hr"
            | "img"
            | "input"
            | "keygen"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Carried over when the block around it ends first, as in `<p><b>x</p>y`.
fn is_formatting(tag: &str) -> bool {
    matches!(tag, "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "code" | "tt" | "small" | "big")
}

fn closes_paragraph(tag: &str) -> bool {
    super::html::is_block(tag) || matches!(tag, "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

fn is_heading(tag: &str) -> bool {
    matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

fn is_table_part(tag: &str) -> bool {
    matches!(tag, "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "caption" | "colgroup" | "col")
}

/// What a tag inside may not close: a cell's content cannot end the cell.
const CELL: &[&str] = &["table", "td", "th", "caption"];

/// Elements whose content is text to the tokenizer, not markup.
fn raw_text(tag: &str) -> Option<RawKind> {
    match tag {
        // Scripts too: their own rules only matter to something that runs them.
        "script" | "style" | "iframe" | "noscript" | "noembed" | "noframes" | "xmp" => Some(RawKind::Rawtext),
        "title" | "textarea" => Some(RawKind::Rcdata),
        _ => None,
    }
}

struct Open {
    event: usize,
    name: String,
}

#[derive(Default)]
struct Builder {
    events: Vec<Event>,
    open: Vec<Open>,
}

impl Builder {
    /// The innermost open element that matches, not looking past a barrier.
    fn find(&self, matches: impl Fn(&str) -> bool, barrier: &[&str]) -> Option<usize> {
        for (i, open) in self.open.iter().enumerate().rev() {
            if matches(&open.name) {
                return Some(i);
            }
            if barrier.contains(&open.name.as_str()) {
                break;
            }
        }
        None
    }

    fn push(&mut self, element: Element) {
        if self.open.len() < MAX_OPEN {
            self.open.push(Open { event: self.events.len(), name: element.name.clone() });
            self.events.push(Event::Open(element));
        }
    }

    /// Closes the open element at `at` and everything in it. Returns the
    /// formatting inside it that was cut short, each kind once.
    fn close(&mut self, at: usize) -> Vec<String> {
        let mut cut = Vec::new();
        while self.open.len() > at {
            let Some(open) = self.open.pop() else { break };
            self.events.push(Event::Close(open.event));
            if self.open.len() > at && is_formatting(&open.name) && !cut.contains(&open.name) {
                cut.push(open.name);
            }
        }
        cut
    }

    fn reopen(&mut self, formatting: Vec<String>) {
        for name in formatting {
            self.push(Element { name, attrs: Vec::new() });
        }
    }

    fn start(&mut self, element: Element, self_closing: bool) {
        let name = element.name.as_str();
        let mut carried = Vec::new();
        if closes_paragraph(name)
            && let Some(at) = self.find(|n| n == "p", CELL)
        {
            carried = self.close(at);
        }
        let ends = match name {
            "li" => self.find(|n| n == "li", &["ul", "ol", "table", "td", "th"]),
            "dt" | "dd" => self.find(|n| n == "dt" || n == "dd", &["dl", "table", "td", "th"]),
            "a" => self.find(|n| n == "a", CELL),
            "td" | "th" | "caption" => self.find(|n| matches!(n, "td" | "th" | "caption"), &["table"]),
            "tr" => self.find(|n| matches!(n, "tr" | "caption"), &["table"]),
            "thead" | "tbody" | "tfoot" => {
                // The outermost of these in this table, so the rows go too.
                let table = self.find(|n| n == "table", &[]);
                table.map(|t| t + 1).filter(|&i| i < self.open.len())
            }
            _ => None,
        };
        if let Some(at) = ends {
            let cut = self.close(at);
            if !is_table_part(name) {
                carried.extend(cut.into_iter().filter(|c| !carried.contains(c)).collect::<Vec<_>>());
            }
        }
        if is_table_part(name) {
            if self.find(|n| n == "table", &[]).is_none() {
                return; // stray, as in a fragment cut from a table
            }
            if matches!(name, "td" | "th") && self.find(|n| n == "tr", &["table"]).is_none() {
                self.push(Element { name: "tr".into(), attrs: Vec::new() });
            }
        }
        if is_void(name) || (self_closing && matches!(name, "svg" | "math")) {
            let event = self.events.len();
            self.events.push(Event::Open(element));
            self.events.push(Event::Close(event));
        } else {
            self.push(element);
        }
        self.reopen(carried);
    }

    fn end(&mut self, name: &str) {
        let at = match name {
            // Mail joined from several documents goes on after these.
            "html" | "body" => None,
            "br" => {
                return self.start(Element { name: "br".into(), attrs: Vec::new() }, false);
            }
            "table" => self.find(|n| n == "table", &[]),
            n if is_heading(n) => self.find(is_heading, CELL),
            n if is_table_part(n) => self.find(|o| o == n, &["table"]),
            n => self.find(|o| o == n, CELL),
        };
        if let Some(at) = at {
            let cut = self.close(at);
            if name != "table" && !is_table_part(name) {
                self.reopen(cut);
            }
        }
    }

    fn text(&mut self, text: StrTendril) {
        // Between the parts of a table or document, space is only layout.
        let layout =
            self.open.last().is_none_or(|o| {
                matches!(o.name.as_str(), "html" | "head" | "table" | "thead" | "tbody" | "tfoot" | "tr")
            }) && (!self.open.is_empty() || self.events.is_empty());
        if !(layout && text.bytes().all(|c| c.is_ascii_whitespace())) {
            self.events.push(Event::Text(text));
        }
    }
}

#[derive(Default)]
struct Sink {
    builder: RefCell<Builder>,
    /// The element whose raw text is being read.
    raw: RefCell<Option<String>>,
    /// Comments and doctypes seen.
    asides: Cell<usize>,
}

impl TokenSink for Sink {
    type Handle = ();

    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let mut builder = self.builder.borrow_mut();
        match token {
            Token::CharacterTokens(text) => builder.text(text),
            Token::CommentToken(_) | Token::DoctypeToken(_) => self.asides.set(self.asides.get() + 1),
            Token::TagToken(Tag { kind: TagKind::EndTag, name, .. }) => {
                self.raw.take();
                builder.end(&name);
            }
            Token::TagToken(tag) => {
                let name = tag.name.to_string();
                // Within SVG these can close themselves; in HTML they cannot.
                let empty = tag.self_closing && builder.find(|n| matches!(n, "svg" | "math"), &[]).is_some();
                let raw = raw_text(&name).filter(|_| !empty);
                self.raw.replace(raw.map(|_| name.clone()));
                let attrs = tag.attrs.into_iter().map(|a| (a.name.local.to_string(), a.value)).collect();
                builder.start(Element { name, attrs }, tag.self_closing);
                if let Some(kind) = raw {
                    return TokenSinkResult::RawData(kind);
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

/// Where the tag starting at the front of `s` ends, and where its attributes
/// become too many, if they do. Follows the attribute states of the HTML
/// standard, as the tokenizer does.
fn measure_tag(s: &[u8]) -> (usize, Option<usize>) {
    let space = |c: &u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c');
    // The first position from `from` whose byte satisfies `stop`.
    let until = |from: usize, stop: &dyn Fn(&u8) -> bool| {
        s.get(from..).and_then(|rest| rest.iter().position(stop)).map_or(s.len(), |n| from + n)
    };
    let mut i = until(2, &|c| space(c) || matches!(c, b'/' | b'>'));
    let mut count = 0;
    let mut cut = None;
    loop {
        i = until(i, &|c| !space(c) && *c != b'/');
        match s.get(i) {
            None => return (s.len(), cut),
            Some(b'>') => return (i + 1, cut),
            Some(_) => {}
        }
        count += 1;
        if count > MAX_ATTRS && cut.is_none() {
            cut = Some(i);
        }
        // A name may start with '=', though not go on with one.
        i = until(i + 1, &|c| space(c) || matches!(c, b'/' | b'>' | b'='));
        let equals = until(i, &|c| !space(c));
        if s.get(equals) != Some(&b'=') {
            continue;
        }
        i = until(equals + 1, &|c| !space(c));
        i = match s.get(i) {
            Some(&quote @ (b'"' | b'\'')) => (until(i + 1, &|c| *c == quote) + 1).min(s.len()),
            _ => until(i, &|c| space(c) || *c == b'>'),
        };
    }
}

/// Whether `s` starts a tag in the tokenizer's present state.
fn starts_tag(s: &[u8], raw: Option<&str>) -> bool {
    match raw {
        None => s.strip_prefix(b"</").or(s.strip_prefix(b"<")).and_then(<[u8]>::first),
        // Only its own end tag ends raw text.
        Some(name) => s
            .strip_prefix(b"</")
            .and_then(|s| s.split_at_checked(name.len()))
            .filter(|(n, rest)| {
                let ends = matches!(rest.first(), Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>'));
                ends && n.eq_ignore_ascii_case(name.as_bytes())
            })
            .and_then(|(n, _)| n.first()),
    }
    .is_some_and(u8::is_ascii_alphabetic)
}

pub fn parse(html: &str) -> Vec<Event> {
    let input = BufferQueue::default();
    let tokenizer = Tokenizer::new(Sink::default(), Default::default());
    let feed = |piece: &str| {
        input.push_back(StrTendril::from(piece));
        // It only stops early to run a script, which the sink never asks for.
        let _ = tokenizer.feed(&input);
    };
    // Fed from one '<' to the next, so what each one means is known.
    let mut rest = html;
    while let Some(at) = memchr::memchr(b'<', rest.as_bytes()) {
        feed(&rest[..at]);
        rest = &rest[at..];
        let sink = &tokenizer.sink;
        if starts_tag(rest.as_bytes(), sink.raw.borrow().as_deref()) {
            // Both positions are next to ASCII, so on character boundaries.
            let (end, cut) = measure_tag(rest.as_bytes());
            match cut {
                Some(cut) => {
                    feed(&rest[..cut]);
                    feed(">");
                }
                None => feed(&rest[..end]),
            }
            rest = &rest[end..];
        } else if sink.raw.borrow().is_none() && rest[1..].starts_with(['!', '?', '/']) {
            // A comment or the like: any '<' in it is part of it.
            let seen = sink.asides.get();
            while sink.asides.get() == seen && !rest.is_empty() {
                let next = memchr::memchr(b'<', &rest.as_bytes()[1..]).map_or(rest.len(), |n| n + 1);
                feed(&rest[..next]);
                rest = &rest[next..];
            }
        } else {
            feed("<");
            rest = &rest[1..];
        }
    }
    feed(rest);
    tokenizer.end();
    let mut builder = tokenizer.sink.builder.into_inner();
    builder.close(0);
    builder.events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(html: &str) -> String {
        let events = parse(html);
        let mut out = String::new();
        for event in &events {
            match event {
                Event::Open(el) => out += &format!("<{}>", el.name),
                Event::Text(text) => out += text,
                Event::Close(at) => {
                    let Event::Open(el) = &events[*at] else { panic!("{at} is not an open") };
                    if !is_void(&el.name) {
                        out += &format!("</{}>", el.name);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn nesting_is_repaired() {
        for (html, expected) in [
            ("<p>a<p>b", "<p>a</p><p>b</p>"),
            ("<ul><li>a<ul><li>b</ul><li>c</ul>d", "<ul><li>a<ul><li>b</li></ul></li><li>c</li></ul>d"),
            ("<dl><dt>a<dd>b<dt>c</dl>", "<dl><dt>a</dt><dd>b</dd><dt>c</dt></dl>"),
            ("<b>a<i>b</b>c</i>d", "<b>a<i>b</i></b><i>c</i>d"),
            ("<p><b>a</p>b</b>c", "<p><b>a</b></p><b>b</b>c"),
            ("<p><b>a<div>b</div></b>c", "<p><b>a</b></p><div><b>b</b></div><b></b>c"),
            ("<a>x<a>y</a>z", "<a>x</a><a>y</a>z"),
            ("x</div></p></td>y<br></br>", "xy<br><br>"),
            ("<body>a</body></html> b", "<body>a b</body>"),
            ("<h1>a</h2>b", "<h1>a</h1>b"),
        ] {
            assert_eq!(outline(html), expected, "{html}");
        }
    }

    #[test]
    fn tables_are_repaired() {
        for (html, expected) in [
            (
                "<table> <tr> <td>a<td><p>b<tr><th>c</table>d",
                "<table><tr><td>a</td><td><p>b</p></td></tr><tr><th>c</th></tr></table>d",
            ),
            (
                "<table><thead><tr><td>a<tbody><tr><td>b</table>",
                "<table><thead><tr><td>a</td></tr></thead><tbody><tr><td>b</td></tr></tbody></table>",
            ),
            ("<table><td>a</table>", "<table><tr><td>a</td></tr></table>"),
            ("<tr><td>stray</td></tr>", "stray"),
            // What is in a cell cannot end the cell, nor what is around it.
            ("<div><table><tr><td>a</div>b</table>c</div>", "<div><table><tr><td>ab</td></tr></table>c</div>"),
            (
                "<table><tr><td><table><tr><td>a</table>b<td>c</table>",
                "<table><tr><td><table><tr><td>a</td></tr></table>b</td><td>c</td></tr></table>",
            ),
        ] {
            assert_eq!(outline(html), expected, "{html}");
        }
    }

    #[test]
    fn raw_text_is_not_markup() {
        assert_eq!(outline("<style>a<b></style>c"), "<style>a<b></style>c");
        assert_eq!(outline("<svg><title/></svg>c"), "<svg><title></title></svg>c");
        assert_eq!(outline("<svg/>c"), "<svg></svg>c");
    }

    /// Feeding it in pieces, and measuring tags, must read what the
    /// tokenizer alone would.
    #[test]
    fn pieces_change_nothing() {
        for (html, expected) in [
            ("a < b <3 </ c>d", "a < b <3 d"),
            ("<!-- <p a=\"--><i>x</i>", "<i>x</i>"),
            ("<!DOCTYPE html \"<\"><i>x</i>", "<i>x</i>"),
            ("<!--><i>x</i><?php <a ?><b>y</b>", "<i>x</i><b>y</b>"),
            ("</><i>x</i>", "<i>x</i>"),
            ("<style></p a=\"</style ><i>x</i>", "<style></p a=\"</style><i>x</i>"),
            ("<i =a=\">\" b='>' c=>x</i>", "<i>x</i>"),
            ("<i a = \"é>\"/b=c/>é</i>", "<i>é</i>"),
            ("<i a=\"b", ""),
            ("x<", "x<"),
            ("x&lt<i>&amp</i>", "x<<i>&</i>"),
        ] {
            assert_eq!(outline(html), expected, "{html}");
        }
    }

    #[test]
    fn surplus_attributes_are_ignored() {
        let attrs: String = (0..1000).map(|i| format!("a{i}=\">é\" ")).collect();
        // Nor can the count be thrown off by what is not a tag.
        for before in ["", "<!-- <p b=\"-->", "<style></p b=\"</style>", "<script><!--<script></script b=\"\">"] {
            let events = parse(&format!("{before}<p {attrs}>x</p>y"));
            let p = events.iter().find_map(|e| match e {
                Event::Open(el) if el.name == "p" => Some(el.attrs().count()),
                _ => None,
            });
            assert_eq!(p, Some(MAX_ATTRS), "{before}");
            assert!(matches!(events.last(), Some(Event::Text(t)) if &**t == "y"));
        }
    }

    /// The largest message anyone would open must not hang the app, however
    /// it is built. The bound is generous, for slow machines and debug builds.
    #[test]
    fn hostile_input_takes_linear_time() {
        let many = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
        for (what, html) in [
            ("nested", "<div>".repeat(100_000)),
            ("nested and closed", "<div>".repeat(50_000) + &"</div>".repeat(50_000)),
            ("carried", "<b><i><u><s><code><small><big>".to_owned() + &"</p><p>".repeat(100_000)),
            ("distinct formatting", many(50_000, &|i| format!("<p><font size={i}></p>x"))),
            ("tables", "<table>".repeat(100_000)),
            ("attributes", format!("<p {}>", many(100_000, &|i| format!("a{i} ")))),
            ("attributes after a decoy", format!("<!--<p a=\"--><p {}>", many(100_000, &|i| format!("a{i} ")))),
            ("one long value", format!("<img src=\"{}\">", "a/b ".repeat(250_000))),
            ("open comment", "<!--".to_owned() + &"<p a ".repeat(200_000)),
            ("entities", "&".repeat(1_000_000)),
            ("unclosed", "<".repeat(1_000_000)),
        ] {
            let start = std::time::Instant::now();
            let events = parse(&html).len();
            let took = start.elapsed();
            assert!(took.as_secs() < 20, "{what}: {events} events took {took:?}");
        }
    }
}
