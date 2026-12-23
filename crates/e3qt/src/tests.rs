// SPDX-License-Identifier: MPL-2.0
//! The app's objects against the servers in memory, called as QML calls
//! them: from the thread of a Qt event loop, with everything slow coming
//! back through it.

use std::path::Path;
use std::pin::Pin;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cxx::UniquePtr;
use cxx_qt_lib::{QCoreApplication, QDateTime, QMap, QModelIndex, QString, QUrl, QVariant};
use e3_testsupport::FakeMailServer;
use e3core::engine::{Account, AtRest, Engine, Secrets, pairing};
use e3core::store::config;
use tempfile::TempDir;
use tokio::runtime::Runtime;

use crate::backups::{BackupController, ffi::new_backups};
use crate::composer::{Composer, ffi::new_composer};
use crate::qobjects::{MailApp, ffi::new_mail_app};
use crate::session;
use crate::setup::{SetupController, ffi::new_setup};
use crate::value::{Fields, List, Map};

type Job = Box<dyn FnOnce(&QCoreApplication) + Send>;

/// Runs `test` on the one thread that has Qt's event loop. Tests take turns.
fn gui(test: impl FnOnce(&mut World) + Send + 'static) {
    static THREAD: OnceLock<Sender<Job>> = OnceLock::new();
    let jobs = THREAD.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            let app = QCoreApplication::new();
            for job in rx {
                job(&app);
            }
        });
        tx
    });
    let (tx, rx) = mpsc::channel();
    let job = move |app: &QCoreApplication| {
        let run = || {
            let mut world = World::new(app);
            test(&mut world);
        };
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        session::close();
        let _ = tx.send(done);
    };
    jobs.send(Box::new(job)).unwrap();
    if let Err(e) = rx.recv().unwrap() {
        std::panic::resume_unwind(e);
    }
}

fn q(s: &str) -> QString {
    QString::from(s)
}

struct World<'a> {
    qt: &'a QCoreApplication,
    dir: TempDir,
    server: FakeMailServer,
    /// The servers', and another device's: not the app's.
    outside: Runtime,
}

impl<'a> World<'a> {
    fn new(qt: &'a QCoreApplication) -> Self {
        let outside = session::runtime().unwrap();
        let server = outside.block_on(FakeMailServer::start());
        Self { qt, dir: tempfile::tempdir().unwrap(), server, outside }
    }

    /// Starts the app with this data directory.
    fn open(&self, name: &str) {
        session::close();
        let runtime = session::runtime().unwrap();
        let dir = self.dir.path().join(name);
        let engine = Engine::open(&dir, AtRest::new(Secrets::none()), runtime.handle().clone()).unwrap();
        session::set(engine, runtime, dir, false);
    }

    fn until(&self, what: &str, mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(20), "never happened: {what}");
            self.qt.process_events();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Adds an account as the setup form does.
    fn set_up(&self, addr: &str, name: &str) -> i32 {
        self.server.add_user(addr, "pw");
        let mut form = new_setup();
        let added = Arc::new(Mutex::new(None));
        let seen = added.clone();
        form.pin_mut().on_done(move |_, id| *seen.lock().unwrap() = Some(id)).release();
        self.fill(form.pin_mut(), addr, name, "pw");
        form.pin_mut().submit();
        assert!(*form.busy());
        self.until("the account is added", || added.lock().unwrap().is_some() || !form.error().is_empty());
        assert_eq!(form.error().to_string(), "");
        // The app shows the new account once it hears of it.
        self.qt.process_events();
        added.lock().unwrap().take().unwrap()
    }

