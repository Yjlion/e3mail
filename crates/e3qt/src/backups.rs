// SPDX-License-Identifier: MPL-2.0
//! Settings, Backups, and setup's "Restore from a backup" (ADR 0020).
#![allow(unsafe_code)]

use std::pin::Pin;

use cxx_qt::{CxxQtThread, CxxQtType, Initialize, Threading};
use cxx_qt_lib::{QMetaTypeType, QString, QStringList};
use e3core::backup::{self, Client, Error, Place};
use e3core::crypto::seal::KdfParams;
use e3core::engine::backups::{self, Opened, Restored};
use e3core::net::CertInfo;
use e3core::net::oauth::{self, SignInError, Tokens};
use e3core::net::tls::format_fingerprint;
use e3core::store::config;
use serde_json::Value;

use crate::session::{self, Note, Task};
use crate::value::{Map, strings};
use crate::{locale, shim, sign_in, words};

pub use ffi::BackupController;

const SHORTEST_PASSPHRASE: usize = 12;

#[cxx_qt::bridge]
pub mod ffi {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qmap.h");
        type QMap_QString_QVariant = cxx_qt_lib::QMap<cxx_qt_lib::QMapPair_QString_QVariant>;
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
        include!("cxx-qt-lib/qstringlist.h");
        type QStringList = cxx_qt_lib::QStringList;
    }

    // For the tests: QML makes its own.
    #[namespace = "rust::cxxqtlib1"]
    unsafe extern "C++" {
        include!("cxx-qt-lib/common.h");
        #[cxx_name = "make_unique"]
        fn new_backups() -> UniquePtr<BackupController>;
    }

    // A destination is a map: {type, path | url, user | endpoint, region,
    // bucket, prefix, accessKey | host, port, user, path, keyFile}.
    #[auto_cxx_name]
    unsafe extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(bool, is_set_up, READ = has_place, NOTIFY = changed)]
        #[qproperty(QString, place, READ = place_name, NOTIFY = changed)]
        #[qproperty(QString, last, READ = last_time, NOTIFY = changed)]
        #[qproperty(QString, last_error, READ = last_problem, NOTIFY = changed)]
        #[qproperty(bool, busy, READ = is_busy, NOTIFY = changed)]
        #[qproperty(QString, error, READ, NOTIFY = changed)]
        // To be agreed to before going on: a server's certificate or SSH
        // host key, as {kind: "certificate" | "hostKey", fingerprint,
        // changed}.
        #[qproperty(QMap_QString_QVariant, confirm, READ = to_confirm, NOTIFY = changed)]
        // To Google Drive or OneDrive.
        #[qproperty(bool, cloud_signed_in, READ = is_cloud_signed_in, NOTIFY = changed)]
        #[qproperty(QStringList, types, READ = place_types, CONSTANT)]
        #[qproperty(i32, percent, READ, NOTIFY = changed)]
        type BackupController = super::BackupControllerRust;

        #[qsignal]
        fn changed(self: Pin<&mut BackupController>);
        #[qsignal]
        fn restored(self: Pin<&mut BackupController>, account_id: i32);

        fn has_place(self: &BackupController) -> bool;
        fn place_name(self: &BackupController) -> QString;
        fn last_time(self: &BackupController) -> QString;
        fn last_problem(self: &BackupController) -> QString;
        fn is_busy(self: &BackupController) -> bool;
        fn to_confirm(self: &BackupController) -> QMap_QString_QVariant;
        fn is_cloud_signed_in(self: &BackupController) -> bool;
        fn place_types(self: &BackupController) -> QStringList;

        /// To use as the passphrase: 25 letters and digits, in groups of
        /// five, to print or write down.
        #[qinvokable]
        fn recovery_code(self: &BackupController) -> QString;
        /// Opens Google's or Microsoft's sign-in for storage, for "gdrive"
        /// or "onedrive".
        #[qinvokable]
        fn sign_in_to_cloud(self: Pin<&mut BackupController>, kind: &QString);
        #[qinvokable]
        fn set_up(
            self: Pin<&mut BackupController>,
            destination: &QMap_QString_QVariant,
            secret: &QString,
            passphrase: &QString,
        );
        /// Trusts what `confirm` shows and tries again.
        #[qinvokable]
        fn trust(self: Pin<&mut BackupController>);
        #[qinvokable]
        fn back_up_now(self: Pin<&mut BackupController>);
        #[qinvokable]
        fn stop(self: Pin<&mut BackupController>);
        /// A new account from the newest backup there.
        #[qinvokable]
        fn restore(
            self: Pin<&mut BackupController>,
            destination: &QMap_QString_QVariant,
            secret: &QString,
            passphrase: &QString,
        );
    }

    impl cxx_qt::Initialize for BackupController {}
    impl cxx_qt::Threading for BackupController {}
}

