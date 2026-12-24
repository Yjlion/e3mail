// SPDX-License-Identifier: MPL-2.0
//! How an account reaches its servers.

use std::sync::{Arc, Mutex, PoisonError};

use rusqlite::Connection;

use super::{Secret, Vault};
use crate::mail::mailbox::Query;
use crate::mail::{Result, Write, keyring};
use crate::net::imap::ImapClient;
use crate::net::oauth::{self, Provider, TokenSource, Tokens};
use crate::net::pop3::Pop3Client;
use crate::net::smtp::SmtpClient;
use crate::net::{self, Credentials, Security, Server, Trust};
use crate::store::{Config, config};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Incoming {
    #[default]
    Imap,
    Pop3,
}

impl Incoming {
    fn as_str(self) -> &'static str {
        match self {
            Self::Imap => "imap",
            Self::Pop3 => "pop3",
        }
    }
}

/// Which of an account's two servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Incoming,
    Smtp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// Empty for the usual one: the address, or the incoming server's.
    pub user: String,
    pub trust: Trust,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Auth {
    /// An empty `smtp` is the same as the other.
    Password { incoming: String, smtp: String },
    /// ADR 0019. The provider holds the client the refresh token was issued
    /// to, whatever this build's is.
    OAuth { provider: Box<Provider>, tokens: Tokens },
}