    fn fill(&self, mut form: Pin<&mut SetupController>, addr: &str, name: &str, password: &str) {
        form.as_mut().set_addr(q(addr));
        form.as_mut().set_display_name(q(name));
        form.as_mut().set_password(q(password));
        form.as_mut().set_protocol(q("imap"));
        for (port, set) in [
            (self.server.imap_port, SetupController::set_in_port as fn(Pin<&mut SetupController>, i32)),
            (self.server.smtp_port, SetupController::set_smtp_port),
        ] {
            set(form.as_mut(), i32::from(port));
        }
        form.as_mut().set_in_host(q("127.0.0.1"));
        form.as_mut().set_smtp_host(q("127.0.0.1"));
        form.as_mut().set_in_security(q("plain"));
        form.as_mut().set_smtp_security(q("plain"));
    }
}

/// The app's main object, and what it told the person.
struct App {
    app: UniquePtr<MailApp>,
    said: Arc<Mutex<Vec<String>>>,
}

impl App {
    fn new() -> Self {
        let mut app = new_mail_app();
        let said = Arc::new(Mutex::new(Vec::new()));
        let hear = said.clone();
        app.pin_mut().on_notify(move |_, text| hear.lock().unwrap().push(text.to_string())).release();
        Self { app, said }
    }

    fn pin(&mut self) -> Pin<&mut MailApp> {
        self.app.pin_mut()
    }

    /// Row by row: subjects.
    fn subjects(&self) -> Vec<String> {
        self.rows("subject").iter().map(|v| v.value_or_default::<QString>().to_string()).collect()
    }

    fn rows(&self, role: &str) -> Vec<QVariant> {
        // Safe: the list lives as long as the app.
        #[allow(unsafe_code)]
        let list = unsafe { &*self.app.message_list() };
        let roles = list.role_names();
        let role = *roles.iter().find(|(_, name)| name.to_string() == role).expect("a role").0;
        (0..list.length()).map(|row| list.data(&list.index(row, 0, &QModelIndex::default()), role)).collect()
    }

    fn id(&self, row: i32) -> i64 {
        #[allow(unsafe_code)]
        let list = unsafe { &*self.app.message_list() };
        list.id_at(row)
    }

    fn thread(&self) -> Vec<Map> {
        maps(self.app.thread())
    }

    fn show(&mut self, account: i32, tag: &str) {
        self.pin().select_account(account);
        self.pin().select_tag(&q(tag));
    }
}

fn maps(l: &List) -> Vec<Map> {
    l.iter().map(|v| v.value_or_default::<Map>()).collect()
}

fn write(start: impl FnOnce(Pin<&mut Composer>), to: &str, subject: &str) -> UniquePtr<Composer> {
    let mut c = new_composer();
    start(c.pin_mut());
    if !to.is_empty() {
        c.pin_mut().set_to(q(to));
    }
    if !subject.is_empty() {
        c.pin_mut().set_subject(q(subject));
    }
    c
}

fn send(c: &mut UniquePtr<Composer>) {
    assert!(c.pin_mut().send(std::ptr::null_mut()));
}

fn new_message(to: &str, subject: &str) {
    send(&mut write(|c| c.start_new(), to, subject));
}

