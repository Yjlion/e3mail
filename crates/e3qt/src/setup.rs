// SPDX-License-Identifier: MPL-2.0
//! The form that adds a mailbox: it suggests servers, and signs in to them
//! before anything is saved.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::pin::Pin;

use cxx_qt::{CxxQtType, Threading};
use cxx_qt_lib::QString;
use e3core::engine::autoconfig::{self, Found, Place, Source};
use e3core::engine::{Auth, Endpoint, Incoming, Settings, Side, check};
use e3core::net::oauth::{self, Provider, SignInError, Tokens};
use e3core::net::tls::{CertInfo, format_fingerprint};
use e3core::net::{self, Security, Trust};

use crate::session::{self, Note, Task};
use crate::value::Map;
use crate::{locale, shim, sign_in, words};

pub use ffi::SetupController;

#[cxx_qt::bridge]
pub mod ffi {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qmap.h");
        type QMap_QString_QVariant = cxx_qt_lib::QMap<cxx_qt_lib::QMapPair_QString_QVariant>;
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    // For the tests: QML makes its own.
    #[namespace = "rust::cxxqtlib1"]
    unsafe extern "C++" {
        include!("cxx-qt-lib/common.h");
        #[cxx_name = "make_unique"]
        fn new_setup() -> UniquePtr<SetupController>;
    }

    #[auto_cxx_name]
    unsafe extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(QString, addr, READ, WRITE = set_addr, NOTIFY = addr_changed)]
        #[qproperty(QString, password)]
        #[qproperty(QString, display_name)]
        // "imap" or "pop3".
        #[qproperty(QString, protocol)]
        #[qproperty(QString, in_host)]
        #[qproperty(i32, in_port)]
        #[qproperty(QString, in_security)]
        #[qproperty(QString, smtp_host)]
        #[qproperty(i32, smtp_port)]
        #[qproperty(QString, smtp_security)]
        #[qproperty(bool, show_servers)]
        // Where the servers' settings came from, and whether to check them.
        #[qproperty(QString, suggestion_note)]
        #[qproperty(bool, busy, READ, NOTIFY = busy_changed)]
        #[qproperty(QString, error, READ, NOTIFY = busy_changed)]
        // A certificate TLS does not trust, waiting for a decision: {server
        // ("in", "smtp"), host, port, fingerprint, subject, issuer, expires,
        // problems, changed}; empty when there is none (ADR 0017).
        #[qproperty(QMap_QString_QVariant, untrusted_certificate, READ = certificate, NOTIFY = busy_changed)]
        // OAuth 2 (ADR 0019): who signs in for this address, "Google" or
        // "Microsoft", empty when nobody does or this build has no client ID
        // for them; and whether the person has.
        #[qproperty(QString, oauth_provider, READ = provider_name, NOTIFY = addr_changed)]
        #[qproperty(bool, signed_in, READ = is_signed_in, NOTIFY = addr_changed)]
        type SetupController = super::SetupControllerRust;

        #[qsignal]
        fn addr_changed(self: Pin<&mut SetupController>);
        #[qsignal]
        fn busy_changed(self: Pin<&mut SetupController>);
        #[qsignal]
        fn done(self: Pin<&mut SetupController>, account_id: i32);

        fn set_addr(self: Pin<&mut SetupController>, addr: QString);
        fn certificate(self: &SetupController) -> QMap_QString_QVariant;
        fn provider_name(self: &SetupController) -> QString;
        fn is_signed_in(self: &SetupController) -> bool;

        /// Opens the provider's sign-in in the browser. When it comes back
        /// the account is checked and added, as `submit` does.
        #[qinvokable]
        fn sign_in(self: Pin<&mut SetupController>);
        /// Fills in the servers for the address. They can still be edited.
        #[qinvokable]
        fn suggest(self: Pin<&mut SetupController>);
        #[qinvokable]
        fn use_protocol(self: Pin<&mut SetupController>, protocol: &QString);
        /// Signs in to the servers, then adds the account.
        #[qinvokable]
        fn submit(self: Pin<&mut SetupController>);
        /// Trusts the certificate shown, for its server only, and tries
        /// again.
        #[qinvokable]
        fn trust_certificate(self: Pin<&mut SetupController>);
    }

    impl cxx_qt::Threading for SetupController {}
}