impl Default for Auth {
    fn default() -> Self {
        Self::Password { incoming: String::new(), smtp: String::new() }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Settings {
    pub addr: String,
    pub display_name: String,
    pub protocol: Incoming,
    pub incoming: Endpoint,
    pub smtp: Endpoint,
    pub auth: Auth,
}

fn first(options: [&str; 3]) -> String {
    options.into_iter().map(str::trim).find(|o| !o.is_empty()).unwrap_or("").to_owned()
}

impl Settings {
    fn incoming_user(&self) -> String {
        first([&self.incoming.user, &self.addr, ""])
    }
}

struct Keys {
    host: &'static str,
    port: &'static str,
    security: &'static str,
    user: &'static str,
    pin: &'static str,
}

impl Side {
    fn keys(self) -> Keys {
        match self {
            Self::Incoming => Keys {
                host: config::IN_HOST,
                port: config::IN_PORT,
                security: config::IN_SECURITY,
                user: config::IN_USER,
                pin: config::IN_CERT_SHA256,
            },
            Self::Smtp => Keys {
                host: config::SMTP_HOST,
                port: config::SMTP_PORT,
                security: config::SMTP_SECURITY,
                user: config::SMTP_USER,
                pin: config::SMTP_CERT_SHA256,
            },
        }
    }
}

fn load_endpoint(c: Config<'_>, side: Side) -> Result<Endpoint> {
    let k = side.keys();
    let pin = c.get(k.pin)?;
    let trust = match () {
        () if c.get_bool(config::ACCEPT_INVALID_CERTS)? => Trust::Anything,
        () if !pin.is_empty() => Trust::Pinned(pin),
        () => Trust::System,
    };
    Ok(Endpoint {
        host: c.get(k.host)?,
        port: c.get(k.port)?.parse().unwrap_or(0),
        security: Security::from_setting(&c.get(k.security)?),
        user: c.get(k.user)?,
        trust,
    })
}

fn save_endpoint(c: Config<'_>, side: Side, e: &Endpoint) -> Result<()> {
    let k = side.keys();
    c.set(k.host, e.host.trim())?;
    c.set_int(k.port, e.port.into())?;
    c.set(k.security, e.security.as_str())?;
    c.set(k.user, e.user.trim())?;
    set_pin(c, side, if let Trust::Pinned(sha256) = &e.trust { sha256 } else { "" })
}

/// Accepts one certificate from a server, or with an empty one, whatever the
/// system trusts (ADR 0017).
pub(super) fn set_pin(c: Config<'_>, side: Side, sha256: &str) -> Result<()> {
    Ok(c.set(side.keys().pin, sha256)?)
}

pub(super) fn load(conn: &Connection, vault: &Vault) -> Result<Settings> {
    let c = Config::new(conn);
    let auth = c.get(config::AUTH)?;
    let auth = if let Some(mut provider) = auth.strip_prefix("oauth:").and_then(oauth::known) {
        let client = c.get(config::OAUTH_CLIENT_ID)?;
        if !client.is_empty() {
            provider.client_id = client;
            provider.client_secret = c.get(config::OAUTH_CLIENT_SECRET)?;
        }
        let url = c.get(config::OAUTH_TOKEN_URL)?;
        if !url.is_empty() {
            provider.token_url = url;
        }
        let refresh = Some(vault.read(conn, Secret::OAuthRefresh)?).filter(|r| !r.is_empty());
        Auth::OAuth {
            provider: Box::new(provider),
            tokens: Tokens { access: String::new(), expires: 0, refresh, email: None },
        }
    } else {
        Auth::Password {
            incoming: vault.read(conn, Secret::IncomingPassword)?,
            smtp: vault.read(conn, Secret::SmtpPassword)?,
        }
    };
    Ok(Settings {
        addr: c.get(config::ADDR)?,
        display_name: c.get(config::DISPLAY_NAME)?,
        protocol: if c.get(config::PROTOCOL)? == "pop3" { Incoming::Pop3 } else { Incoming::Imap },
        incoming: load_endpoint(c, Side::Incoming)?,
        smtp: load_endpoint(c, Side::Smtp)?,
        auth,
    })
}

/// Stores all of it, and makes the account's key if it has none.
pub(super) fn save(w: &mut Write<'_>, vault: &Vault, s: &Settings) -> Result<()> {
    let c = w.config();
    let mailbox = |s: &Settings| (s.protocol, s.incoming.host.trim().to_owned(), s.incoming_user());
    if c.get_bool(config::CONFIGURED)? && mailbox(&load(w, vault)?) != mailbox(s) {
        // Another mailbox numbers its mail from the start too: what is known
        // of this one would hide what is in that one.
        c.set(config::IMAP_UID_VALIDITY, "")?;
        c.set_int(config::FIRST_SYNC_DONE, 0)?;
        w.run("DELETE FROM server_msgs", [])?;
        w.run("DELETE FROM server_acks", [])?;
    }
    c.set(config::ADDR, s.addr.trim())?;
    c.set(config::DISPLAY_NAME, s.display_name.trim())?;
    c.set(config::PROTOCOL, s.protocol.as_str())?;
    save_endpoint(c, Side::Incoming, &s.incoming)?;
    save_endpoint(c, Side::Smtp, &s.smtp)?;
    let anything = [&s.incoming, &s.smtp].iter().any(|e| e.trust == Trust::Anything);
    c.set_int(config::ACCEPT_INVALID_CERTS, anything.into())?;
    let (mut auth, mut client, mut passwords, mut refresh) = ("password".to_owned(), ["", "", ""], ["", ""], "");
    match &s.auth {
        Auth::Password { incoming, smtp } => passwords = [incoming.as_str(), smtp.as_str()],
        Auth::OAuth { provider, tokens } => {
            auth = format!("oauth:{}", provider.id);
            client = [&provider.client_id, &provider.client_secret, &provider.token_url];
            refresh = tokens.refresh.as_deref().unwrap_or_default();
        }
    }
    c.set(config::AUTH, &auth)?;
    c.set(config::OAUTH_CLIENT_ID, client[0])?;
    c.set(config::OAUTH_CLIENT_SECRET, client[1])?;
    c.set(config::OAUTH_TOKEN_URL, client[2])?;
    vault.write(w, Secret::IncomingPassword, passwords[0])?;
    vault.write(w, Secret::SmtpPassword, passwords[1])?;
    vault.write(w, Secret::OAuthRefresh, refresh)?;
    w.config().set_int(config::CONFIGURED, 1)?;
    keyring::ensure_self(w)?;
    Ok(())
}

/// What a worker needs to reach the servers.
#[derive(Clone)]
pub struct Link {
    pub protocol: Incoming,
    pub incoming: Server,
    pub smtp: Server,
    tokens: Option<Arc<TokenSource>>,
}

impl Link {
    /// `rotated` stores a new refresh token, which some providers issue.
    pub fn new(s: &Settings, rotated: impl Fn(&str) + Send + Sync + 'static) -> Self {
        let server = |e: &Endpoint, user: String, credentials| Server {
            host: e.host.trim().to_owned(),
            port: e.port,
            security: e.security,
            user,
            credentials,
            trust: e.trust.clone(),
        };
        let user = s.incoming_user();
        let smtp_user = first([&s.smtp.user, &s.incoming.user, &s.addr]);
        let (incoming, smtp, tokens) = match &s.auth {
            Auth::Password { incoming, smtp } => {
                let smtp = if smtp.is_empty() { incoming } else { smtp };
                (Credentials::Password(incoming.clone()), Credentials::Password(smtp.clone()), None)
            }
            Auth::OAuth { provider, tokens } => {
                let source = if tokens.access.is_empty() {
                    TokenSource::new((**provider).clone(), tokens.refresh.as_deref().unwrap_or_default(), rotated)
                } else {
                    TokenSource::with_tokens((**provider).clone(), tokens, rotated)
                };
                (Credentials::None, Credentials::None, Some(Arc::new(source)))
            }
        };
        Self {
            protocol: s.protocol,
            incoming: server(&s.incoming, user, incoming),
            smtp: server(&s.smtp, smtp_user, smtp),
            tokens,
        }
    }

    pub fn uses_tokens(&self) -> bool {
        self.tokens.is_some()
    }

    /// Gets an access token, a new one if `fresh`. Nothing with a password.
    pub async fn authorize(&mut self, fresh: bool) -> net::Result<()> {
        if let Some(source) = &self.tokens {
            let token = source.access_token(fresh).await?;
            self.incoming.credentials = Credentials::Token(token.clone());
            self.smtp.credentials = Credentials::Token(token);
        }
        Ok(())
    }
}

/// Signs in to both servers once, to see that the settings are right. If that
/// takes a new refresh token, the settings have it afterwards.
pub async fn check(s: &mut Settings) -> std::result::Result<(), (Side, net::Error)> {
    let rotated = Arc::new(Mutex::new(None));
    let keep = rotated.clone();
    let link = Link::new(s, move |token| *keep.lock().unwrap_or_else(PoisonError::into_inner) = Some(token.to_owned()));
    let out = sign_in(link).await;
    let token = rotated.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let (Auth::OAuth { tokens, .. }, Some(token)) = (&mut s.auth, token) {
        tokens.refresh = Some(token);
    }
    out
}

async fn sign_in(mut link: Link) -> std::result::Result<(), (Side, net::Error)> {
    let incoming = async {
        link.authorize(false).await?;
        match link.protocol {
            Incoming::Pop3 => Pop3Client::connect(&link.incoming).await?.quit().await,
            Incoming::Imap => {
                let mut imap = ImapClient::connect(&link.incoming).await?;
                imap.select("INBOX").await?;
                imap.logout().await;
                Ok(())
            }
        }
    };
    incoming.await.map_err(|e| (Side::Incoming, e))?;
    SmtpClient::connect(&link.smtp).await.map_err(|e| (Side::Smtp, e))?.quit().await;
    Ok(())
}