#[test]
fn mail_there_and_back() {
    gui(|w| {
        w.open("a");
        let mut app = App::new();
        assert!(!app.app.any_accounts());
        let arrived = Arc::new(Mutex::new(Vec::new()));
        let seen = arrived.clone();
        app.pin()
            .on_new_mail(move |_, account, addr, _, from, subject| {
                seen.lock().unwrap().push((account, addr.to_string(), from.to_string(), subject.to_string()));
            })
            .release();
        let ada = w.set_up("ada@example.org", "Ada");
        let mira = w.set_up("mira@example.org", "Mira");
        assert_eq!(app.app.selected_addr().to_string(), "mira@example.org");
        assert_eq!(maps(&app.app.account_list()).len(), 2);

        // A stranger's mail waits in Unverified, and is announced nowhere
        // but there.
        app.show(ada, "inbox");
        new_message("mira@example.org", "Hello");
        app.show(mira, "unverified");
        w.until("it arrives", || app.subjects() == ["Hello"]);
        assert_eq!(app.app.counts().int("unverified", -1), 1);
        app.pin().accept(&q("ada@example.org"));
        app.pin().select_tag(&q("inbox"));
        assert_eq!(app.subjects(), ["Hello"]);
        assert_eq!(
            app.said.lock().unwrap().last().unwrap(),
            "Accepted ada@example.org. 1 message(s) moved to the Inbox."
        );

        // Opened, it is read, and the answer to it is encrypted.
        let first = app.id(0);
        assert!(app.rows("unread")[0].value_or_default::<bool>());
        app.pin().select_message(first);
        assert_eq!(app.thread().len(), 1);
        w.until("it is read", || !app.rows("unread")[0].value_or_default::<bool>());
        let mut answer = write(|c| c.start_reply(first, false), "", "");
        assert_eq!(answer.to().to_string(), "Ada <ada@example.org>");
        assert_eq!(answer.subject().to_string(), "Re: Hello");
        w.until("the padlock is closed", || *answer.encrypt());
        send(&mut answer);
        app.show(ada, "inbox");
        w.until("the answer arrives", || app.subjects() == ["Re: Hello"]);
        w.until("it is announced", || {
            arrived
                .lock()
                .unwrap()
                .iter()
                .any(|a| a == &(ada, "ada@example.org".into(), "Mira".into(), "Re: Hello".into()))
        });
        let reply = app.id(0);
        app.pin().select_message(reply);
        let thread = app.thread();
        assert_eq!(thread.len(), 2);
        assert!(thread[1].flag("encrypted") && !thread[0].flag("encrypted"));

        // Search, labels, Trash and back.
        app.pin().set_search(&q("nothing like it"));
        assert!(app.subjects().is_empty());
        // From the inbox it searches everything, so what was sent as well.
        app.pin().set_search(&q("hello"));
        assert_eq!(app.subjects(), ["Re: Hello", "Hello"]);
        app.pin().set_search(&q(""));
        let label = app.pin().create_label(&q("Work"), &q("#123456"));
        app.pin().set_label(reply, label, true);
        app.pin().select_label(label);
        assert_eq!(app.subjects(), ["Re: Hello"]);
        app.pin().trash(reply);
        app.pin().select_tag(&q("inbox"));
        assert!(app.subjects().is_empty());
        app.pin().select_tag(&q("trash"));
        assert_eq!(app.subjects(), ["Re: Hello"]);
        app.pin().restore(reply);
        app.pin().select_tag(&q("inbox"));
        assert_eq!(app.subjects(), ["Re: Hello"]);

        // An account that goes takes nothing of the other's with it.
        app.pin().remove_account(ada);
        w.until("the other is shown", || app.app.selected_account() == mira);
        assert_eq!(app.subjects(), ["Hello"]);
    });
}

#[test]
fn a_wrong_password_is_said() {
    gui(|w| {
        w.open("a");
        w.server.add_user("ada@example.org", "pw");
        let mut form = new_setup();
        w.fill(form.pin_mut(), "ada@example.org", "Ada", "wrong");
        form.pin_mut().submit();
        w.until("it is refused", || !form.error().is_empty());
        assert!(!*form.busy());
        assert!(form.error().to_string().contains("refused the sign-in"), "{}", form.error());
        assert!(session::engine(|e| e.accounts().is_empty()).unwrap());
    });
}