pub struct SetupControllerRust {
    addr: QString,
    password: QString,
    display_name: QString,
    protocol: QString,
    in_host: QString,
    in_port: i32,
    in_security: QString,
    smtp_host: QString,
    smtp_port: i32,
    smtp_security: QString,
    show_servers: bool,
    suggestion_note: QString,
    busy: bool,
    error: QString,
    /// Refused, and shown.
    refused: Option<(Side, Box<CertInfo>)>,
    /// Trusted, each for one server.
    pins: HashMap<(String, u16), String>,
    /// The address the suggestions are for.
    suggested_for: String,
    found: Found,
    in_user: String,
    looking: Task,
    is_looking: bool,
    /// Connect was pressed meanwhile.
    submit_after: bool,
    /// The address that signed in, with whom, and what it got.
    sign_in: Option<(String, Provider, Tokens)>,
    working: Task,
}

impl Default for SetupControllerRust {
    fn default() -> Self {
        let tls = || QString::from(Security::Tls.as_str());
        Self {
            addr: QString::default(),
            password: QString::default(),
            display_name: QString::default(),
            protocol: QString::from("imap"),
            in_host: QString::default(),
            in_port: 993,
            in_security: tls(),
            smtp_host: QString::default(),
            smtp_port: 465,
            smtp_security: tls(),
            show_servers: false,
            suggestion_note: QString::default(),
            busy: false,
            error: QString::default(),
            refused: None,
            pins: HashMap::new(),
            suggested_for: String::new(),
            found: Found::default(),
            in_user: String::new(),
            looking: Task::default(),
            is_looking: false,
            submit_after: false,
            sign_in: None,
            working: Task::default(),
        }
    }
}

fn is_pop(protocol: &QString) -> Incoming {
    if protocol.to_string() == "pop3" { Incoming::Pop3 } else { Incoming::Imap }
}

fn domain(addr: &str) -> String {
    addr.rsplit_once('@').map_or("", |(_, d)| d).trim().to_lowercase()
}

/// What it is, for the person to weigh.
fn note(source: Option<Source>) -> String {
    match source {
        Some(Source::Provider) => tr!("SetupController", "Server settings from your provider."),
        Some(Source::Ispdb) => tr!("SetupController", "Server settings from Thunderbird's provider database."),
        Some(Source::Autodiscover) => {
            tr!("SetupController", "Server settings from your provider's Autodiscover service.")
        }
        Some(Source::Mx) => tr!(
            "SetupController",
            "Server settings of the service that receives your domain's mail. Check them before connecting."
        ),
        Some(Source::Srv) => tr!("SetupController", "Server settings from DNS. Check them before connecting."),
        Some(Source::Guess) | None => {
            tr!("SetupController", "Server settings guessed from the address. Check them before connecting.")
        }
    }
}

impl SetupController {
    fn address(&self) -> String {
        self.addr.to_string().trim().to_owned()
    }

    pub fn set_addr(mut self: Pin<&mut Self>, addr: QString) {
        if addr != self.addr {
            self.as_mut().rust_mut().addr = addr;
            self.addr_changed();
        }
    }

    fn provider(&self) -> Option<Provider> {
        let issuer = self.found.oauth_issuer.as_deref();
        issuer.and_then(oauth::for_issuer).or_else(|| oauth::for_domain(&domain(&self.address())))
    }

    pub fn provider_name(&self) -> QString {
        self.provider().map(|p| QString::from(p.name)).unwrap_or_default()
    }

    /// What signing in gave, if it was for the address that is there now.
    fn tokens(&self) -> Option<(&Provider, &Tokens)> {
        let (who, provider, tokens) = self.sign_in.as_ref()?;
        who.eq_ignore_ascii_case(&self.address()).then_some((provider, tokens))
    }

    pub fn is_signed_in(&self) -> bool {
        self.tokens().is_some()
    }

    pub fn certificate(&self) -> Map {
        let Some((side, c)) = &self.refused else { return Map::default() };
        map! {
            "server": if *side == Side::Smtp { "smtp" } else { "in" },
            "host": &c.host,
            "port": i32::from(c.port),
            "fingerprint": format_fingerprint(&c.sha256),
            "subject": &c.subject,
            "issuer": &c.issuer,
            "expires": c.expires.map(|t| locale::short_date(locale::local(t).date())).unwrap_or_default(),
            "problems": words::certificate_problem(c),
            "changed": c.pin_changed(),
        }
    }

