// SPDX-License-Identifier: MPL-2.0
//! Everything the UI reads and does, for the selected account. The methods
//! are documented where QML sees them, in `qobjects`.

mod accounts;
mod calendar;
mod contacts;
mod devices;
mod messages;
mod settings;

use std::pin::Pin;
use std::time::Duration;

use cxx::UniquePtr;
use cxx_qt::{CxxQtType, Initialize, Threading};
use cxx_qt_lib::QString;
use e3core::engine::Event;
use e3core::mail::{self, Direction, Tag, Write, search};
use e3core::util::now_ms;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::oneshot;

use crate::qobjects::{MailApp, MessageListModel, ffi};
use crate::session::{self, Note, Task, Timer};
use crate::value::{List, Map};
use crate::{locale, words};

/// How long changes are gathered before the screen is read again.
const GATHER: Duration = Duration::from_millis(120);
/// A timer never sleeps longer, so that a clock that was set is noticed.
const LONGEST_SLEEP_MS: i64 = 24 * 3600 * 1000;

pub struct MailAppRust {
    pub(crate) version: QString,
    pub(crate) portable: bool,
    pub(crate) pairing_prefix: QString,
    /// Empty while a label is shown.
    pub(crate) current_tag: QString,
    pub(crate) current_label_id: i64,
    pub(crate) search_text: QString,
    pub(crate) messages: UniquePtr<MessageListModel>,
    pub(crate) labels: List,
    pub(crate) counts: Map,
    pub(crate) signatures: List,
    pub(crate) default_signature: QString,
    pub(crate) selected_message_id: i64,
    pub(crate) thread: List,
    pub(crate) refreshing: bool,
    pub(crate) refresh_timer: Timer,
    /// Wakes when the next disappearing message is due (ADR 0022).
    pub(crate) expiry_timer: Timer,
    /// Wakes for the next calendar reminder (ADR 0025).
    pub(crate) reminder_timer: Timer,
    pub(crate) events: Task,
    pub(crate) pairing: Task,
    /// What the person says to the device that wants to join.
    pub(crate) pairing_answer: Option<oneshot::Sender<bool>>,
    pub(crate) joining: Task,
    pub(crate) signing_in: Task,
}

