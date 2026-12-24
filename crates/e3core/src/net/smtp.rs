// SPDX-License-Identifier: MPL-2.0
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use super::sasl::{self, TokenMechanism};
use super::{Connection, Credentials, Error, Protocol, Result, Security, Server, sendable};

const TIMEOUT: Duration = Duration::from_secs(60);
/// A server may scan a message before it says whether it takes it. Giving up
/// too early sends it twice (RFC 5321 4.5.3.2.6 asks for ten minutes).
const ACCEPT_TIMEOUT: Duration = Duration::from_secs(600);

pub struct SmtpClient {
    socket: Connection,
    /// EHLO lines, in upper case.
    caps: Vec<String>,
}

struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    fn expect(self, codes: &[u16], command: &'static str) -> Result<Reply> {
        if codes.contains(&self.code) {
            return Ok(self);
        }
        Err(Error::Refused { protocol: Protocol::Smtp, command, reply: self.text() })
    }

    fn text(&self) -> String {
        format!("{} {}", self.code, self.lines.join(" "))
    }
}

impl SmtpClient {
    /// Greeting, EHLO, STARTTLS when asked for, AUTH when there are
    /// credentials.
    pub async fn connect(server: &Server) -> Result<Self> {
        let mut smtp = SmtpClient { socket: Connection::open(server, TIMEOUT).await?, caps: Vec::new() };
        smtp.reply().await?.expect(&[220], "greeting")?;
        smtp.ehlo().await?;
        if server.security == Security::StartTls {
            if !smtp.has("STARTTLS") {
                return Err(Error::NotOffered { protocol: Protocol::Smtp, what: "STARTTLS" });
            }
            smtp.command("STARTTLS").await?.expect(&[220], "STARTTLS")?;
            smtp.socket.start_tls().await?;
            smtp.ehlo().await?;
        }
        smtp.sign_in(server).await?;
        Ok(smtp)
    }

    async fn reply(&mut self) -> Result<Reply> {
        self.socket.wait_for_line().await?;
        let mut lines = Vec::new();
        loop {
            let line = String::from_utf8_lossy(&self.socket.read_line().await?).into_owned();
            let code = line.get(..3).and_then(|c| c.parse().ok());
            let Some(code) = code else {
                return Err(Error::Unexpected { protocol: Protocol::Smtp, reply: line });
            };
            lines.push(line.get(4..).unwrap_or_default().to_owned());
            if !line[3..].starts_with('-') {
                return Ok(Reply { code, lines });
            }
        }
    }

    async fn command(&mut self, line: &str) -> Result<Reply> {
        self.socket.write_line(line).await?;
        self.reply().await
    }

    /// The address literal says nothing about this device; a host name would
    /// go to the server, and from there into every recipient's headers.
    async fn ehlo(&mut self) -> Result<()> {
        let mut reply = self.command("EHLO [127.0.0.1]").await?;
        if reply.code != 250 {
            reply = self.command("HELO [127.0.0.1]").await?.expect(&[250], "HELO")?;
        }
        self.caps = reply.lines.iter().skip(1).map(|l| l.to_ascii_uppercase()).collect();
        Ok(())
    }

    fn has(&self, cap: &str) -> bool {
        self.caps.iter().any(|l| l.split(' ').next() == Some(cap))
    }