/// What was asked for, to do again once a server is trusted.
#[derive(Clone)]
struct Asked {
    /// The destination, as JSON for `Place`.
    destination: serde_json::Map<String, Value>,
    secret: String,
    passphrase: String,
    restore: bool,
}

enum Unknown {
    Certificate(Box<CertInfo>),
    HostKey { fingerprint: String, changed: bool },
}

#[derive(Default)]
pub struct BackupControllerRust {
    busy: bool,
    error: QString,
    confirm: Option<Unknown>,
    percent: i32,
    asked: Option<Asked>,
    /// The refresh token for storage, and the client it was issued to.
    cloud: Option<(String, Client)>,
    working: Task,
}

impl Initialize for BackupController {
    fn initialize(self: Pin<&mut Self>) {
        // Another account is shown, or a daily backup is done.
        let me = self.qt_thread();
        session::listen(move |note| match note {
            Note::Backups => me.queue(|b| b.changed()).is_ok(),
            Note::Configured => !me.is_destroyed(),
        });
    }
}

/// What QML gave, as JSON.
fn json(map: &Map) -> serde_json::Map<String, Value> {
    let value = |v: &cxx_qt_lib::QVariant| match v.type_id() {
        QMetaTypeType::Bool => Value::from(v.value_or_default::<bool>()),
        QMetaTypeType::Int | QMetaTypeType::Double => Value::from(v.value_or_default::<i32>()),
        _ => Value::from(v.value_or_default::<QString>().to_string()),
    };
    map.iter().map(|(k, v)| (k.to_string(), value(v))).collect()
}

fn display(place: &Place) -> String {
    match place {
        Place::Folder(f) => f.path.to_string_lossy().into_owned(),
        // Without a password someone put into it.
        Place::WebDav(p) => match url::Url::parse(&p.url) {
            Ok(mut url) => {
                let _ = url.set_password(None);
                let _ = url.set_username("");
                url.to_string()
            }
            Err(_) => p.url.clone(),
        },
        Place::S3(p) => format!("s3://{}/{}", p.bucket, p.prefix),
        Place::Sftp(p) => format!("sftp://{}@{}{}", p.user, p.host, p.path),
        Place::GDrive(p) => {
            let folder = if p.folder.is_empty() { "e3mail backup" } else { &p.folder };
            tr!("BackupController", "Google Drive, folder “%1”", folder)
        }
        Place::OneDrive(_) => tr!("BackupController", "OneDrive, Apps/e3mail"),
    }
}

impl BackupController {
    pub fn has_place(&self) -> bool {
        session::read(|a| Ok(a.backup_place()?.is_some()))
    }

    pub fn place_name(&self) -> QString {
        let place = session::read(|a| a.backup_place());
        QString::from(&place.as_ref().map(display).unwrap_or_default())
    }

    pub fn last_time(&self) -> QString {
        let last = session::read(|a| a.last_backup());
        QString::from(&last.at.map(|t| locale::short(locale::local(t))).unwrap_or_default())
    }

    pub fn last_problem(&self) -> QString {
        QString::from(&session::read(|a| a.last_backup()).problem.unwrap_or_default())
    }

    pub fn is_busy(&self) -> bool {
        self.busy || session::read(|a| Ok(a.is_backing_up()))
    }

    pub fn to_confirm(&self) -> Map {
        match &self.confirm {
            None => Map::default(),
            Some(Unknown::Certificate(c)) => map! {
                "kind": "certificate",
                "fingerprint": format_fingerprint(&c.sha256),
                "changed": c.pin_changed(),
            },
            Some(Unknown::HostKey { fingerprint, changed }) => {
                map! { "kind": "hostKey", "fingerprint": fingerprint, "changed": *changed }
            }
        }
    }

    pub fn is_cloud_signed_in(&self) -> bool {
        self.cloud.is_some()
    }