impl Default for MailAppRust {
    fn default() -> Self {
        let exe = std::env::current_exe().ok();
        Self {
            version: QString::from(option_env!("E3MAIL_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))),
            portable: exe.as_deref().and_then(|p| p.parent()).is_some_and(e3core::util::paths::is_portable),
            pairing_prefix: QString::from(e3core::engine::pairing::PREFIX),
            current_tag: QString::from(<&str>::from(Tag::Inbox)),
            current_label_id: 0,
            search_text: QString::default(),
            messages: ffi::new_message_list(),
            labels: List::default(),
            counts: Map::default(),
            signatures: List::default(),
            default_signature: QString::default(),
            selected_message_id: 0,
            thread: List::default(),
            refreshing: false,
            refresh_timer: Timer::default(),
            expiry_timer: Timer::default(),
            reminder_timer: Timer::default(),
            events: Task::default(),
            pairing: Task::default(),
            pairing_answer: None,
            joining: Task::default(),
            signing_in: Task::default(),
        }
    }
}

impl Initialize for MailApp {
    fn initialize(mut self: Pin<&mut Self>) {
        self.as_mut().follow_engine();
        let me = self.qt_thread();
        session::listen(move |note| match note {
            Note::Configured => me.queue(|app| app.account_configured()).is_ok(),
            Note::Backups => !me.is_destroyed(),
        });
        self.as_mut().switch_account();
        // Once someone listens to `notify`.
        let _ = self.qt_thread().queue(|app| app.say_what_is_closed());
    }
}

/// The next time a timer is for, as a wait from now.
fn wait_until(next: Option<i64>) -> Option<Duration> {
    // A little late rather than a little early.
    let ms = (next? - now_ms() + 500).clamp(0, LONGEST_SLEEP_MS);
    Some(Duration::from_millis(ms.unsigned_abs()))
}

impl MailApp {
    fn say(self: Pin<&mut Self>, message: &str) {
        self.notify(QString::from(message));
    }

    /// Changes the selected account's mailbox, and says so when it fails.
    /// None then, and without an account.
    fn write<T>(self: Pin<&mut Self>, f: impl FnOnce(&mut Write<'_>) -> mail::Result<T>) -> Option<T> {
        let done = session::account(|a| {
            let out = a.mailbox.write(f)?;
            a.changed();
            Ok(out)
        });
        match done? {
            Ok(out) => Some(out),
            Err(e) => {
                tracing::warn!("changing the mailbox: {e}");
                self.say(&words::mail_error(&e));
                None
            }
        }
    }

    fn follow_engine(mut self: Pin<&mut Self>) {
        let Some(mut events) = session::engine(|e| e.subscribe()) else { return };
        let me = self.qt_thread();
        self.as_mut().rust_mut().events.spawn(async move {
            loop {
                let queued = match events.recv().await {
                    Ok((account, event)) => me.queue(move |app| app.on_event(account, &event)),
                    // Too much happened to say what: everything is read again.
                    Err(RecvError::Lagged(_)) => me.queue(|app| app.on_anything()),
                    Err(RecvError::Closed) => return,
                };
                if queued.is_err() {
                    return;
                }
            }
        });
    }

    fn on_event(mut self: Pin<&mut Self>, account: i32, event: &Event) {
        let shown = self.selected_account() == account;
        match event {
            Event::Changed | Event::Sent(_) if shown => self.schedule_refresh(),
            Event::Changed | Event::Sent(_) => {
                self.as_mut().arm_expiry();
                self.arm_reminder();
            }
            Event::NewMail(id) => {
                self.as_mut().announce_mail(account, *id);
                if shown {
                    self.schedule_refresh();
                }
            }
            Event::Older(_) if shown => self.status_changed(),
            Event::Older(_) => {}
            Event::Status(_) => {
                self.as_mut().accounts_changed();
                if shown {
                    self.as_mut().status_changed();
                    self.devices_changed();
                }
            }
            Event::Devices if shown => self.devices_changed(),
            Event::Devices => {}
            Event::Backup => session::announce(Note::Backups),
        }
    }

    fn on_anything(mut self: Pin<&mut Self>) {
        self.as_mut().accounts_changed();
        self.as_mut().status_changed();
        self.as_mut().devices_changed();
        session::announce(Note::Backups);
        self.schedule_refresh();
    }

    /// Our own mail from another device is filed as sent, not announced.
    fn announce_mail(self: Pin<&mut Self>, account: i32, id: i64) {
        let found = session::engine(|e| {
            let a = e.account(account)?;
            let addr = a.mailbox.config().get(e3core::store::config::ADDR).ok()?;
            Some((addr, search::detail(&a.mailbox.db, id).ok()??))
        });
        if let Some((addr, m)) = found.flatten()
            && m.direction == Direction::Incoming
        {
            let from = QString::from(words::name_of(&m.from));
            self.new_mail(account, QString::from(&addr), id, from, QString::from(&m.subject));
        }
    }

    fn schedule_refresh(mut self: Pin<&mut Self>) {
        if self.refreshing {
            return;
        }
        let me = self.qt_thread();
        let mut this = self.as_mut().rust_mut();
        this.refreshing = true;
        this.refresh_timer.start(GATHER, me, |mut app| {
            app.as_mut().rust_mut().refreshing = false;
            app.refresh();
        });
    }

    pub fn refresh(mut self: Pin<&mut Self>) {
        self.as_mut().reload_messages();
        self.as_mut().reload_labels();
        self.as_mut().reload_counts();
        self.as_mut().reload_thread();
        self.as_mut().reload_signatures();
        self.as_mut().calendar_changed();
        self.as_mut().arm_expiry();
        self.arm_reminder();
    }

    /// Everything that belongs to an account is cleared here,
    /// unconditionally.
    fn switch_account(mut self: Pin<&mut Self>) {
        let mut this = self.as_mut().rust_mut();
        this.current_tag = QString::from(<&str>::from(Tag::Inbox));
        this.current_label_id = 0;
        this.search_text = QString::default();
        this.selected_message_id = 0;
        this.thread = List::default();
        self.as_mut().account_changed();
        self.as_mut().status_changed();
        self.as_mut().devices_changed();
        self.as_mut().view_changed();
        self.as_mut().selection_changed();
        session::announce(Note::Backups);
        self.refresh();
    }

    fn account_configured(mut self: Pin<&mut Self>) {
        self.as_mut().accounts_changed();
        self.switch_account();
    }

    fn arm_expiry(mut self: Pin<&mut Self>) {
        let next = earliest(|conn| mail::organize::next_expiry(conn));
        let me = self.qt_thread();
        let timer = &mut self.as_mut().rust_mut().expiry_timer;
        match wait_until(next) {
            Some(wait) => timer.start(wait, me, |app| app.expire()),
            None => timer.stop(),
        }
    }

    fn expire(self: Pin<&mut Self>) {
        let now = now_ms();
        session::engine(|e| {
            for a in e.accounts_mut() {
                match a.mailbox.write(|w| mail::organize::expire_due(w, now)) {
                    Ok(0) => {}
                    Ok(_) => a.changed(),
                    Err(e) => tracing::error!("removing what expired: {e}"),
                }
            }
        });
        self.arm_expiry();
    }

    fn arm_reminder(mut self: Pin<&mut Self>) {
        let now = now_ms();
        let next = earliest(|conn| mail::calendar::next_reminder(conn, now));
        let me = self.qt_thread();
        let timer = &mut self.as_mut().rust_mut().reminder_timer;
        match wait_until(next) {
            Some(wait) => timer.start(wait, me, |app| app.remind()),
            None => timer.stop(),
        }
    }

    fn remind(mut self: Pin<&mut Self>) {
        let now = now_ms();
        let mut due = Vec::new();
        session::engine(|e| {
            for a in e.accounts_mut() {
                match a.mailbox.write(|w| mail::calendar::due_reminders(w, now)) {
                    Ok(events) => due.extend(events.into_iter().map(|o| (a.id(), o))),
                    Err(e) => tracing::error!("reminders: {e}"),
                }
            }
        });
        for (account, o) in due {
            let e = &o.event;
            let title = if e.summary.is_empty() { tr!("MailApp", "Event") } else { e.summary.clone() };
            let when =
                if e.all_day { tr!("MailApp", "Today") } else { locale::short_time(locale::local(o.start).time()) };
            let body = if e.location.is_empty() { when } else { tr!("MailApp", "%1 · %2", when, e.location) };
            self.as_mut().reminder_due(account, QString::from(&e.uid), QString::from(&title), QString::from(&body));
        }
        self.arm_reminder();
    }
}

/// The first of what each account waits for.
fn earliest(next: impl Fn(&e3core::store::Database) -> mail::Result<Option<i64>>) -> Option<i64> {
    let of = |a: &e3core::engine::Account| {
        next(&a.mailbox.db).unwrap_or_else(|e| {
            tracing::error!("what is due: {e}");
            None
        })
    };
    session::engine(|e| e.accounts().iter().filter_map(of).min()).flatten()
}
