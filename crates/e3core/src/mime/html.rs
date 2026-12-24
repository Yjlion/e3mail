// SPDX-License-Identifier: MPL-2.0
//! HTML mail, made safe to show and readable as text.
//!
//! The first of two barriers between a message and the network (ADR 0009;
//! the second is that the app's QML engine has no network access at all). The
//! message is read into tags as a browser would read it, and only a fixed set of tags
//! and attributes is written out again; everything else is dropped, keeping
//! its text.

use std::collections::HashSet;

use url::Url;

use super::markup::{Element, Event, parse};

/// Wider inline images are scaled down to this, keeping their proportions.
const MAX_IMAGE_WIDTH: u32 = 600;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SanitizedHtml {
    pub html: String,
    /// Remote images, stylesheets and backgrounds removed.
    pub remote_blocked: usize,
    pub links_kept: usize,
}

/// Elements whose content is dropped along with them.
fn dropped_with_content(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "style"
            | "title"
            | "iframe"
            | "object"
            | "embed"
            | "applet"
            | "noscript"
            | "template"
            | "svg"
            | "math"
            | "audio"
            | "video"
            | "canvas"
            | "select"
            | "button"
            | "frameset"
            | "noframes"
            | "noembed"
    )
}

/// What an element is written as. None: only its content is.
fn map_tag(tag: &str) -> Option<&'static str> {
    macro_rules! keep {
        ($($t:literal)*; $($($from:literal)|+ => $to:literal)*) => {
            match tag {
                $($t => Some($t),)*
                $($($from)|+ => Some($to),)*
                _ => None,
            }
        };
    }
    keep! {
        "p" "br" "div" "span" "b" "i" "u" "s" "h1" "h2" "h3" "h4" "h5" "h6" "ul" "ol" "li" "blockquote" "pre" "code"
        "table" "thead" "tbody" "tfoot" "tr" "td" "th" "a" "hr" "sub" "sup" "small" "big" "dl" "dt" "dd";
        "strong" => "b"
        "em" => "i"
        "strike" | "del" => "s"
        "ins" => "u"
        "tt" | "kbd" | "samp" => "code"
        "center" | "section" | "article" | "header" | "footer" | "address" | "main" | "nav" | "aside" | "figure"
            | "figcaption" | "form" | "fieldset" => "div"
    }
}

pub(super) fn is_block(tag: &str) -> bool {
    matches!(tag, "table" | "tr" | "ul" | "ol" | "li" | "dl" | "dt" | "dd" | "hr" | "blockquote" | "pre")
        || map_tag(tag) == Some("div")
}

fn looks_remote(value: &str) -> bool {
    let v = value.trim().to_ascii_lowercase();
    ["http:", "https:", "//", "ftp:"].iter().any(|p| v.starts_with(p)) || v.contains("url(")
}

/// How many ways an element could make a renderer fetch something, whatever
/// element it is on.
fn remote_references(el: &Element) -> usize {
    let fetches = |name: &str| {
        matches!(name, "src" | "background" | "style" | "srcset" | "poster" | "data")
            || (name == "href" && el.name == "link")
    };
    el.attrs().filter(|&(name, value)| fetches(name) && looks_remote(value)).count()
}

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// The address in its canonical form if it is http(s) or mailto. What is
/// written out is what was parsed, so what is shown is what opens.
pub fn safe_href(href: &str) -> Option<String> {
    let url = Url::parse(href.trim()).ok()?;
    matches!(url.scheme(), "http" | "https" | "mailto").then(|| url.into())
}

/// Tables that only lay out. Newsletters are built from tables nested for
/// layout (role="presentation", or one table inside another), and Qt's rich
/// text sizes a nested table by its narrowest content: the text collapsed into
/// a column a few words wide. Tables of data, which do not hold other tables,
/// stay tables.
fn layout_tables(events: &[Event]) -> HashSet<usize> {
    let mut layout = HashSet::new();
    let mut open: Vec<(usize, bool)> = Vec::new();
    for (i, event) in events.iter().enumerate() {
        match event {
            Event::Open(el) if el.name == "table" => {
                if let Some((_, holds_table)) = open.last_mut() {
                    *holds_table = true;
                }
                let role = el.attr("role").unwrap_or_default().trim().to_ascii_lowercase();
                open.push((i, role == "presentation" || role == "none"));
            }
            Event::Close(at) if open.last().is_some_and(|(table, _)| table == at) => {
                if let Some((table, true)) = open.pop() {
                    layout.insert(table);
                }
            }
            _ => {}
        }
    }
    layout
}

