// SPDX-License-Identifier: MPL-2.0
use std::collections::HashSet;
use std::future::Future;
use std::pin::pin;
use std::time::Duration;

use tokio::time::Instant;

use super::sasl::{self, TokenMechanism};
use super::{Connection, Credentials, Error, Protocol, Result, Security, Server};

const TIMEOUT: Duration = Duration::from_secs(120);
/// How often to ask a server without IDLE.
const POLL: Duration = Duration::from_secs(30);

/// IMAP4rev1 as a transport: one folder, read by UID, deleted when retention
/// says so. Nothing is ever written back to the server.
pub struct ImapClient {
    socket: Connection,
    /// In upper case.
    caps: HashSet<String>,
    tag: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mailbox {
    pub uid_validity: u32,
    pub uid_next: u32,
    pub exists: u32,
}

/// How an IDLE ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idled {
    /// The mailbox changed.
    Changed,
    TimedOut,
    /// By the caller. The connection is closed: a server slow to acknowledge
    /// cannot hold up a quit.
    Stopped,
}

/// One "* …" or "+ …" line. Each literal's place is marked by a 0x01.
struct Untagged {
    line: String,
    literals: Vec<Vec<u8>>,
}

impl Untagged {
    fn upper(&self) -> String {
        self.line.to_ascii_uppercase()
    }

    fn announces_change(&self) -> bool {
        let line = self.upper();
        [" EXISTS", " EXPUNGE", " RECENT"].iter().any(|end| line.ends_with(end))
    }
}

#[derive(Default)]
struct Response {
    untagged: Vec<Untagged>,
    /// OK, NO or BAD; empty when the server asks for more ("+").
    status: String,
    text: String,
}

impl Response {
    fn expect_ok(self, command: &'static str) -> Result<Response> {
        if self.status == "OK" {
            return Ok(self);
        }
        let reply = format!("{} {}", self.status, self.text);
        Err(Error::Refused { protocol: Protocol::Imap, command, reply })
    }

    fn wants_more(&self) -> bool {
        self.status.is_empty()
    }
}

impl ImapClient {
    pub async fn connect(server: &Server) -> Result<Self> {
        let socket = Connection::open(server, TIMEOUT).await?;
        let mut imap = ImapClient { socket, caps: HashSet::new(), tag: 0 };
        let greeting = String::from_utf8_lossy(&imap.socket.read_line().await?).into_owned();
        let preauth = greeting.starts_with("* PREAUTH");
        if !greeting.starts_with("* OK") && !preauth {
            return Err(Error::Unexpected { protocol: Protocol::Imap, reply: greeting });
        }
        imap.note_capabilities(&greeting);
        if server.security == Security::StartTls {
            if imap.caps.is_empty() {
                imap.command("CAPABILITY").await?.expect_ok("CAPABILITY")?;
            }
            // Signed in already, it cannot start TLS: on the path, someone
            // could say so to keep the connection in cleartext.
            if preauth || !imap.has("STARTTLS") {
                return Err(Error::NotOffered { protocol: Protocol::Imap, what: "STARTTLS" });
            }
            imap.command("STARTTLS").await?.expect_ok("STARTTLS")?;
            imap.socket.start_tls().await?;
            imap.caps.clear();
        }
        if imap.caps.is_empty() {
            imap.command("CAPABILITY").await?.expect_ok("CAPABILITY")?;
        }
        if !preauth {
            imap.sign_in(server).await?;
        }
        Ok(imap)
    }

    pub fn has(&self, cap: &str) -> bool {
        self.caps.contains(cap)
    }

    fn next_tag(&mut self) -> String {
        self.tag += 1;
        format!("e{}", self.tag)
    }

    async fn command(&mut self, command: &str) -> Result<Response> {
        let tag = self.next_tag();
        self.socket.write_line(&format!("{tag} {command}")).await?;
        self.response(&tag).await
    }