#[test]
fn drafts_and_attachments() {
    gui(|w| {
        w.open("a");
        let ada = w.set_up("ada@example.org", "Ada");
        let mut app = App::new();
        app.show(ada, "drafts");
        let file = w.dir.path().join("numbers.csv");
        std::fs::write(&file, "a,b\n").unwrap();
        let mut c = write(|c| c.start_new(), "mira@example.org", "Numbers");
        let mut files = cxx_qt_lib::QList::<QUrl>::default();
        files.append(QUrl::from_local_file(&q(&file.to_string_lossy())));
        c.pin_mut().attach(&files);
        assert!(c.pin_mut().save_draft(std::ptr::null_mut()));
        w.until("it is in Drafts", || app.subjects() == ["Numbers"]);

        let id = app.id(0);
        let mut again = write(|c| c.open_draft(id), "", "");
        assert_eq!(again.to().to_string(), "mira@example.org");
        assert_eq!(maps(&again.attachment_list())[0].text("name"), "numbers.csv");
        again.pin_mut().remove_attachment(0);
        assert!(again.attachment_list().is_empty());
        again.pin_mut().discard();
        w.until("it is gone", || app.subjects().is_empty());
    });
}

fn day(text: &str) -> QDateTime {
    let start: jiff::civil::Date = text.parse().unwrap();
    let ms = e3core::util::time::ms_in(start.at(0, 0, 0, 0), &e3core::mail::zones::here()).unwrap();
    QDateTime::from_msecs_since_epoch(ms, &cxx_qt_lib::QTimeZone::utc())
}

#[test]
fn a_meeting() {
    gui(|w| {
        w.open("a");
        let mut app = App::new();
        let ada = w.set_up("ada@example.org", "Ada");
        let mira = w.set_up("mira@example.org", "Mira");
        app.show(mira, "inbox");
        app.pin().create_contact(&q("ada@example.org"), &q("Ada"));
        app.show(ada, "inbox");
        let fields = map! {
            "title": "Lunch", "startDate": "2030-05-07", "startTime": "12:00", "endDate": "2030-05-07",
            "endTime": "13:00", "reminder": 10, "freq": "none", "attendees": "Mira <mira@example.org>",
        };
        let uid = app.pin().save_event(&fields, true);
        assert!(!uid.is_empty(), "{:?}", app.said.lock().unwrap());
        let events = |app: &App| maps(&app.app.calendar_events(&day("2030-05-01"), &day("2030-06-01")));
        assert_eq!(events(&app)[0].text("title"), "Lunch");

        app.show(mira, "inbox");
        w.until("she is asked", || app.subjects() == ["Invitation: Lunch"]);
        let asked = app.id(0);
        app.pin().reply_to_invitation(asked, &q("accept"));
        assert_eq!(events(&app)[0].text("myStatus"), "accepted");
        // It is not hers to move.
        assert!(app.pin().reschedule_event(&uid, &q("2030-05-08"), 60, false).is_empty());

        app.show(ada, "inbox");
        w.until("the answer is in the event", || {
            maps(&events(&app)[0].items("attendees")).iter().any(|a| a.text("status") == "accepted")
        });
        // Dragged to the next afternoon, and made longer.
        assert!(!app.pin().reschedule_event(&uid, &q("2030-05-08"), 14 * 60 + 30, true).is_empty());
        assert!(!app.pin().stretch_event(&uid, &q("2030-05-08"), 16 * 60, true).is_empty());
        let e = app.app.calendar_event(&uid);
        assert_eq!(
            (e.text("startDate"), e.text("startTime"), e.text("endTime")),
            ("2030-05-08".into(), "14:30".into(), "16:00".into())
        );
        app.pin().select_account(mira);
        w.until("she hears of it", || app.app.calendar_event(&uid).text("endTime") == "16:00");

        let grid = app.app.calendar_grid(&q("2030-05-06"), 7);
        let days = maps(&grid.items("days"));
        assert_eq!((days.len(), maps(&days[2].items("blocks")).len()), (7, 1));
        assert_eq!(maps(&days[2].items("blocks"))[0].int("startMin", -1), 14 * 60 + 30);

        app.pin().select_account(ada);
        app.pin().cancel_event(&uid, true);
        assert!(events(&app).is_empty());
    });
}

