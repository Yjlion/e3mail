// SPDX-License-Identifier: MPL-2.0
use std::time::Duration;

use super::sasl::{self, TokenMechanism};
use super::{Connection, Credentials, Error, MAX_MESSAGE, Protocol, Result, Security, Server, sendable};

const TIMEOUT: Duration = Duration::from_secs(120);

/// POP3 (RFC 1939, STLS from RFC 2595, AUTH from RFC 5034). POP3 is a natural
/// fit for transport-only mail: download, then delete. Messages are identified
/// by UIDL, because message numbers change between sessions.
pub struct Pop3Client {
    socket: Connection,
    /// CAPA lines, in upper case.
    caps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub number: u32,
    pub uidl: String,
}

impl Pop3Client {
    pub async fn connect(server: &Server) -> Result<Self> {
        let mut pop = Pop3Client { socket: Connection::open(server, TIMEOUT).await?, caps: Vec::new() };
        let greeting = pop.line().await?;
        if !greeting.starts_with("+OK") {
            return Err(Error::Unexpected { protocol: Protocol::Pop3, reply: greeting });
        }
        if server.security == Security::StartTls {
            pop.command("STLS", "STLS").await?;
            pop.socket.start_tls().await?;
        }
        // Asked under TLS: before it, anyone on the path could have answered.
        pop.socket.write_line("CAPA").await?;
        if pop.line().await?.starts_with("+OK") {
            let caps = String::from_utf8_lossy(&pop.multiline().await?).to_ascii_uppercase();
            pop.caps = caps.lines().map(str::to_owned).collect();
        }
        pop.sign_in(server).await?;
        Ok(pop)
    }

    async fn line(&mut self) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.socket.read_line().await?).into_owned())
    }

    async fn command(&mut self, line: &str, command: &'static str) -> Result<()> {
        self.socket.write_line(line).await?;
        let reply = self.line().await?;
        if reply.starts_with("+OK") {
            return Ok(());
        }
        Err(Error::Refused { protocol: Protocol::Pop3, command, reply })
    }

    async fn multiline(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let line = self.socket.read_line().await?;
            if line == b"." {
                return Ok(out);
            }
            out.extend_from_slice(line.strip_prefix(b".").unwrap_or(&line));
            out.extend_from_slice(b"\r\n");
            if out.len() > MAX_MESSAGE {
                return Err(Error::TooLarge);
            }
        }
    }

    async fn sign_in(&mut self, server: &Server) -> Result<()> {
        let has = |mechanism: &str| {
            self.caps.iter().filter_map(|c| c.strip_prefix("SASL ")).any(|c| c.split(' ').any(|m| m == mechanism))
        };
        let user = &server.user;
        let reply = match &server.credentials {
            Credentials::None => return Ok(()),
            Credentials::Token(token) => {
                // Gmail and Outlook list XOAUTH2, if they list anything.
                let mechanism = match has("OAUTHBEARER") && !has("XOAUTH2") {
                    true => TokenMechanism::OAuthBearer,
                    false => TokenMechanism::XOAuth2,
                };
                let initial = mechanism.initial(user, token, &server.host, server.port);
                self.socket.write_line(&format!("AUTH {} {initial}", mechanism.name())).await?;
                let reply = self.line().await?;
                if reply.starts_with("+ ") {
                    // The server says why, then waits for an answer to fail.
                    self.socket.write_line(mechanism.abort()).await?;
                    self.line().await?;
                    return Err(Error::Auth(sasl::challenge_text(reply.as_bytes())));
                }
                reply
            }
            Credentials::Password(password) if has("PLAIN") => {
                self.socket.write_line(&format!("AUTH PLAIN {}", sasl::plain(user, password))).await?;
                self.line().await?
            }
            Credentials::Password(password) => {
                if !sendable(user) || !sendable(password) {
                    return Err(Error::Unsendable("user name or password"));
                }
                self.socket.write_line(&format!("USER {user}")).await?;
                let reply = self.line().await?;
                if reply.starts_with("+OK") {
                    self.socket.write_line(&format!("PASS {password}")).await?;
                    self.line().await?
                } else {
                    reply
                }
            }
        };
        if reply.starts_with("+OK") {
            return Ok(());
        }
        // RFC 2449 and 3206: not about the password.
        if ["-ERR [IN-USE]", "-ERR [LOGIN-DELAY]", "-ERR [SYS/"].iter().any(|c| reply.starts_with(c)) {
            return Err(Error::Refused { protocol: Protocol::Pop3, command: "sign-in", reply });
        }
        Err(Error::Auth(reply))
    }

    /// UIDL.
    pub async fn list(&mut self) -> Result<Vec<Entry>> {
        self.command("UIDL", "UIDL").await?;
        let list = String::from_utf8_lossy(&self.multiline().await?).into_owned();
        let entry = |line: &str| {
            let mut parts = line.split_ascii_whitespace();
            Some(Entry { number: parts.next()?.parse().ok()?, uidl: parts.next()?.to_owned() })
        };
        Ok(list.lines().filter_map(entry).collect())
    }

    pub async fn retrieve(&mut self, number: u32) -> Result<Vec<u8>> {
        self.command(&format!("RETR {number}"), "RETR").await?;
        self.multiline().await
    }

    /// DELE; takes effect at `quit`.
    pub async fn remove(&mut self, number: u32) -> Result<()> {
        self.command(&format!("DELE {number}"), "DELE").await
    }

    /// Commits the deletions, which only take effect if this succeeds; a
    /// dropped connection rolls them back, which is the safe direction.
    pub async fn quit(mut self) -> Result<()> {
        self.command("QUIT", "QUIT").await
    }
}