    /// Reads until the tagged answer, or a request for more.
    async fn response(&mut self, tag: &str) -> Result<Response> {
        let mut response = Response::default();
        loop {
            let line = self.line_with_literals().await?;
            if let Some(rest) = line.line.strip_prefix(tag).and_then(|l| l.strip_prefix(' ')) {
                let (status, text) = rest.split_once(' ').unwrap_or((rest, ""));
                self.note_capabilities(text);
                response.status = status.to_ascii_uppercase();
                response.text = text.to_owned();
                return Ok(response);
            }
            let more = line.line.starts_with('+');
            if more || line.line.starts_with("* ") {
                self.note_capabilities(&line.line);
                response.untagged.push(line);
            }
            if more {
                return Ok(response);
            }
        }
    }

    async fn line_with_literals(&mut self) -> Result<Untagged> {
        let mut line = self.socket.read_line().await?;
        let mut literals = Vec::new();
        while let Some(count) = trailing_literal(&line) {
            literals.push(self.socket.read(count).await?);
            line.push(1);
            line.extend(self.socket.read_line().await?);
        }
        Ok(Untagged { line: String::from_utf8_lossy(&line).into_owned(), literals })
    }

    /// From "* CAPABILITY …" or "[CAPABILITY …]", if the line has one.
    fn note_capabilities(&mut self, line: &str) {
        let line = line.to_ascii_uppercase();
        let list = line.strip_prefix("* CAPABILITY ").or_else(|| line.split_once("[CAPABILITY ").map(|(_, l)| l));
        if let Some(list) = list {
            let list = list.split(']').next().unwrap_or_default();
            self.caps = list.split_ascii_whitespace().map(str::to_owned).collect();
        }
    }

    /// AUTHENTICATE, with the initial response at once where the server takes
    /// it. Its answer may be another request for more.
    async fn authenticate(&mut self, mechanism: &str, initial: &str) -> Result<(String, Response)> {
        let tag = self.next_tag();
        let mut command = format!("{tag} AUTHENTICATE {mechanism}");
        let inline = self.has("SASL-IR");
        if inline {
            command = format!("{command} {initial}");
        }
        self.socket.write_line(&command).await?;
        let mut response = self.response(&tag).await?;
        if !inline && response.wants_more() {
            self.socket.write_line(initial).await?;
            response = self.response(&tag).await?;
        }
        Ok((tag, response))
    }

    async fn sign_in(&mut self, server: &Server) -> Result<()> {
        let user = &server.user;
        let response = match &server.credentials {
            Credentials::None => return Ok(()),
            Credentials::Token(token) => {
                let mechanism = if self.has("AUTH=XOAUTH2") {
                    TokenMechanism::XOAuth2
                } else if self.has("AUTH=OAUTHBEARER") {
                    TokenMechanism::OAuthBearer
                } else {
                    return Err(Error::NotOffered { protocol: Protocol::Imap, what: "OAuth sign-in" });
                };
                let initial = mechanism.initial(user, token, &server.host, server.port);
                let (tag, response) = self.authenticate(mechanism.name(), &initial).await?;
                if response.wants_more() {
                    // The server says why, then waits for an answer to fail.
                    let why = response.untagged.last().map(|l| sasl::challenge_text(l.line.as_bytes()));
                    self.socket.write_line(mechanism.abort()).await?;
                    self.response(&tag).await?;
                    return Err(Error::Auth(why.unwrap_or_default()));
                }
                response
            }
            Credentials::Password(password) if self.has("AUTH=PLAIN") => {
                self.authenticate("PLAIN", &sasl::plain(user, password)).await?.1
            }
            Credentials::Password(password) => {
                if self.has("LOGINDISABLED") {
                    return Err(Error::NotOffered { protocol: Protocol::Imap, what: "sign-in on this connection" });
                }
                let (Some(user), Some(password)) = (quote(user), quote(password)) else {
                    return Err(Error::Unsendable("user name or password"));
                };
                self.command(&format!("LOGIN {user} {password}")).await?
            }
        };
        // RFC 5530: these are not about the password.
        let upper = response.text.to_ascii_uppercase();
        let temporary = ["[UNAVAILABLE]", "[INUSE]", "[LIMIT]", "[SERVERBUG]"].iter().any(|c| upper.contains(c));
        if response.status == "NO" && !temporary {
            return Err(Error::Auth(response.text));
        }
        response.expect_ok("sign-in")?;
        if !upper.contains("[CAPABILITY ") {
            self.command("CAPABILITY").await?.expect_ok("CAPABILITY")?;
        }
        Ok(())
    }