    pub fn place_types(&self) -> QStringList {
        let mut out = vec!["folder", "webdav", "s3", "sftp"];
        out.extend(oauth::for_backups("google").map(|_| "gdrive"));
        out.extend(oauth::for_backups("microsoft").map(|_| "onedrive"));
        strings(out)
    }

    pub fn recovery_code(&self) -> QString {
        QString::from(&backup::recovery_code())
    }

    fn show(mut self: Pin<&mut Self>, busy: bool, error: &str) {
        let mut this = self.as_mut().rust_mut();
        this.busy = busy;
        this.error = QString::from(error);
        if busy {
            this.confirm = None;
            this.percent = 0;
        }
        self.changed();
    }

    pub fn sign_in_to_cloud(mut self: Pin<&mut Self>, kind: &QString) {
        let id = if kind.to_string() == "gdrive" { "google" } else { "microsoft" };
        let Some(provider) = oauth::for_backups(id) else { return };
        let addr = session::read(|a| Ok(a.mailbox.config().get(config::ADDR)?));
        let client = Client {
            client_id: provider.client_id.clone(),
            client_secret: provider.client_secret.clone(),
            token_url: provider.token_url.clone(),
            ..Client::default()
        };
        let me = self.qt_thread();
        self.as_mut().rust_mut().working.spawn(async move {
            let browser = me.clone();
            let open = move |url: String| {
                let _ = browser.queue(move |_| {
                    shim::ffi::open_in_browser(&QString::from(&url));
                });
            };
            let name = provider.name;
            let out = sign_in::in_browser(provider, &addr, open).await;
            let _ = me.queue(move |b| b.came_back(client, name, out));
        });
        self.show(true, "");
    }

    fn came_back(mut self: Pin<&mut Self>, client: Client, provider: &str, out: Result<Tokens, SignInError>) {
        match out {
            Ok(tokens) => {
                self.as_mut().rust_mut().cloud = tokens.refresh.map(|refresh| (refresh, client));
                self.show(false, "");
            }
            Err(e) => self.show(false, &words::sign_in_error(&e, provider)),
        }
    }

    pub fn set_up(self: Pin<&mut Self>, destination: &Map, secret: &QString, passphrase: &QString) {
        let passphrase = passphrase.to_string();
        if passphrase.chars().count() < SHORTEST_PASSPHRASE {
            let short = tr!("BackupController", "Use a passphrase of at least 12 characters, or a recovery code.");
            return self.show(false, &short);
        }
        self.begin(Asked { destination: json(destination), secret: secret.to_string(), passphrase, restore: false });
    }

    pub fn restore(self: Pin<&mut Self>, destination: &Map, secret: &QString, passphrase: &QString) {
        self.begin(Asked {
            destination: json(destination),
            secret: secret.to_string(),
            passphrase: passphrase.to_string(),
            restore: true,
        });
    }

    pub fn trust(mut self: Pin<&mut Self>) {
        let mut this = self.as_mut().rust_mut();
        let (Some(unknown), Some(mut asked)) = (this.confirm.take(), this.asked.take()) else { return };
        match unknown {
            Unknown::Certificate(c) => asked.destination.insert("pin".into(), c.sha256.into()),
            Unknown::HostKey { fingerprint, .. } => asked.destination.insert("hostKey".into(), fingerprint.into()),
        };
        self.begin(asked);
    }

    /// Where it goes and what opens it. None if QML's map does not say.
    fn place(&self, asked: &Asked) -> Option<(Place, String)> {
        let mut place = serde_json::from_value(Value::Object(asked.destination.clone())).ok()?;
        let client = match &mut place {
            Place::GDrive(p) => &mut p.client,
            Place::OneDrive(client) => client,
            _ => return Some((place, asked.secret.clone())),
        };
        let (secret, own) = self.cloud.clone().unwrap_or_default();
        *client = own;
        Some((place, secret))
    }