    async fn sign_in(&mut self, server: &Server) -> Result<()> {
        // "AUTH PLAIN LOGIN", or "AUTH=PLAIN LOGIN" from old servers.
        let offered: Vec<&str> =
            self.caps.iter().filter_map(|l| l.strip_prefix("AUTH")).flat_map(|l| l.split([' ', '='])).collect();
        let has = |mechanism: &str| offered.contains(&mechanism);
        let (plain, login) = (has("PLAIN") || offered.is_empty(), has("LOGIN"));
        let mechanism = match has("OAUTHBEARER") && !has("XOAUTH2") {
            true => TokenMechanism::OAuthBearer,
            false => TokenMechanism::XOAuth2,
        };
        let user = &server.user;
        let reply = match &server.credentials {
            Credentials::None => return Ok(()),
            Credentials::Token(token) => {
                let initial = mechanism.initial(user, token, &server.host, server.port);
                let reply = self.command(&format!("AUTH {} {initial}", mechanism.name())).await?;
                if reply.code == 334 {
                    // The server says why, then waits for an answer to fail.
                    let why = sasl::challenge_text(reply.lines[0].as_bytes());
                    self.command(mechanism.abort()).await?;
                    return Err(Error::Auth(why));
                }
                reply
            }
            Credentials::Password(password) if plain => {
                self.command(&format!("AUTH PLAIN {}", sasl::plain(user, password))).await?
            }
            Credentials::Password(password) if login => {
                let mut reply = self.command("AUTH LOGIN").await?;
                for answer in [user, password] {
                    if reply.code == 334 {
                        reply = self.command(&STANDARD.encode(answer)).await?;
                    }
                }
                reply
            }
            Credentials::Password(_) => {
                return Err(Error::NotOffered { protocol: Protocol::Smtp, what: "AUTH PLAIN or LOGIN" });
            }
        };
        if matches!(reply.code, 534 | 535) {
            return Err(Error::Auth(reply.text()));
        }
        reply.expect(&[235], "AUTH").map(|_| ())
    }

    /// Sends one message. Returns the recipients the server refused; fails if
    /// it refused all of them or the message itself.
    pub async fn send(&mut self, from: &str, recipients: &[String], message: &[u8]) -> Result<Vec<String>> {
        // An address that would end the command could add one of its own.
        let safe = |a: &str| sendable(a) && !a.contains(['<', '>']);
        if !safe(from) {
            return Err(Error::Unsendable("address"));
        }
        let mut mail_from = format!("MAIL FROM:<{from}>");
        if self.has("8BITMIME") {
            mail_from.push_str(" BODY=8BITMIME");
        }
        if self.has("SMTPUTF8") && !(from.is_ascii() && recipients.iter().all(|r| r.is_ascii())) {
            mail_from.push_str(" SMTPUTF8");
        }
        self.command(&mail_from).await?.expect(&[250], "MAIL FROM")?;
        let mut refused = Vec::new();
        for recipient in recipients {
            if safe(recipient) {
                let reply = self.command(&format!("RCPT TO:<{recipient}>")).await?;
                if matches!(reply.code, 250 | 251) {
                    continue;
                }
                tracing::warn!(code = reply.code, "a recipient was refused");
            }
            refused.push(recipient.clone());
        }
        if refused.len() == recipients.len() {
            self.command("RSET").await?;
            return Err(Error::AllRecipientsRefused);
        }
        if let Err(e) = self.command("DATA").await?.expect(&[354], "DATA") {
            // For the message after this one.
            self.command("RSET").await?;
            return Err(e);
        }
        self.socket.write(&prepare_data(message)).await?;
        self.socket.wait_for_line_within(ACCEPT_TIMEOUT).await?;
        self.reply().await?.expect(&[250], "message")?;
        Ok(refused)
    }

    /// What was sent is sent, whatever the server says to this.
    pub async fn quit(mut self) {
        let _ = self.command("QUIT").await;
    }
}

/// Dot-stuffing and CRLF line endings for DATA.
fn prepare_data(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + message.len() / 50 + 8);
    if !message.is_empty() {
        for line in message.strip_suffix(b"\n").unwrap_or(message).split(|&c| c == b'\n') {
            if line.starts_with(b".") {
                out.push(b'.');
            }
            out.extend_from_slice(line.strip_suffix(b"\r").unwrap_or(line));
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(b".\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_stuffing() {
        assert_eq!(prepare_data(b"a\n.b\r\n..c"), b"a\r\n..b\r\n...c\r\n.\r\n");
        assert_eq!(prepare_data(b"a\r\n\r\n"), b"a\r\n\r\n.\r\n");
        assert_eq!(prepare_data(b""), b".\r\n");
    }
}
