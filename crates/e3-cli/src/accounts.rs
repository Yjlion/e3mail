// SPDX-License-Identifier: MPL-2.0
//! Accounts, their servers, and what guards them.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use e3core::engine::autoconfig::{self, Found, Place, Source};
use e3core::engine::{Account, Auth, Endpoint, Engine, Guard, Incoming, Settings, at_rest};
use e3core::mail::{Tag, search};
use e3core::net::imap::ImapClient;
use e3core::net::pop3::Pop3Client;
use e3core::net::smtp::SmtpClient;
use e3core::net::{Credentials, Error, Security, Server, Trust, oauth, tls};
use e3core::sync;
use serde_json::{Map, Value, json};

use crate::args::{Add, Secure, Speaks};
use crate::{english, print, sign_in};

fn protocol(p: Incoming) -> &'static str {
    match p {
        Incoming::Imap => "imap",
        Incoming::Pop3 => "pop3",
    }
}

pub async fn discover(addr: &str) -> Result<ExitCode> {
    if !addr.contains('@') {
        bail!("{addr} is not an address");
    }
    let found = autoconfig::lookup(addr).await;
    let server = |protocol: &str, p: &Place| {
        json!({"protocol": protocol, "host": p.host, "port": p.port, "security": p.security.as_str(),
               "username": p.user})
    };
    let source = found.source.map_or("", |s| match s {
        Source::Provider => "provider",
        Source::Ispdb => "ispdb",
        Source::Autodiscover => "autodiscover",
        Source::Srv => "srv",
        Source::Mx => "mx",
        Source::Guess => "guess",
    });
    print(&json!({
        "source": source,
        "needs_review": found.needs_review,
        "incoming": found.incoming.iter().map(|(p, at)| server(protocol(*p), at)).collect::<Vec<_>>(),
        "smtp": found.smtp.as_ref().map(|at| server("smtp", at)),
    }))?;
    Ok(ExitCode::SUCCESS)
}

pub async fn certificate(speaks: Speaks, host: String, port: u16, security: Secure) -> Result<ExitCode> {
    let look = |trust| async {
        let server = Server {
            host: host.clone(),
            port,
            security: security.into(),
            user: String::new(),
            credentials: Credentials::None,
            trust,
        };
        match speaks {
            Speaks::Imap => ImapClient::connect(&server).await.map(drop),
            Speaks::Pop3 => Pop3Client::connect(&server).await.map(drop),
            Speaks::Smtp => SmtpClient::connect(&server).await.map(drop),
        }
    };
    if matches!(security, Secure::Plain) {
        bail!("there is no certificate without TLS");
    }
    // First as the system sees it. If it is content, a pin that matches
    // nothing has the certificate shown all the same.
    let info = match look(Trust::System).await {
        Err(Error::Certificate(info)) => info,
        _ => match look(Trust::Pinned("0".repeat(64))).await {
            Err(Error::Certificate(info)) => info,
            Err(e) => return Err(e.into()),
            Ok(()) => bail!("the server showed no certificate"),
        },
    };
    let problems: Vec<_> = info.problem.iter().map(|p| format!("{p:?}")).collect();
    print(&json!({
        "sha256": info.sha256,
        "fingerprint": tls::format_fingerprint(&info.sha256),
        "subject": info.subject,
        "issuer": info.issuer,
        "expires": info.expires.map(english::iso),
        "trusted_by_tls": problems.is_empty(),
        "problems": problems,
    }))?;
    Ok(ExitCode::SUCCESS)
}

fn usual_port(p: Speaks, security: Security) -> u16 {
    match (p, security) {
        (Speaks::Imap, Security::Tls) => 993,
        (Speaks::Imap, _) => 143,
        (Speaks::Pop3, Security::Tls) => 995,
        (Speaks::Pop3, _) => 110,
        (Speaks::Smtp, Security::Tls) => 465,
        (Speaks::Smtp, _) => 587,
    }
}

/// What was given, and the rest as it was found.
fn endpoint(
    speaks: Speaks,
    given: (Option<String>, Option<u16>, Option<Secure>),
    found: Option<&Place>,
    trust: Trust,
) -> Endpoint {
    let (host, port, security) = given;
    let found = found.filter(|_| host.is_none());
    let security = security.map(Security::from).or(found.map(|f| f.security)).unwrap_or_default();
    let port = port.or(found.map(|f| f.port)).unwrap_or(usual_port(speaks, security));
    let user = found.map(|f| f.user.clone()).unwrap_or_default();
    Endpoint { host: host.or(found.map(|f| f.host.clone())).unwrap_or_default(), port, security, user, trust }
}

