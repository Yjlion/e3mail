// SPDX-License-Identifier: MPL-2.0
use std::pin::Pin;

use cxx_qt::{CxxQtType, Threading};
use cxx_qt_lib::QString;
use e3core::engine::{Account, Auth, Secret, Side, Status};
use e3core::mail;
use e3core::net::oauth::{SignInError, Tokens, known};
use e3core::net::tls::format_fingerprint;
use e3core::store::config;
use e3core::util::paths;

use crate::qobjects::MailApp;
use crate::value::{List, Map, list};
use crate::{session, shim, sign_in, words};

fn setting(key: &str) -> QString {
    QString::from(&session::read(|a| Ok(a.mailbox.config().get(key)?)))
}

fn state<T: Default>(f: impl FnOnce(&Status, usize) -> T) -> T {
    session::read(|a| {
        let s = a.state();
        Ok(f(&s.status, s.older))
    })
}

fn is_configured(a: &Account) -> bool {
    a.is_configured().unwrap_or(false)
}

impl MailApp {
    pub fn is_first_run_acknowledged(&self) -> bool {
        paths::first_run_marker(&session::data_dir()).exists()
    }

    pub fn acknowledge_first_run(self: Pin<&mut Self>) {
        let marker = paths::first_run_marker(&session::data_dir());
        if let Err(e) = std::fs::write(&marker, format!("{}\n", jiff::Timestamp::now())) {
            tracing::error!("{}: {e}", marker.display());
        }
        self.first_run_changed();
    }

    pub fn any_accounts(&self) -> bool {
        session::engine(|e| e.accounts().iter().any(is_configured)).unwrap_or(false)
    }

    pub fn account_list(&self) -> List {
        session::engine(|e| {
            list(e.accounts().iter().filter(|a| is_configured(a)).map(|a| {
                let config = a.mailbox.config();
                map! {
                    "id": a.id(),
                    "addr": config.get(config::ADDR).unwrap_or_default(),
                    "name": config.get(config::DISPLAY_NAME).unwrap_or_default(),
                    "status": words::status(&a.state().status).0,
                }
            }))
        })
        .unwrap_or_default()
    }

    pub fn selected_account(&self) -> i32 {
        session::engine(|e| e.selected()).unwrap_or(0)
    }

    pub fn selected_addr(&self) -> QString {
        setting(config::ADDR)
    }

    pub fn selected_name(&self) -> QString {
        setting(config::DISPLAY_NAME)
    }

    pub fn selected_status(&self) -> QString {
        state(|s, _| QString::from(words::status(s).0))
    }

    pub fn selected_status_detail(&self) -> QString {
        state(|s, _| QString::from(&words::status(s).1))
    }

    pub fn older_to_come(&self) -> i32 {
        state(|_, older| i32::try_from(older).unwrap_or(i32::MAX))
    }

    pub fn selected_provider(&self) -> QString {
        let auth = setting(config::AUTH).to_string();
        let provider = auth.strip_prefix("oauth:").and_then(known);
        provider.map(|p| QString::from(p.name)).unwrap_or_default()
    }

    pub fn refused(&self) -> Map {
        state(|s, _| match s {
            Status::Certificate { side, info } => map! {
                "server": side_name(*side),
                "fingerprint": format_fingerprint(&info.sha256),
            },
            _ => Map::default(),
        })
    }

    /// Accounts that did not open are not on the list; the person must hear
    /// of them.
    pub(super) fn say_what_is_closed(self: Pin<&mut Self>) {
        let why = session::engine(|e| e.closed().first().map(|(_, e)| words::open_error(e))).flatten();
        if let Some(why) = why {
            self.say(&tr!("MailApp", "An account could not be opened: %1", why));
        }
    }

    pub fn select_account(self: Pin<&mut Self>, id: i32) {
        let changed = session::engine(|e| {
            let before = e.selected();
            if let Err(e) = e.select(id) {
                tracing::error!("remembering the account: {e}");
            }
            e.selected() != before
        });
        if changed == Some(true) {
            self.switch_account();
        }
    }

    pub fn remove_account(mut self: Pin<&mut Self>, id: i32) {
        let removed = session::engine_and_runtime(|e, rt| rt.block_on(e.remove(id)));
        if let Some(Err(e)) = removed {
            tracing::error!("removing account {id}: {e}");
            self.as_mut().say(&tr!("MailApp", "The account's files could not all be removed: %1", e));
        }
        self.account_configured();
    }

    pub fn sync_now(self: Pin<&mut Self>) {
        session::engine(|e| {
            for a in e.accounts_mut() {
                if let Err(e) = session::sync(a) {
                    tracing::error!("fetching: {e}");
                }
            }
        });
    }

    pub fn trust_refused_certificate(self: Pin<&mut Self>) {
        self.restarting(async |a| a.trust_refused_certificate().await.map(drop));
    }

    pub fn forget_certificate(self: Pin<&mut Self>, server: &QString) {
        let side = if server.to_string() == "smtp" { Side::Smtp } else { Side::Incoming };
        self.restarting(async move |a| a.forget_certificate(side).await);
    }

    /// Something that ends the account's connections and makes new ones.
    fn restarting(mut self: Pin<&mut Self>, f: impl AsyncFnOnce(&mut Account) -> mail::Result<()>) {
        let done = session::engine_and_runtime(|e, rt| {
            let id = e.selected();
            e.account_mut(id).map(|a| rt.block_on(f(a)))
        });
        if let Some(Some(Err(e))) = done {
            self.as_mut().say(&words::mail_error(&e));
        }
        self.as_mut().status_changed();
        self.account_changed();
    }

    pub fn sign_in_again(mut self: Pin<&mut Self>) {
        let account = self.selected_account();
        let Some(Ok(settings)) = session::account(|a| a.settings()) else { return };
        // The client the account was set up with, so that renewing works.
        let Auth::OAuth { provider, .. } = settings.auth else { return };
        let (me, addr, name) = (self.qt_thread(), settings.addr, provider.name);
        self.as_mut().rust_mut().signing_in.spawn(async move {
            let browser = me.clone();
            let open = move |url: String| {
                let _ = browser.queue(move |_| open_in_browser(&url));
            };
            let out = sign_in::in_browser(*provider, &addr, open).await;
            let _ = me.queue(move |app| app.signed_in_again(account, &addr, name, out));
        });
    }

    fn signed_in_again(
        self: Pin<&mut Self>,
        account: i32,
        addr: &str,
        provider: &str,
        out: Result<Tokens, SignInError>,
    ) {
        let tokens = match out {
            Ok(tokens) => tokens,
            Err(e) => return self.say(&words::sign_in_error(&e, provider)),
        };
        if let Some(other) = sign_in::other(&tokens, addr) {
            return self.say(&tr!("MailApp", "You signed in as %1, not as %2.", other, addr));
        }
        let done = session::engine_and_runtime(|e, rt| {
            let a = e.account_mut(account)?;
            let stored = a.vault().write_now(Secret::OAuthRefresh, tokens.refresh.as_deref().unwrap_or_default());
            Some(stored.map_err(mail::Error::from).and_then(|()| rt.block_on(a.restart())))
        });
        if let Some(Some(Err(e))) = done {
            self.say(&words::mail_error(&e));
        }
    }
}

pub(super) fn open_in_browser(url: &str) {
    if !shim::ffi::open_in_browser(&QString::from(url)) {
        tracing::warn!("no browser opened");
    }
}

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Incoming => "in",
        Side::Smtp => "smtp",
    }
}