    fn set_busy(self: Pin<&mut Self>, busy: bool) {
        self.show(busy, "", None);
    }

    fn show(mut self: Pin<&mut Self>, busy: bool, error: &str, refused: Option<(Side, Box<CertInfo>)>) {
        let mut this = self.as_mut().rust_mut();
        this.busy = busy;
        this.error = QString::from(error);
        this.refused = refused;
        self.busy_changed();
    }

    pub fn suggest(mut self: Pin<&mut Self>) {
        let addr = self.address();
        if !addr.contains('@') || addr == self.suggested_for {
            return;
        }
        let me = self.qt_thread();
        let mut this = self.as_mut().rust_mut();
        this.suggested_for.clone_from(&addr);
        this.is_looking = true;
        this.looking.spawn(async move {
            let found = autoconfig::lookup(&addr).await;
            let _ = me.queue(move |form| form.suggested(&addr, found));
        });
        self.set_busy(true);
    }

    fn suggested(mut self: Pin<&mut Self>, addr: &str, found: Found) {
        // Another address has been entered since.
        if addr != self.suggested_for {
            return;
        }
        // Servers known only from DNS, which nobody vouches for, are shown
        // before anything connects to them.
        let review = found.needs_review && !self.show_servers;
        let smtp = found.smtp.clone();
        self.as_mut().set_suggestion_note(QString::from(&note(found.source)));
        if found.needs_review {
            self.as_mut().set_show_servers(true);
        }
        let mut this = self.as_mut().rust_mut();
        this.is_looking = false;
        this.found = found;
        let submit = std::mem::take(&mut this.submit_after);
        let protocol = self.protocol.clone();
        self.as_mut().use_protocol(&protocol);
        if let Some(s) = smtp {
            self.as_mut().set_smtp_host(QString::from(&s.host));
            self.as_mut().set_smtp_port(i32::from(s.port));
            self.as_mut().set_smtp_security(QString::from(s.security.as_str()));
        }
        // The provider may be known only now.
        self.as_mut().addr_changed();
        self.as_mut().set_busy(false);
        if submit && !review {
            self.submit();
        }
    }

    pub fn use_protocol(mut self: Pin<&mut Self>, protocol: &QString) {
        let wanted = is_pop(protocol);
        let known = self.found.incoming.iter().find(|(p, _)| *p == wanted).map(|(_, place)| place.clone());
        let place = known.unwrap_or_else(|| {
            let (name, port) = if wanted == Incoming::Pop3 { ("pop", 995) } else { ("imap", 993) };
            Place {
                host: format!("{name}.{}", domain(&self.address())),
                port,
                security: Security::Tls,
                user: String::new(),
                oauth: false,
            }
        });
        self.as_mut().set_protocol(protocol.clone());
        self.as_mut().set_in_host(QString::from(&place.host));
        self.as_mut().set_in_port(i32::from(place.port));
        self.as_mut().set_in_security(QString::from(place.security.as_str()));
        self.as_mut().rust_mut().in_user = place.user;
    }

    pub fn sign_in(mut self: Pin<&mut Self>) {
        let addr = self.address();
        let Some(provider) = self.provider().filter(|_| addr.contains('@')) else { return };
        let me = self.qt_thread();
        self.as_mut().rust_mut().working.spawn(async move {
            let browser = me.clone();
            let open = move |url: String| {
                let _ = browser.queue(move |_| {
                    shim::ffi::open_in_browser(&QString::from(&url));
                });
            };
            let out = sign_in::in_browser(provider.clone(), &addr, open).await;
            let _ = me.queue(move |form| form.came_back(addr, provider, out));
        });
        self.set_busy(true);
    }