#[test]
fn backup_and_restore() {
    gui(|w| {
        w.open("a");
        let mut app = App::new();
        w.set_up("ada@example.org", "Ada");
        app.pin().create_contact(&q("mira@example.org"), &q("Mira"));

        let folder = w.dir.path().join("backups");
        std::fs::create_dir(&folder).unwrap();
        let place = map! { "type": "folder", "path": folder.to_string_lossy().as_ref() };
        let finished = |b: &UniquePtr<BackupController>| !b.is_busy() || !b.error().is_empty();
        let mut b = new_backups();
        assert!(!b.has_place());
        b.pin_mut().set_up(&place, &q(""), &q("too short"));
        assert!(!b.error().is_empty() && !b.has_place());
        let code = b.recovery_code();
        b.pin_mut().set_up(&place, &q(""), &code);
        w.until("it is set up and backed up", || b.has_place() && finished(&b) && !b.last_time().is_empty());
        assert_eq!((b.error().to_string(), b.last_problem().to_string()), Default::default());
        assert_eq!(b.place_name().to_string(), folder.to_string_lossy());
        drop((app, b));

        // On a new device.
        w.open("b");
        let app = App::new();
        let mut b = new_backups();
        let back = Arc::new(Mutex::new(None));
        let seen = back.clone();
        b.pin_mut().on_restored(move |_, id| *seen.lock().unwrap() = Some(id)).release();
        b.pin_mut().restore(&place, &q(""), &q("not that passphrase"));
        w.until("it is refused", || !b.error().is_empty());
        assert_eq!(b.error().to_string(), "The passphrase does not open the backups there.");
        b.pin_mut().restore(&place, &q(""), &code);
        w.until("it is back", || back.lock().unwrap().is_some() || (!b.is_busy() && !b.error().is_empty()));
        assert_eq!(b.error().to_string(), "");
        w.until("the app shows it", || app.app.selected_addr().to_string() == "ada@example.org");
        assert_eq!(maps(&app.app.contacts(&q("mira"))).len(), 1);
    });
}

#[test]
fn a_passphrase_guards_the_accounts() {
    gui(|w| {
        w.open("a");
        let mut app = App::new();
        w.set_up("ada@example.org", "Ada");
        assert!(!app.app.has_passphrase());
        assert_eq!(app.pin().set_passphrase(&q(""), &q("correct horse battery")).to_string(), "");
        assert!(app.app.has_passphrase());
        assert!(!app.pin().set_passphrase(&q("wrong"), &q("")).is_empty());
        drop(app);

        w.open("a");
        let unlock = |p: &str| session::engine(|e| e.unlock(p).unwrap()).unwrap();
        assert!(session::engine(|e| e.is_locked()).unwrap());
        assert!(!unlock("wrong") && unlock("correct horse battery"));
        let mut app = App::new();
        assert_eq!(app.app.selected_addr().to_string(), "ada@example.org");
        assert_eq!(app.pin().set_passphrase(&q("correct horse battery"), &q("")).to_string(), "");
        drop(app);
        w.open("a");
        assert!(!session::engine(|e| e.is_locked()).unwrap());
    });
}

/// On this machine alone.
fn stay_here(a: &Account) {
    let c = a.mailbox.config();
    c.set(config::P2PRELAY, "off").unwrap();
    c.set(config::P2PLOOPBACK, "1").unwrap();
}

fn open_elsewhere(w: &World, name: &str) -> Engine {
    let dir = w.dir.path().join(name);
    Engine::open(Path::new(&dir), AtRest::new(Secrets::none()), w.outside.handle().clone()).unwrap()
}

type Told = Arc<Mutex<Vec<String>>>;

fn hear(app: &mut App) -> Told {
    let told = Told::default();
    let t = told.clone();
    app.pin().on_pairing_ready(move |_, code| t.lock().unwrap().push(code.to_string())).release();
    let t = told.clone();
    app.pin().on_pairing_requested(move |_, who| t.lock().unwrap().push(format!("asked by {who}"))).release();
    let t = told.clone();
    app.pin().on_pairing_finished(move |_, ok, why| t.lock().unwrap().push(format!("paired {ok} {why}"))).release();
    let t = told.clone();
    app.pin().on_join_waiting(move |_| t.lock().unwrap().push("waiting".into())).release();
    let t = told.clone();
    app.pin().on_join_finished(move |_, ok, why| t.lock().unwrap().push(format!("joined {ok} {why}"))).release();
    told
}

