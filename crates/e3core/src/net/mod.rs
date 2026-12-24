// SPDX-License-Identifier: MPL-2.0
//! Mail servers as transport: SMTP, IMAP, POP3, and OAuth sign-in.
//!
//! Protocol code is straight-line `async` (ADR 0029). Giving up on a server is
//! dropping the future; a connection dropped half-way is closed, and none of
//! the protocols lose anything by it.

pub mod imap;
pub mod oauth;
pub mod pop3;
pub mod sasl;
pub mod smtp;
mod socket;
pub mod tls;

pub use socket::Connection;
pub use tls::CertInfo;

/// Mail larger than this is refused; no server takes any near it.
pub(crate) const MAX_MESSAGE: usize = 512 * 1024 * 1024;

/// For HTTP: the same certificates are believed as for mail servers.
pub(crate) fn https(timeout: std::time::Duration) -> Result<reqwest::ClientBuilder> {
    let tls = tls::Tls::new(&Trust::System)
        .map_err(|e| Error::Io { host: String::new(), source: std::io::Error::other(e) })?;
    Ok(reqwest::Client::builder().tls_backend_preconfigured((*tls.config).clone()).timeout(timeout))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
pub enum Protocol {
    #[strum(to_string = "SMTP")]
    Smtp,
    #[strum(to_string = "IMAP")]
    Imap,
    #[strum(to_string = "POP3")]
    Pop3,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The server rejected the credentials. Distinct so the UI can ask again
    /// rather than retrying a wrong password until the account is locked.
    #[error("sign-in refused: {0}")]
    Auth(String),
    /// TLS refused the server's certificate, or it is not the pinned one.
    /// Carries the certificate so setup can show it and ask (ADR 0017).
    #[error("{0}")]
    Certificate(Box<CertInfo>),
    #[error("{host}: timed out")]
    TimedOut { host: String },
    #[error("{host}: connection closed")]
    Closed { host: String },
    #[error("{host}: {source}")]
    Io { host: String, source: std::io::Error },
    /// The server answered a command with a failure.
    #[error("{protocol} {command} failed: {reply}")]
    Refused { protocol: Protocol, command: &'static str, reply: String },
    #[error("SMTP: every recipient was refused")]
    AllRecipientsRefused,
    /// Something the settings ask for that the server does not have.
    #[error("{protocol}: the server does not offer {what}")]
    NotOffered { protocol: Protocol, what: &'static str },
    /// The server does not speak the protocol.
    #[error("{protocol}: unexpected answer: {reply}")]
    Unexpected { protocol: Protocol, reply: String },
    /// A name or password that cannot be sent, such as one with a line break.
    #[error("the {0} has characters that cannot be sent")]
    Unsendable(&'static str),
    #[error("message too large")]
    TooLarge,
    #[error("HTTP: {0}")]
    Http(#[from] reqwest::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Security {
    #[default]
    Tls,
    StartTls,
    Plain,
}

impl Security {
    /// As stored in an account's settings.
    pub fn as_str(self) -> &'static str {
        match self {
            Security::Tls => "ssl",
            Security::StartTls => "starttls",
            Security::Plain => "plain",
        }
    }

    /// Anything unknown means TLS.
    pub fn from_setting(s: &str) -> Self {
        match s {
            "starttls" => Security::StartTls,
            "plain" => Security::Plain,
            _ => Security::Tls,
        }
    }
}

#[derive(Clone)]
pub enum Credentials {
    /// Only for servers that ask for none.
    None,
    Password(String),
    /// An OAuth 2 access token, sent with XOAUTH2 or OAUTHBEARER (ADR 0019).
    Token(String),
}

/// Which certificates to believe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Trust {
    /// Whatever the system trusts.
    #[default]
    System,
    /// The one certificate accepted from this server, by the lower-case hex
    /// SHA-256 of its DER encoding, whatever TLS says of it. Any other is
    /// refused, even one the system trusts (ADR 0017).
    Pinned(String),
    /// Only for tests and development servers; never set by the app.
    Anything,
}

#[derive(Clone)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub user: String,
    pub credentials: Credentials,
    pub trust: Trust,
}

/// Whether `s` can be part of a command line without ending it.
fn sendable(s: &str) -> bool {
    !s.bytes().any(|c| matches!(c, b'\r' | b'\n' | 0))
}

#[cfg(test)]
mod tests;