pub async fn add(engine: &mut Engine, a: Add) -> Result<ExitCode> {
    if !a.addr.contains('@') {
        bail!("{} is not an address", a.addr);
    }
    let trust = |pin: &Option<String>| -> Result<Trust> {
        Ok(match pin {
            _ if a.insecure => Trust::Anything,
            None => Trust::System,
            Some(pin) => Trust::Pinned(
                tls::normalize_fingerprint(pin).context("a certificate's SHA-256 has 64 hexadecimal digits")?,
            ),
        })
    };
    let trust = (trust(&a.in_cert)?, trust(&a.smtp_cert)?);
    let given = a.in_host.is_some() && a.smtp_host.is_some();
    let found = if given { Found::default() } else { autoconfig::lookup(&a.addr).await };
    if found.needs_review {
        // Only DNS says so, which anybody on the way can change (RFC 6186).
        let hosts = found.incoming.iter().map(|(_, p)| p).chain(&found.smtp);
        let hosts: Vec<_> = hosts.map(|p| &*p.host).collect();
        bail!(
            "these servers were found, but are not in the address's domain: {}. If they are right, give them with \
             --in-host and --smtp-host",
            hosts.join(", ")
        );
    }
    let wanted = Incoming::from(a.protocol);
    let incoming = found.incoming.iter().find(|(p, _)| *p == wanted).map(|(_, at)| at);
    if a.in_host.is_none() && incoming.is_none() || a.smtp_host.is_none() && found.smtp.is_none() {
        bail!("no servers were found for this address; give them with --in-host and --smtp-host");
    }
    let speaks = if wanted == Incoming::Imap { Speaks::Imap } else { Speaks::Pop3 };
    let auth = match a.oauth.as_deref() {
        None => Auth::Password { incoming: a.password.unwrap_or_default(), smtp: String::new() },
        Some(id) => {
            let provider = oauth::provider(id).with_context(|| {
                format!("this build cannot sign in with {id}; set E3MAIL_OAUTH_{}_ID", id.to_uppercase())
            })?;
            let tokens = sign_in(provider.clone(), &a.addr).await?;
            if let Some(email) = tokens.email.as_ref().filter(|e| !e.eq_ignore_ascii_case(&a.addr)) {
                bail!("signed in as {email}, not {}", a.addr);
            }
            Auth::OAuth { provider: Box::new(provider), tokens }
        }
    };
    let settings = Settings {
        addr: a.addr,
        display_name: a.name,
        protocol: wanted,
        incoming: endpoint(speaks, (a.in_host, a.in_port, a.in_security), incoming, trust.0),
        smtp: endpoint(Speaks::Smtp, (a.smtp_host, a.smtp_port, a.smtp_security), found.smtp.as_ref(), trust.1),
        auth,
    };
    let account = engine.create()?;
    account.configure(&settings)?;
    print(&json!({
        "id": account.id(),
        "addr": account.settings()?.addr,
        "password_stored_in": if account.secrets_in_keyring()? { "keyring" } else { "database" },
    }))?;
    Ok(ExitCode::SUCCESS)
}

pub fn list(engine: &Engine) -> Result<ExitCode> {
    let mut out = Vec::new();
    for a in engine.accounts() {
        let s = a.settings()?;
        out.push(json!({"id": a.id(), "addr": s.addr, "protocol": protocol(s.protocol),
                        "selected": a.id() == engine.selected()}));
    }
    print(&out.into())?;
    Ok(ExitCode::SUCCESS)
}

pub fn at_rest(engine: &Engine) -> Result<ExitCode> {
    let mut out = Vec::new();
    for a in engine.accounts() {
        let key = match at_rest::guard(a.dir())? {
            Some(Guard::Keyring) => "keyring",
            Some(Guard::Passphrase) => "passphrase",
            Some(Guard::None) | None => "beside the mail",
        };
        out.push(json!({"id": a.id(), "addr": a.settings()?.addr, "key": key}));
    }
    print(&out.into())?;
    Ok(ExitCode::SUCCESS)
}

pub fn set_passphrase(engine: &mut Engine) -> Result<ExitCode> {
    // Empty is an answer, and not there is most likely a mistake.
    let new = std::env::var("E3MAIL_NEW_PASSPHRASE").context("set E3MAIL_NEW_PASSPHRASE; empty removes it")?;
    engine.set_passphrase(&new)?;
    at_rest(engine)
}

pub async fn sync(a: &mut Account) -> Result<ExitCode> {
    let round = a.pass()?.once().await?;
    let db = &a.mailbox.db;
    print(&json!({
        "older_remaining": round.older,
        "inbox": search::count(db, Tag::Inbox, false)?,
        "unread": search::count(db, Tag::Inbox, true)?,
        "unverified": search::count(db, Tag::Unverified, false)?,
    }))?;
    // Mail came in all the same.
    if let Some(e) = round.unsent {
        bail!("mail was fetched, but none can be sent: {e}");
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn run(a: &mut Account, seconds: u64) -> Result<ExitCode> {
    a.start()?;
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let mut paths = Map::new();
    for d in sync::devices::list(&a.mailbox.db)? {
        let path = a.devices().and_then(|devices| devices.path(&d.id));
        if let Some(path) = path {
            let path = if path == sync::node::Path::Relay { "relay" } else { "direct" };
            paths.insert(d.id, path.into());
        }
    }
    let (status, detail) = english::status(&a.state().status);
    a.stop().await;
    print(&json!({"status": status, "detail": detail, "paths": Value::from(paths)}))?;
    Ok(ExitCode::SUCCESS)
}