#[test]
fn another_device_joins() {
    gui(|w| {
        w.open("a");
        let mut app = App::new();
        w.set_up("ada@example.org", "Ada");
        session::account(|a| {
            stay_here(a);
            Ok(())
        });
        let told = hear(&mut app);

        for allowed in [false, true] {
            told.lock().unwrap().clear();
            app.pin().start_pairing();
            w.until("there is a code", || !told.lock().unwrap().is_empty());
            let code = told.lock().unwrap()[0].clone();
            assert!(code.starts_with(&app.app.pairing_prefix().to_string()));
            assert_eq!(app.app.code_account(&q(&code)).to_string(), "ada@example.org");
            let root = w.dir.path().join("phone");
            std::fs::create_dir_all(&root).unwrap();
            let there = w
                .outside
                .spawn(async move { pairing::join(&root, &code.parse().unwrap(), "Phone", |_| ()).await.map(drop) });
            w.until("it asks", || told.lock().unwrap().last().unwrap() == "asked by Phone");
            if allowed {
                app.pin().allow_pairing()
            } else {
                app.pin().deny_pairing()
            }
            w.until("it is over", || told.lock().unwrap().last().unwrap().starts_with("paired"));
            assert_eq!(w.outside.block_on(there).unwrap().is_ok(), allowed);
            let end = told.lock().unwrap().last().unwrap().clone();
            assert_eq!(end == "paired true ", allowed, "{end}");
        }
        let devices = maps(&app.app.device_list());
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].text("name"), "Phone");
        app.pin().remove_device(&q(&devices[0].text("id")));
        assert!(app.app.device_list().is_empty());
    });
}

#[test]
fn joining_another_device() {
    gui(|w| {
        // The other one has the account.
        w.open("there");
        w.set_up("ada@example.org", "Ada");
        session::account(|a| {
            stay_here(a);
            Ok(())
        });
        session::close();
        let mut there = open_elsewhere(w, "there");
        let offer = there.accounts_mut()[0].offer().unwrap();
        let offer = w.outside.block_on(offer).unwrap();
        let code = q(&offer.code().to_string());

        w.open("here");
        let mut app = App::new();
        let told = hear(&mut app);
        assert!(!app.pin().join_device(&q("https://example.org"), &q("")));
        let served = w.outside.spawn(async move { offer.requested().await?.allow(|_| ()).await });
        assert!(app.pin().join_device(&code, &q("Laptop")));
        w.until("it has the account", || told.lock().unwrap().last().is_some_and(|t| t.starts_with("joined")));
        assert_eq!(*told.lock().unwrap(), ["waiting", "joined true "]);
        w.outside.block_on(served).unwrap().unwrap();
        w.until("the app shows it", || app.app.selected_addr().to_string() == "ada@example.org");
        assert_eq!(app.app.this_device().to_string(), "Laptop");
        // One account of an address is enough.
        assert!(!app.pin().join_device(&code, &q("Laptop")));
    });
}

#[test]
fn settings_are_kept() {
    gui(|w| {
        w.open("a");
        let mut app = App::new();
        w.set_up("ada@example.org", "Ada");
        let before = app.app.settings();
        assert_eq!(before.text("addr"), "ada@example.org");
        app.pin().set_setting(&q("trashPurgeDays"), &QVariant::from(&7));
        assert_eq!(app.app.settings().int("trashPurgeDays", -1), 7);
        let map: QMap<_> = app.app.export_info(12345);
        assert!(!map.flag("retained"));
    });
}
