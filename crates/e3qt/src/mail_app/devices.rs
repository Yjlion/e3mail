// SPDX-License-Identifier: MPL-2.0
//! The account's other devices, and pairing a new one (ADR 0010).

use std::pin::Pin;

use cxx_qt::{CxxQtThread, CxxQtType, Threading};
use cxx_qt_lib::QString;
use e3core::engine::Staged;
use e3core::engine::pairing::{self, Code, Offer, Progress};
use e3core::store::config;
use e3core::sync::devices;
use tokio::sync::oneshot;

use crate::qobjects::MailApp;
use crate::session::{self, Note};
use crate::shim::ffi;
use crate::value::{List, list};
use crate::{locale, words};

const NAME_LENGTH: usize = 64;

fn setting(key: &str) -> QString {
    QString::from(&session::read(|a| Ok(a.mailbox.config().get(key)?)))
}

/// Tells how far a copy has come, each percent once.
fn percent(p: Progress, last: &std::sync::atomic::AtomicI32) -> Option<i32> {
    let Progress::Copied { done, total } = p else { return None };
    let now = i32::try_from(done.saturating_mul(100) / total.max(1)).unwrap_or(100).min(100);
    (last.swap(now, std::sync::atomic::Ordering::Relaxed) != now).then_some(now)
}

impl MailApp {
    pub fn device_list(&self) -> List {
        session::read(|a| {
            let connected = a.devices().map(|d| d.connected()).unwrap_or_default();
            Ok(list(devices::list(&a.mailbox.db)?.iter().map(|d| {
                map! {
                    "id": &d.id,
                    "name": if d.name.is_empty() { tr!("MailApp", "Unnamed device") } else { d.name.clone() },
                    "online": connected.contains(&d.id),
                    "lastSeen": d.last_seen.map(|at| locale::short(locale::local(at))).unwrap_or_default(),
                }
            })))
        })
    }

    pub fn this_device(&self) -> QString {
        setting(config::DEVICE_NAME)
    }

    pub fn set_device_name(self: Pin<&mut Self>, name: QString) {
        let name: String = name.to_string().trim().chars().take(NAME_LENGTH).collect();
        session::read(|a| Ok(a.mailbox.config().set(config::DEVICE_NAME, &name)?));
        self.devices_changed();
    }

    pub fn remover(&self) -> QString {
        setting(config::P2PREMOVED_BY)
    }

    pub fn dismiss_removed(self: Pin<&mut Self>) {
        session::read(|a| Ok(a.mailbox.config().set(config::P2PREMOVED_BY, "")?));
        self.devices_changed();
    }

    pub fn relay_setting(&self) -> QString {
        setting(config::P2PRELAY)
    }

    pub fn set_relay(self: Pin<&mut Self>, relay: QString) {
        let relay = relay.to_string().trim().to_owned();
        if relay == self.relay_setting().to_string() {
            return;
        }
        session::engine_and_runtime(|e, rt| {
            let id = e.selected();
            let Some(a) = e.account_mut(id) else { return };
            if let Err(e) = a.mailbox.config().set(config::P2PRELAY, &relay) {
                tracing::error!("the relay is not stored: {e}");
            }
            // The endpoint starts again with it, if it was running.
            if a.devices().is_some() {
                rt.block_on(a.stop_devices());
                if let Err(e) = a.start_devices() {
                    tracing::error!("device sync does not start: {e}");
                }
            }
        });
        self.devices_changed();
    }

    pub fn default_device_name(&self) -> QString {
        // Set by scripts/screenshots.sh, so that no real one is pictured.
        match std::env::var("E3MAIL_DEVICE_NAME") {
            Ok(name) if !name.is_empty() => QString::from(&name),
            _ => ffi::machine_name(),
        }
    }

    pub fn remove_device(self: Pin<&mut Self>, id: &QString) {
        if let Some(Err(e)) = session::account(|a| a.remove_device(&id.to_string())) {
            self.say(&words::mail_error(&e));
        } else {
            self.devices_changed();
        }
    }

    pub fn start_pairing(mut self: Pin<&mut Self>) {
        self.as_mut().cancel_pairing();
        let name = self.default_device_name().to_string();
        let offer = session::engine(|e| {
            let id = e.selected();
            let a = e.account_mut(id)?;
            let config = a.mailbox.config();
            // The new device shows it.
            if config.get(config::DEVICE_NAME).is_ok_and(|n| n.is_empty()) {
                let _ = config.set(config::DEVICE_NAME, &name);
            }
            Some(a.offer())
        });
        let offer = match offer.flatten() {
            Some(Ok(offer)) => offer,
            Some(Err(e)) => return self.pairing_over(Err(e)),
            None => return,
        };
        let (answer, answered) = oneshot::channel();
        let me = self.qt_thread();
        let mut this = self.as_mut().rust_mut();
        this.pairing_answer = Some(answer);
        this.pairing.spawn(async move {
            let done = match offer.await {
                Ok(offer) => offered(offer, answered, &me).await,
                Err(e) => Err(e),
            };
            let _ = me.queue(|app| app.pairing_over(done));
        });
    }