    fn came_back(mut self: Pin<&mut Self>, addr: String, provider: Provider, out: Result<Tokens, SignInError>) {
        let tokens = match out {
            Ok(tokens) => tokens,
            Err(e) => return self.show(false, &words::sign_in_error(&e, provider.name), None),
        };
        if let Some(other) = sign_in::other(&tokens, &addr) {
            let problem = tr!(
                "SetupController",
                "You signed in as %1, not as %2. Sign in with the account of the address you are adding.",
                other,
                addr
            );
            return self.show(false, &problem, None);
        }
        self.as_mut().rust_mut().sign_in = Some((addr, provider, tokens));
        self.as_mut().addr_changed();
        self.submit();
    }

    fn endpoint(&self, host: &QString, port: i32, security: &QString, user: String) -> Endpoint {
        let host = host.to_string().trim().to_owned();
        let port = u16::try_from(port).unwrap_or(0);
        let pin = self.pins.get(&(host.clone(), port));
        Endpoint {
            port,
            security: Security::from_setting(&security.to_string()),
            user,
            trust: pin.map_or(Trust::System, |p| Trust::Pinned(p.clone())),
            host,
        }
    }

    fn settings(&self) -> Settings {
        let smtp_user = self.found.smtp.as_ref().map(|s| s.user.clone()).unwrap_or_default();
        let auth = match self.tokens() {
            Some((provider, tokens)) => Auth::OAuth { provider: Box::new(provider.clone()), tokens: tokens.clone() },
            None => Auth::Password { incoming: self.password.to_string(), smtp: String::new() },
        };
        Settings {
            addr: self.address(),
            display_name: self.display_name.to_string().trim().to_owned(),
            protocol: is_pop(&self.protocol),
            incoming: self.endpoint(&self.in_host, self.in_port, &self.in_security, self.in_user.clone()),
            smtp: self.endpoint(&self.smtp_host, self.smtp_port, &self.smtp_security, smtp_user),
            auth,
        }
    }

    pub fn submit(mut self: Pin<&mut Self>) {
        if !self.address().contains('@') || (self.password.is_empty() && !self.is_signed_in()) {
            return self.show(false, &tr!("SetupController", "Enter your email address and password."), None);
        }
        // The servers are about to be filled in: sign in to those.
        if self.is_looking {
            self.as_mut().rust_mut().submit_after = true;
            return;
        }
        let mut settings = self.settings();
        let me = self.qt_thread();
        self.as_mut().rust_mut().working.spawn(async move {
            let out = check(&mut settings).await;
            let _ = me.queue(move |form| form.checked(&settings, out));
        });
        self.set_busy(true);
    }

    fn checked(mut self: Pin<&mut Self>, settings: &Settings, out: Result<(), (Side, net::Error)>) {
        let (side, e) = match out {
            Ok(()) => return self.add(settings),
            Err(e) => e,
        };
        let net::Error::Certificate(info) = e else {
            self.as_mut().set_show_servers(true);
            return self.show(false, &words::net_error(&e), None);
        };
        // The certificate just trusted for this host serves its other port
        // too.
        let trusted = |((host, _), pin): (&(String, u16), &String)| *host == info.host && *pin == info.sha256;
        if !info.pin_changed() && self.pins.iter().any(trusted) {
            return self.trust(side, &info);
        }
        self.as_mut().set_show_servers(true);
        self.show(false, &words::certificate(&info), Some((side, info)));
    }

    pub fn trust_certificate(mut self: Pin<&mut Self>) {
        if let Some((side, info)) = self.as_mut().rust_mut().refused.take() {
            self.trust(side, &info);
        }
    }

    fn trust(mut self: Pin<&mut Self>, side: Side, info: &CertInfo) {
        let settings = self.settings();
        let at = if side == Side::Smtp { settings.smtp } else { settings.incoming };
        // As the form has it: that is what it is looked up by.
        self.as_mut().rust_mut().pins.insert((at.host, at.port), info.sha256.clone());
        self.submit();
    }

    fn add(self: Pin<&mut Self>, settings: &Settings) {
        let added = session::engine(|e| {
            let a = e.create().map_err(|e| words::engine_error(&e))?;
            a.configure(settings).and_then(|()| session::start(a)).map_err(|e| words::mail_error(&e))?;
            Ok::<_, String>(a.id())
        });
        match added {
            Some(Ok(id)) => {
                session::announce(Note::Configured);
                let mut me = self;
                me.as_mut().set_busy(false);
                me.done(id);
            }
            Some(Err(why)) => self.show(false, &why, None),
            None => {}
        }
    }
}