/// Script, style and similar elements go with their content. Links survive
/// only for http, https and mailto, and the UI asks before following one.
pub fn sanitize_html(html: &str) -> SanitizedHtml {
    let events = parse(html);
    let layout = layout_tables(&events);
    let mut result = SanitizedHtml::default();
    let out = &mut result.html;
    let mut dropping = None;
    let mut closers: Vec<&'static str> = Vec::new(); // what closes each open element
    let mut tables: Vec<bool> = Vec::new(); // is layout; innermost last

    for (i, event) in events.iter().enumerate() {
        if let Some(dropped) = dropping {
            if matches!(event, Event::Close(at) if *at == dropped) {
                dropping = None;
            }
            continue;
        }
        let el = match event {
            Event::Open(el) => el,
            Event::Text(text) => {
                out.push_str(&escape_html(text));
                continue;
            }
            Event::Close(at) => {
                if matches!(&events[*at], Event::Open(el) if el.name == "table") {
                    tables.pop();
                }
                if let Some(tag) = closers.pop().filter(|t| !t.is_empty()) {
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
                continue;
            }
        };
        result.remote_blocked += remote_references(el);
        let name = el.name.as_str();
        if dropped_with_content(name) {
            dropping = Some(i);
            continue;
        }
        if name == "table" {
            tables.push(layout.contains(&i));
        }
        let closer = match (name, map_tag(name)) {
            ("img", _) => {
                write_image(out, el);
                ""
            }
            (_, None) => "",
            (_, Some(tag @ ("br" | "hr"))) => {
                out.push_str(&format!("<{tag}>"));
                ""
            }
            // It only groups rows.
            (_, Some("tbody")) => "",
            (_, Some("thead" | "tfoot")) if tables.last() == Some(&true) => "",
            (_, Some("table" | "tr" | "td" | "th")) if tables.last() == Some(&true) => {
                out.push_str("<div>");
                "div"
            }
            (_, Some("a")) => match el.attr("href").and_then(safe_href) {
                Some(href) => {
                    out.push_str(&format!("<a href=\"{}\">", escape_html(&href)));
                    result.links_kept += 1;
                    "a"
                }
                None => "",
            },
            (_, Some(tag)) => {
                out.push('<');
                out.push_str(tag);
                if matches!(tag, "td" | "th") {
                    for span in ["colspan", "rowspan"] {
                        let n = el.attr(span).and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
                        if n > 0 {
                            out.push_str(&format!(" {span}=\"{}\"", n.min(100)));
                        }
                    }
                }
                out.push('>');
                tag
            }
        };
        closers.push(closer);
    }
    result
}

/// An image carried in the message itself (multipart/related) is not remote:
/// showing it fetches nothing. The app resolves cid: to the stored part;
/// nothing else ever gets a src, and shows its description instead.
fn write_image(out: &mut String, el: &Element) {
    let alt = escape_html(el.attr("alt").unwrap_or_default().trim());
    let src = el.attr("src").unwrap_or_default().trim();
    let cid = src.split_at_checked(4).filter(|(s, id)| s.eq_ignore_ascii_case("cid:") && !id.trim().is_empty());
    let Some((_, cid)) = cid else {
        if !alt.is_empty() {
            out.push_str(&format!("[{alt}]"));
        }
        return;
    };
    out.push_str(&format!("<img src=\"cid:{}\"", escape_html(cid.trim())));
    let width = el.attr("width").unwrap_or_default().trim().trim_end_matches("px").trim().parse().unwrap_or(0);
    if width > 0 {
        out.push_str(&format!(" width=\"{}\"", MAX_IMAGE_WIDTH.min(width)));
    }
    if !alt.is_empty() {
        out.push_str(&format!(" alt=\"{alt}\""));
    }
    out.push('>');
}

/// Readable plain text from HTML: blocks become lines, list items get
/// bullets, links keep their target when it differs from the text.
pub fn html_to_text(html: &str) -> String {
    /// Ends the current line, leaving `count` line breaks after the text.
    fn newline(out: &mut String, count: usize) {
        if !out.is_empty() {
            let existing = out.len() - out.trim_end_matches('\n').len();
            (existing..count).for_each(|_| out.push('\n'));
        }
    }
    let events = parse(html);
    let mut out = String::new();
    let mut dropping = None;
    let mut pre = 0;
    let mut lists: Vec<Option<u32>> = Vec::new(); // an ordered list's counter
    let mut anchor = None; // where its text starts

    for (i, event) in events.iter().enumerate() {
        let open = matches!(event, Event::Open(_));
        if let Some(dropped) = dropping {
            if matches!(event, Event::Close(at) if *at == dropped) {
                dropping = None;
            }
            continue;
        }
        let el = match event {
            Event::Text(text) if pre > 0 => {
                out.push_str(&text.replace('\u{a0}', " "));
                continue;
            }
            Event::Text(text) => {
                for c in text.chars() {
                    if !c.is_whitespace() {
                        out.push(c);
                    } else if !out.is_empty() && !out.ends_with(['\n', ' ']) {
                        out.push(' ');
                    }
                }
                continue;
            }
            Event::Open(el) => el,
            Event::Close(at) => match &events[*at] {
                Event::Open(el) => el,
                _ => continue,
            },
        };
        match el.name.as_str() {
            tag if dropped_with_content(tag) => dropping = open.then_some(i),
            "br" if open => out.push('\n'),
            "pre" => {
                pre += if open { 1 } else { -1 };
                newline(&mut out, 1);
            }
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => newline(&mut out, 2),
            tag @ ("ol" | "ul") => {
                if open {
                    lists.push((tag == "ol").then_some(0));
                } else {
                    lists.pop();
                }
                newline(&mut out, 1);
            }
            "li" if open => {
                newline(&mut out, 1);
                match lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        out.push_str(&format!("{n}. "));
                    }
                    _ => out.push_str("• "),
                }
            }
            "a" if open => anchor = Some(out.len()),
            "a" => {
                let text = anchor.take().and_then(|start| out.get(start..)).unwrap_or_default().trim();
                if let Some(href) = el.attr("href").and_then(safe_href) {
                    let shown = |target: &str| text.trim_end_matches('/') == target.trim_end_matches('/');
                    if !shown(&href) && !shown(href.strip_prefix("mailto:").unwrap_or(&href)) {
                        out.push_str(&format!(" <{href}>"));
                    }
                }
            }
            "td" | "th" if !open => out.push('\t'),
            tag if is_block(tag) => newline(&mut out, 1),
            _ => {}
        }
    }
    // Trim trailing whitespace on each line and collapse runs of blank lines.
    let mut lines: Vec<&str> = out.split('\n').map(|l| l.trim_end_matches([' ', '\t'])).collect();
    lines.dedup_by(|a, b| a.is_empty() && b.is_empty());
    lines.join("\n").trim().to_owned()
}