    fn begin(mut self: Pin<&mut Self>, asked: Asked) {
        let Some((place, secret)) = self.place(&asked) else {
            return self.show(false, &words::backup_error(&Error::Address));
        };
        self.as_mut().rust_mut().asked = Some(asked.clone());
        let me = self.qt_thread();
        let passphrase = asked.passphrase;
        if asked.restore {
            let Some(root) = session::engine(|e| e.root().to_path_buf()) else { return };
            let device = std::env::var("E3MAIL_DEVICE_NAME").ok().filter(|n| !n.is_empty());
            let device = device.unwrap_or_else(|| shim::ffi::machine_name().to_string());
            self.as_mut().rust_mut().working.spawn(async move {
                let tell = percent(&me);
                let out = async {
                    let opened = backups::open(place, &secret, &passphrase).await?;
                    backups::restore(&root, opened.repository(), None, &device, tell).await
                };
                let out = out.await;
                let _ = me.queue(move |b| b.brought(out));
            });
        } else {
            self.as_mut().rust_mut().working.spawn(async move {
                let out = backups::open_or_create(place, &secret, &passphrase, KdfParams::fresh()).await;
                let _ = me.queue(move |b| b.opened(out));
            });
        }
        self.show(true, "");
    }

    /// Asks about a server that is not known, or says what is wrong.
    fn stopped(mut self: Pin<&mut Self>, e: Error) {
        let unknown = match e {
            Error::Certificate(info) => Unknown::Certificate(info),
            Error::HostKey { fingerprint, changed } => Unknown::HostKey { fingerprint, changed },
            e => return self.show(false, &words::backup_error(&e)),
        };
        self.as_mut().rust_mut().confirm = Some(unknown);
        self.show(false, "");
    }

    fn opened(mut self: Pin<&mut Self>, out: backup::Result<Opened>) {
        let opened = match out {
            Ok(opened) => opened,
            Err(e) => return self.stopped(e),
        };
        match session::account(|a| a.set_up_backups(&opened)) {
            Some(Ok(())) => {
                self.as_mut().rust_mut().asked = None;
                self.as_mut().show(false, "");
                self.back_up_now();
            }
            Some(Err(e)) => self.show(false, &words::mail_error(&e)),
            None => self.show(false, ""),
        }
    }

    fn brought(mut self: Pin<&mut Self>, out: backup::Result<Restored>) {
        let restored = match out {
            Ok(restored) => restored,
            Err(e) => return self.stopped(e),
        };
        if restored.lost > 0 {
            tracing::warn!("the backup had lost {} messages or attachments", restored.lost);
        }
        match session::take_in(restored.staged) {
            Ok(id) => {
                self.as_mut().rust_mut().asked = None;
                session::announce(Note::Configured);
                self.as_mut().show(false, "");
                self.restored(id);
            }
            Err(why) => self.show(false, &why),
        }
    }

    pub fn back_up_now(self: Pin<&mut Self>) {
        if self.busy {
            return;
        }
        // It goes on when this object is gone: the settings were closed.
        // How it went is in `last` and `last_error`.
        match session::account(|a| Ok(a.back_up(|_, _| ()))) {
            Some(Ok(Ok(job))) => {
                session::spawn(async move {
                    let _ = job.await;
                });
            }
            Some(Ok(Err(e))) => self.show(false, &words::backup_error(&e)),
            _ => {}
        }
    }

    pub fn stop(mut self: Pin<&mut Self>) {
        self.as_mut().rust_mut().cloud = None;
        match session::account(|a| a.forget_backups()) {
            Some(Err(e)) => self.show(false, &words::mail_error(&e)),
            _ => self.show(false, ""),
        }
    }
}

/// Tells how much of it is done, each percent once.
fn percent(me: &CxxQtThread<BackupController>) -> impl Fn(usize, usize) + Send + Sync + use<> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (me, last) = (me.clone(), AtomicUsize::new(0));
    move |done, total| {
        let now = done * 100 / total.max(1);
        if last.swap(now, Ordering::Relaxed) != now {
            let _ = me.queue(move |mut b| {
                b.as_mut().rust_mut().percent = i32::try_from(now).unwrap_or(100);
                b.changed();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use e3core::backup::DavFolder;

    use super::*;

    #[test]
    fn what_the_form_gives() {
        let map = map! { "type": "sftp", "host": "h", "port": 2222, "user": "u", "path": "/b", "keyFile": "/k" };
        let place = serde_json::from_value(Value::Object(json(&map))).unwrap();
        let Place::Sftp(p) = &place else { panic!("{place:?}") };
        assert_eq!((p.port, p.key_file.as_str()), (2222, "/k"));
        assert_eq!(display(&place), "sftp://u@h/b");
    }

    #[test]
    fn no_password_is_shown() {
        let url = "https://ann:secret@dav.example.org/files/".to_owned();
        assert_eq!(
            display(&Place::WebDav(DavFolder { url, ..DavFolder::default() })),
            "https://dav.example.org/files/"
        );
    }
}