    pub async fn select(&mut self, mailbox: &str) -> Result<Mailbox> {
        let name = quote(mailbox).ok_or(Error::Unsendable("mailbox name"))?;
        let response = self.command(&format!("SELECT {name}")).await?.expect_ok("SELECT")?;
        let mut out = Mailbox::default();
        for line in response.untagged.iter().map(Untagged::upper) {
            if let Some(n) = number_after(&line, "[UIDVALIDITY ") {
                out.uid_validity = n;
            } else if let Some(n) = number_after(&line, "[UIDNEXT ") {
                out.uid_next = n;
            } else if line.ends_with(" EXISTS") {
                out.exists = number_after(&line, "* ").unwrap_or(0);
            }
        }
        Ok(out)
    }

    /// UID SEARCH UID, from `first` to `last` or on, ascending. Only UIDs in
    /// the range are returned: to a server, "n:*" always matches the last
    /// message.
    pub async fn uids(&mut self, first: u32, last: Option<u32>) -> Result<Vec<u32>> {
        let first = first.max(1);
        let to = last.map_or("*".to_owned(), |l| l.to_string());
        let response = self.command(&format!("UID SEARCH UID {first}:{to}")).await?.expect_ok("UID SEARCH")?;
        let range = first..=last.unwrap_or(u32::MAX);
        let mut out: Vec<u32> = response
            .untagged
            .iter()
            .map(Untagged::upper)
            .filter_map(|l| l.strip_prefix("* SEARCH").map(str::to_owned))
            .flat_map(|l| l.split_ascii_whitespace().filter_map(|n| n.parse().ok()).collect::<Vec<u32>>())
            .filter(|n| range.contains(n))
            .collect();
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// BODY.PEEK[], which never sets \Seen. None when the message is gone,
    /// which another client may have deleted since it was listed.
    pub async fn fetch(&mut self, uid: u32) -> Result<Option<Vec<u8>>> {
        let command = format!("UID FETCH {uid} (UID BODY.PEEK[])");
        let response = self.command(&command).await?.expect_ok("UID FETCH")?;
        for mut line in response.untagged {
            let upper = line.upper();
            // Servers may send unsolicited FETCH responses for other messages.
            if !upper.contains(" FETCH ") || number_after(&upper, "UID ").is_some_and(|n| n != uid) {
                continue;
            }
            if !line.literals.is_empty() {
                return Ok(Some(line.literals.swap_remove(0)));
            }
            // A short message without line breaks may come quoted.
            if let Some((_, quoted)) = upper.find("BODY[] \"").map(|at| line.line.split_at(at + 8)) {
                return Ok(Some(unquote(quoted)));
            }
        }
        Ok(None)
    }

    /// \Deleted, then (UID) EXPUNGE.
    pub async fn remove(&mut self, uids: &[u32]) -> Result<()> {
        // A command line has limits; a set of this many is a few kilobytes.
        for uids in uids.chunks(500) {
            let set = uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
            self.command(&format!("UID STORE {set} +FLAGS.SILENT (\\Deleted)")).await?.expect_ok("UID STORE")?;
            // UID EXPUNGE removes only what we marked; plain EXPUNGE would
            // also remove anything another client had marked.
            if self.has("UIDPLUS") {
                self.command(&format!("UID EXPUNGE {set}")).await?.expect_ok("UID EXPUNGE")?;
            } else {
                self.command("EXPUNGE").await?.expect_ok("EXPUNGE")?;
            }
        }
        Ok(())
    }

    /// Waits until the server reports a change, `stop` completes, or `limit`
    /// passes. Asks with NOOP when the server has no IDLE.
    pub async fn idle(&mut self, limit: Duration, stop: impl Future<Output = ()>) -> Result<Idled> {
        let mut stop = pin!(stop);
        let deadline = Instant::now() + limit;
        if !self.has("IDLE") {
            loop {
                let noop = self.command("NOOP").await?.expect_ok("NOOP")?;
                if noop.untagged.iter().any(Untagged::announces_change) {
                    return Ok(Idled::Changed);
                }
                if Instant::now() >= deadline {
                    return Ok(Idled::TimedOut);
                }
                tokio::select! {
                    () = &mut stop => {
                        self.socket.close();
                        return Ok(Idled::Stopped);
                    }
                    () = tokio::time::sleep_until(deadline.min(Instant::now() + POLL)) => {}
                }
            }
        }
        let tag = self.next_tag();
        self.socket.write_line(&format!("{tag} IDLE")).await?;
        // What was already there to report may come before the "+".
        let started = self.response(&tag).await?;
        if !started.wants_more() {
            return Err(started
                .expect_ok("IDLE")
                .err()
                .unwrap_or(Error::Unexpected { protocol: Protocol::Imap, reply: "IDLE ended at once".into() }));
        }
        let mut outcome = Idled::TimedOut;
        if started.untagged.iter().any(Untagged::announces_change) {
            outcome = Idled::Changed;
        }
        while outcome == Idled::TimedOut {
            tokio::select! {
                biased;
                () = &mut stop => {
                    self.socket.close();
                    return Ok(Idled::Stopped);
                }
                () = tokio::time::sleep_until(deadline) => break,
                // Silence is what IDLE is for: only the deadline ends it.
                line = self.socket.wait_for_line_within(limit + TIMEOUT) => {
                    line?;
                    if self.line_with_literals().await?.announces_change() {
                        outcome = Idled::Changed;
                    }
                }
            }
        }
        self.socket.write_line("DONE").await?;
        let ended = self.response(&tag).await?;
        if ended.untagged.iter().any(Untagged::announces_change) {
            outcome = Idled::Changed;
        }
        ended.expect_ok("IDLE")?;
        Ok(outcome)
    }

    pub async fn logout(mut self) {
        let _ = self.command("LOGOUT").await;
    }
}

/// The count of a trailing "{123}" literal marker.
fn trailing_literal(line: &[u8]) -> Option<usize> {
    let line = line.strip_suffix(b"}")?;
    let open = memchr::memrchr(b'{', line)?;
    let count = &line[open + 1..];
    let count = count.strip_suffix(b"+").unwrap_or(count);
    // "+5" would parse too.
    count.iter().all(u8::is_ascii_digit).then(|| std::str::from_utf8(count).ok()?.parse().ok())?
}

/// The number after `key`, in a line already in upper case.
fn number_after(line: &str, key: &str) -> Option<u32> {
    let rest = line.split_once(key)?.1.trim_start_matches(' ');
    rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len())].parse().ok()
}