    fn pairing_over(mut self: Pin<&mut Self>, done: pairing::Result<()>) {
        let message = done.as_ref().err().map(words::offer_error).unwrap_or_default();
        self.as_mut().rust_mut().pairing_answer = None;
        self.as_mut().pairing_finished(done.is_ok(), QString::from(&message));
        self.devices_changed();
    }

    pub fn allow_pairing(self: Pin<&mut Self>) {
        self.answer_pairing(true);
    }

    pub fn deny_pairing(self: Pin<&mut Self>) {
        self.answer_pairing(false);
    }

    fn answer_pairing(mut self: Pin<&mut Self>, allowed: bool) {
        if let Some(answer) = self.as_mut().rust_mut().pairing_answer.take() {
            // Too late if the other device is gone: that is reported.
            let _ = answer.send(allowed);
        }
    }

    pub fn cancel_pairing(mut self: Pin<&mut Self>) {
        let mut this = self.as_mut().rust_mut();
        this.pairing.stop();
        this.pairing_answer = None;
    }

    pub fn code_account(&self, code: &QString) -> QString {
        let code = code.to_string().parse::<Code>();
        QString::from(&code.map(|c| c.account).unwrap_or_default())
    }

    pub fn join_device(mut self: Pin<&mut Self>, code: &QString, device_name: &QString) -> bool {
        self.as_mut().cancel_join();
        let Ok(code) = code.to_string().parse::<Code>() else { return false };
        let root = session::engine(|e| (!e.has(&code.account)).then(|| e.root().to_path_buf()));
        let Some(Some(root)) = root else { return false };
        let mut name = device_name.to_string().trim().to_owned();
        if name.is_empty() {
            name = self.default_device_name().to_string();
        }
        let me = self.qt_thread();
        self.as_mut().rust_mut().joining.spawn(async move {
            let last = std::sync::atomic::AtomicI32::new(-1);
            let tell = |p| {
                let _ = match percent(p, &last) {
                    Some(n) => me.queue(move |app| app.join_progress(n)),
                    None if p == Progress::Asked => me.queue(|app| app.join_waiting()),
                    None => Ok(()),
                };
            };
            let staged = pairing::join(&root, &code, &name, tell).await;
            let _ = me.queue(|app| app.joined(staged));
        });
        true
    }

    fn joined(mut self: Pin<&mut Self>, staged: pairing::Result<Staged>) {
        let failed = match staged {
            Err(e) => Some(words::join_error(&e)),
            Ok(staged) => session::take_in(staged).err(),
        };
        if failed.is_none() {
            session::announce(Note::Configured);
        }
        self.as_mut().join_finished(failed.is_none(), QString::from(&failed.unwrap_or_default()));
    }

    pub fn cancel_join(mut self: Pin<&mut Self>) {
        self.as_mut().rust_mut().joining.stop();
    }
}

/// From the code to the copy. Dropped, it takes the code back.
async fn offered(offer: Offer, answered: oneshot::Receiver<bool>, me: &CxxQtThread<MailApp>) -> pairing::Result<()> {
    let code = offer.code().to_string();
    let _ = me.queue(move |app| app.pairing_ready(QString::from(&code)));
    let who = offer.requested().await?;
    let name = who.name.clone();
    let _ = me.queue(move |app| {
        let name = if name.is_empty() { tr!("e3::PairingOffer", "Another device") } else { name };
        app.pairing_requested(QString::from(&name));
    });
    let allowed = tokio::select! {
        allowed = answered => allowed.unwrap_or(false),
        () = who.gone() => return Err(pairing::Error::Refused),
    };
    if !allowed {
        who.deny();
        return Err(pairing::Error::Denied);
    }
    let last = std::sync::atomic::AtomicI32::new(-1);
    who.allow(|p| {
        if let Some(n) = percent(p, &last) {
            let _ = me.queue(move |app| app.pairing_progress(n));
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicI32;

    use super::*;

    #[test]
    fn each_percent_once() {
        let last = AtomicI32::new(-1);
        let of = |done, total| percent(Progress::Copied { done, total }, &last);
        assert_eq!(of(0, 0), Some(0));
        assert_eq!(of(1, 1000), None);
        assert_eq!(of(500, 1000), Some(50));
        assert_eq!(of(1000, 1000), Some(100));
        assert_eq!(percent(Progress::Asked, &last), None);
    }
}