/// Plain text as HTML, for showing text/plain mail in the same view.
pub fn text_to_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    let mut quoted = 0;
    for line in text.split('\n') {
        let mut line = line.strip_suffix('\r').unwrap_or(line);
        let mut depth = 0;
        while let Some(rest) = line.strip_prefix('>') {
            depth += 1;
            line = rest.strip_prefix(' ').unwrap_or(rest);
        }
        (quoted..depth).for_each(|_| out.push_str("<blockquote>"));
        (depth..quoted).for_each(|_| out.push_str("</blockquote>"));
        quoted = depth;
        out.push_str(&escape_html(line));
        out.push_str("<br>");
    }
    (0..quoted).for_each(|_| out.push_str("</blockquote>"));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_whitelist_survives() {
        let s = sanitize_html(
            "<html><head><style>body{background:url(http://t.example/x)}</style></head>\
             <body onload=\"evil()\"><p style=\"color:red\">Hi <img src=\"https://track.example/p.gif\" alt=\"logo\">\
             <script>alert(1)</script><a href=\"javascript:alert(2)\">click</a> \
             <a href=\"https://ok.example/\">ok</a><iframe src=\"http://x\">inside</iframe></p>\
             <table background=\"http://bg\"><tr><td colspan=2>cell</td></tr></table></body></html>",
        );
        assert_eq!(
            s.html,
            "<p>Hi [logo]click <a href=\"https://ok.example/\">ok</a></p>\
             <table><tr><td colspan=\"2\">cell</td></tr></table>"
        );
        // img, iframe, and the table's background.
        assert_eq!((s.remote_blocked, s.links_kept), (3, 1));
    }

    #[test]
    fn hostile_markup() {
        // Nothing that could act or fetch comes out, however it is written.
        for html in [
            "<scr<script>ipt>alert(1)</script>",
            "<img src=x onerror=alert(1)>",
            "<svg><script>alert(1)</script><a xlink:href='javascript:alert(1)'><text>x</text></a></svg>",
            "<a href=\" jav&#x09;ascript:alert(1)\">x</a>",
            "<a href='data:text/html,<script>alert(1)</script>'>x</a>",
            "<math><mtext><table><mglyph><style><img src=x onerror=alert(1)>",
            "<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\">",
            "<style><!--</style><img src=x onerror=alert(1)>-->",
            "<p/onclick=alert(1)>x",
            "<img src=\"cid:a\" onerror=\"alert(1)\">",
            "<base href=\"https://evil/\"><meta http-equiv=refresh content=\"0;url=https://evil/\">",
        ] {
            let out = sanitize_html(html).html;
            // To another parser too, the output holds only what we write.
            for node in scraper::Html::parse_document(&out).tree.nodes() {
                let Some(el) = node.value().as_element() else { continue };
                assert!(
                    matches!(el.name(), "html" | "head" | "body" | "img") || map_tag(el.name()).is_some(),
                    "{html} -> {out}"
                );
                for (name, value) in el.attrs() {
                    assert!(matches!(name, "src" | "href" | "width" | "alt"), "{html} -> {out}");
                    assert!(name != "src" || value.starts_with("cid:"), "{html} -> {out}");
                    assert!(name != "href" || safe_href(value).is_some(), "{html} -> {out}");
                }
            }
        }
    }

    #[test]
    fn deep_nesting_does_not_overflow() {
        let html = "<div>".repeat(20_000) + "x";
        assert!(sanitize_html(&html).html.contains('x'));
        assert_eq!(html_to_text(&html), "x");
    }

    #[test]
    fn layout_tables_become_blocks() {
        let h = sanitize_html(
            "<table role=\"presentation\"><tr><td>hero</td></tr></table>\
             <table width=\"100%\"><tbody><tr><td>outer<table><tr><td>inner layout</td></tr></table>\
             </td></tr></tbody></table>\
             <table><thead><tr><th>Plan</th></tr></thead><tr><td colspan=\"2\">Price</td></tr></table>",
        )
        .html;
        assert_eq!(
            h,
            "<div><div><div>hero</div></div></div>\
             <div><div><div>outer<table><tr><td>inner layout</td></tr></table></div></div></div>\
             <table><thead><tr><th>Plan</th></tr></thead><tr><td colspan=\"2\">Price</td></tr></table>"
        );
    }

    #[test]
    fn inline_images_keep_their_cid() {
        let s = sanitize_html(
            "<img src=\"CID:logo@x\" width=\"1200px\" alt=\"Logo\" onerror=\"evil()\">\
             <img src=\"cid:a&quot;b\" style=\"x\">\
             <img src=\"https://t.example/p.gif\" alt=\"pixel\">\
             <img src=\"data:image/png;base64,AAAA\" alt=\"data\"><img src=\"é\">",
        );
        assert_eq!(
            s.html,
            "<img src=\"cid:logo@x\" width=\"600\" alt=\"Logo\"><img src=\"cid:a&quot;b\">[pixel][data]"
        );
        assert_eq!(s.remote_blocked, 1);
    }

    #[test]
    fn text_is_escaped() {
        assert_eq!(sanitize_html("a &lt;script&gt; b <unknown attr=1>x</unknown>").html, "a &lt;script&gt; b x");
    }

    #[test]
    fn remote_stylesheets_count() {
        let html =
            "<head><link rel=stylesheet href='https://t.example/a.css'></head><div style='background:URL(//t/x)'>";
        assert_eq!(sanitize_html(html).remote_blocked, 2);
    }

    #[test]
    fn text_from_html() {
        assert_eq!(
            html_to_text(
                "<p>Hello&nbsp;<b>world</b></p><ul><li>one</li><li>two</li></ul>\
                 <ol><li>first</li></ol><a href=\"https://x.example/\">site</a><style>p{}</style>"
            ),
            "Hello world\n\n• one\n• two\n1. first\nsite <https://x.example/>"
        );
        assert_eq!(html_to_text("<a href='https://x.example'>https://x.example</a>"), "https://x.example");
        assert_eq!(html_to_text("<a href='mailto:a@b.c'>a@b.c</a>"), "a@b.c");
        assert_eq!(html_to_text("a  \n b<br><br><br><br>c<pre>x\n  y</pre>"), "a b\n\nc\nx\n  y");
        assert_eq!(html_to_text("<ol><li>a<ul><li>b</ul><li>c</ol>"), "1. a\n• b\n2. c");
    }

    #[test]
    fn html_from_text() {
        assert_eq!(
            text_to_html("a <b>\r\n> q\n>> r\nz"),
            "a &lt;b&gt;<br><blockquote>q<br><blockquote>r<br></blockquote></blockquote>z<br>"
        );
        assert_eq!(text_to_html("> q"), "<blockquote>q<br></blockquote>");
    }
}