/// As a quoted string, or None when it would need a literal (line breaks, NUL
/// or anything beyond ASCII).
fn quote(s: &str) -> Option<String> {
    let plain = s.bytes().all(|c| c.is_ascii() && !matches!(c, b'\r' | b'\n' | 0));
    plain.then(|| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// What a quoted string holds, from after its opening quote.
fn unquote(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bytes = s.bytes();
    while let Some(c) = bytes.next() {
        match c {
            b'"' => break,
            b'\\' => out.extend(bytes.next()),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces() {
        assert_eq!(trailing_literal(b"* 1 FETCH (BODY[] {42}"), Some(42));
        assert_eq!(trailing_literal(b"x {42+}"), Some(42));
        for not in ["x {42} ", "x {}", "x {a}", "x {-1}", "x {+1}", "x }", "x {99999999999999999999999}"] {
            assert_eq!(trailing_literal(not.as_bytes()), None, "{not}");
        }
        assert_eq!(number_after("* OK [UIDNEXT 17] X", "[UIDNEXT "), Some(17));
        assert_eq!(number_after("* OK", "[UIDNEXT "), None);
        assert_eq!(quote("a\"b\\").as_deref(), Some("\"a\\\"b\\\\\""));
        assert_eq!(quote("a\r\nb"), None);
        assert_eq!(quote("ü"), None);
        assert_eq!(unquote("a\\\"b\\\\\" x)"), b"a\"b\\");
    }
}
