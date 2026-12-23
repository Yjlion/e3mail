// SPDX-License-Identifier: MPL-2.0
//! The message being written. Its text is a document in QML, which the
//! methods here are given: QML hands over a living object, or null.
#![allow(unsafe_code, clippy::not_unsafe_ptr_arg_deref)]

use std::pin::Pin;
use std::time::Duration;

use cxx::UniquePtr;
use cxx_qt::{CxxQtType, Initialize, Threading};
use cxx_qt_lib::{QByteArray, QList, QString, QUrl};
use e3core::mail::signatures::{self, Signature};
use e3core::mail::{self, Draft, SendEncryption, Write, compose};
use e3core::mime::Attachment;
use e3core::mime::headers::{Address, parse_address_list};

use crate::session::{self, Timer};
use crate::shim::{self, ffi::QQuickTextDocument, ffi::SignatureRange};
use crate::value::{List, list};
use crate::words::AppWords;
use crate::{locale, words};

pub use ffi::Composer;

/// After the last letter typed, before the recipients are looked at.
const PAUSE: Duration = Duration::from_millis(250);

#[cxx_qt::bridge]
pub mod ffi {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qlist.h");
        type QList_QUrl = cxx_qt_lib::QList<cxx_qt_lib::QUrl>;
        type QList_QVariant = cxx_qt_lib::QList<cxx_qt_lib::QVariant>;
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
        include!("Shim.h");
        type QQuickTextDocument = crate::shim::ffi::QQuickTextDocument;
    }

    // For the tests: QML makes its own.
    #[namespace = "rust::cxxqtlib1"]
    unsafe extern "C++" {
        include!("cxx-qt-lib/common.h");
        #[cxx_name = "make_unique"]
        fn new_composer() -> UniquePtr<Composer>;
    }

    #[auto_cxx_name]
    unsafe extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(QString, to, READ, WRITE = set_to, NOTIFY = recipients_changed)]
        #[qproperty(QString, cc, READ, WRITE = set_cc, NOTIFY = recipients_changed)]
        #[qproperty(QString, bcc, READ, WRITE = set_bcc, NOTIFY = recipients_changed)]
        #[qproperty(QString, subject)]
        #[qproperty(bool, important)]
        // A read receipt is asked for, and how long it lives once read (0:
        // kept).
        #[qproperty(bool, request_receipt)]
        #[qproperty(i32, disappear_seconds)]
        #[qproperty(bool, encrypt, READ, WRITE = set_encrypt, NOTIFY = readiness_changed)]
        #[qproperty(QList_QVariant, attachments, READ = attachment_list, NOTIFY = attachments_changed)]
        #[qproperty(QString, title)]
        // Whether and how it can go, looked at as the person types.
        #[qproperty(bool, can_send, READ, NOTIFY = readiness_changed)]
        #[qproperty(bool, padlock_locked, READ, NOTIFY = readiness_changed)]
        #[qproperty(QString, readiness, READ, NOTIFY = readiness_changed)]
        type Composer = super::ComposerRust;

        #[qsignal]
        fn recipients_changed(self: Pin<&mut Composer>);
        #[qsignal]
        fn attachments_changed(self: Pin<&mut Composer>);
        #[qsignal]
        fn readiness_changed(self: Pin<&mut Composer>);
        #[qsignal]
        fn sent(self: Pin<&mut Composer>);
        #[qsignal]
        fn failed(self: Pin<&mut Composer>, message: QString);

        fn set_to(self: Pin<&mut Composer>, line: QString);
        fn set_cc(self: Pin<&mut Composer>, line: QString);
        fn set_bcc(self: Pin<&mut Composer>, line: QString);
        fn set_encrypt(self: Pin<&mut Composer>, on: bool);
        fn attachment_list(self: &Composer) -> QList_QVariant;

        #[qinvokable]
        fn start_new(self: Pin<&mut Composer>);
        #[qinvokable]
        fn start_reply(self: Pin<&mut Composer>, message_id: i64, all: bool);
        #[qinvokable]
        fn start_forward(self: Pin<&mut Composer>, message_id: i64);
        #[qinvokable]
        fn open_draft(self: Pin<&mut Composer>, message_id: i64);
        #[qinvokable]
        fn attach(self: Pin<&mut Composer>, files: &QList_QUrl);
        #[qinvokable]
        fn remove_attachment(self: Pin<&mut Composer>, index: i32);
        /// Fills the editor with the message just started or opened.
        #[qinvokable]
        fn load_into(self: Pin<&mut Composer>, doc: *mut QQuickTextDocument);
        /// Swaps the signature this composer put in for another (an empty
        /// id takes it out), if it is still as it was put in; otherwise puts
        /// the signature in at `position`, leaving what was edited alone.
        #[qinvokable]
        fn use_signature(self: Pin<&mut Composer>, doc: *mut QQuickTextDocument, id: &QString, position: i32);
        #[qinvokable]
        fn save_draft(self: Pin<&mut Composer>, doc: *mut QQuickTextDocument) -> bool;
        #[qinvokable]
        fn send(self: Pin<&mut Composer>, doc: *mut QQuickTextDocument) -> bool;
        #[qinvokable]
        fn discard(self: Pin<&mut Composer>);
    }

    impl cxx_qt::Initialize for Composer {}
    impl cxx_qt::Threading for Composer {}
}

pub struct ComposerRust {
    /// What it was started as, with the attachments as they are now.
    draft: Draft,
    to: QString,
    cc: QString,
    bcc: QString,
    subject: QString,
    important: bool,
    request_receipt: bool,
    disappear_seconds: i32,
    title: QString,
    encrypt: bool,
    /// The person chose: the padlock no longer follows the recipients.
    padlock_set: bool,
    padlock_locked: bool,
    can_send: bool,
    readiness: QString,
    /// The one a new message starts with.
    initial_signature: Option<Signature>,
    /// Where in the document the signature is.
    signature: UniquePtr<SignatureRange>,
    pause: Timer,
}

impl Default for ComposerRust {
    fn default() -> Self {
        Self {
            draft: Draft::default(),
            to: QString::default(),
            cc: QString::default(),
            bcc: QString::default(),
            subject: QString::default(),
            important: false,
            request_receipt: false,
            disappear_seconds: 0,
            title: QString::default(),
            encrypt: false,
            padlock_set: false,
            padlock_locked: false,
            can_send: false,
            readiness: QString::default(),
            initial_signature: None,
            signature: shim::ffi::new_signature_range(),
            pause: Timer::default(),
        }
    }
}

impl Initialize for Composer {
    fn initialize(self: Pin<&mut Self>) {
        self.start_new();
    }
}

fn parse(line: &QString) -> Vec<Address> {
    parse_address_list(line.to_string().as_bytes())
}

impl Composer {
    pub fn set_to(mut self: Pin<&mut Self>, line: QString) {
        if line != self.to {
            self.as_mut().rust_mut().to = line;
            self.recipients_edited();
        }
    }

    pub fn set_cc(mut self: Pin<&mut Self>, line: QString) {
        if line != self.cc {
            self.as_mut().rust_mut().cc = line;
            self.recipients_edited();
        }
    }

    pub fn set_bcc(mut self: Pin<&mut Self>, line: QString) {
        if line != self.bcc {
            self.as_mut().rust_mut().bcc = line;
            self.recipients_edited();
        }
    }

    fn recipients_edited(mut self: Pin<&mut Self>) {
        self.as_mut().recipients_changed();
        let me = self.qt_thread();
        self.as_mut().rust_mut().pause.start(PAUSE, me, |c| c.evaluate());
    }

    pub fn set_encrypt(mut self: Pin<&mut Self>, on: bool) {
        let mut this = self.as_mut().rust_mut();
        this.padlock_set = true;
        this.encrypt = on;
        self.evaluate();
    }

    pub fn attachment_list(&self) -> List {
        list(self.draft.attachments.iter().map(|a| {
            map! {
                "name": &a.filename,
                "size": locale::data_size(i64::try_from(a.data.len()).unwrap_or(i64::MAX)),
            }
        }))
    }

    fn load(mut self: Pin<&mut Self>, d: Draft, title: &str) {
        // The signature goes into the text, where it can be seen and edited,
        // and is not added when it is sent. A draft has its own already.
        let signature = if d.id.is_none() { session::read(|a| signatures::default(&a.mailbox.db)) } else { None };
        self.as_mut().set_subject(QString::from(&d.subject));
        self.as_mut().set_important(d.importance > 0);
        self.as_mut().set_request_receipt(d.request_receipt);
        self.as_mut().set_disappear_seconds(i32::try_from(d.ephemeral_seconds).unwrap_or(i32::MAX));
        self.as_mut().set_title(QString::from(title));
        let mut this = self.as_mut().rust_mut();
        this.to = QString::from(&words::address_line(&d.to));
        this.cc = QString::from(&words::address_line(&d.cc));
        this.bcc = QString::from(&words::address_line(&d.bcc));
        this.padlock_set = d.encryption != SendEncryption::Auto;
        this.encrypt = d.encryption == SendEncryption::Required;
        this.initial_signature = signature;
        this.draft = d;
        self.as_mut().recipients_changed();
        self.as_mut().attachments_changed();
        self.evaluate();
    }

    pub fn start_new(self: Pin<&mut Self>) {
        self.load(Draft::default(), &tr!("Composer", "New message"));
    }

    pub fn start_reply(self: Pin<&mut Self>, message_id: i64, all: bool) {
        if let Some(d) = session::read(|a| compose::reply(&a.mailbox.db, message_id, all, &AppWords)) {
            self.load(d, &if all { tr!("Composer", "Reply all") } else { tr!("Composer", "Reply") });
        }
    }

    pub fn start_forward(self: Pin<&mut Self>, message_id: i64) {
        if let Some(d) = session::read(|a| compose::forward(&a.mailbox, message_id, &AppWords)) {
            self.load(d, &tr!("Composer", "Forward"));
        }
    }

    pub fn open_draft(self: Pin<&mut Self>, message_id: i64) {
        if let Some(d) = session::read(|a| compose::load_draft(&a.mailbox, message_id)) {
            self.load(d, &tr!("Composer", "Draft"));
        }
    }

    pub fn attach(mut self: Pin<&mut Self>, files: &QList<QUrl>) {
        for url in files.iter() {
            let name = shim::ffi::file_name(url);
            let mut data = QByteArray::default();
            if !shim::ffi::read_file(url, &mut data) {
                self.as_mut().failed(QString::from(&tr!("Composer", "Cannot read %1.", name)));
                continue;
            }
            self.as_mut().rust_mut().draft.attachments.push(Attachment {
                mime_type: shim::ffi::mime_type_for(&name).to_string(),
                filename: name.to_string(),
                data: data.as_slice().to_vec(),
            });
        }
        self.attachments_changed();
    }

    pub fn remove_attachment(mut self: Pin<&mut Self>, index: i32) {
        let index = usize::try_from(index).unwrap_or(usize::MAX);
        if index < self.draft.attachments.len() {
            self.as_mut().rust_mut().draft.attachments.remove(index);
            self.attachments_changed();
        }
    }

    pub fn load_into(mut self: Pin<&mut Self>, doc: *mut QQuickTextDocument) {
        shim::fill_document(doc, &self.draft.html, &self.draft.text);
        let mut this = self.as_mut().rust_mut();
        let this = &mut *this;
        let mut range = this.signature.pin_mut();
        range.as_mut().clear();
        if let Some(s) = &this.initial_signature {
            // SAFETY: QML passes a live document or null.
            unsafe { shim::ffi::place_signature(doc, range, &QString::from(&s.html), &QString::from(&s.text)) };
        }
    }

    pub fn use_signature(mut self: Pin<&mut Self>, doc: *mut QQuickTextDocument, id: &QString, position: i32) {
        let s = session::read(|a| signatures::get(&a.mailbox.db, &id.to_string()));
        if !id.is_empty() && s.is_none() {
            return;
        }
        let s = s.unwrap_or_default();
        let (html, text) = (QString::from(&s.html), QString::from(&s.text));
        let mut this = self.as_mut().rust_mut();
        // SAFETY: QML passes a live document or null.
        unsafe { shim::ffi::swap_signature(doc, this.signature.pin_mut(), &html, &text, position) };
    }

    fn collect(&self, doc: *mut QQuickTextDocument) -> Draft {
        let (html, text) =
            if doc.is_null() { (self.draft.html.clone(), self.draft.text.clone()) } else { shim::read_document(doc) };
        Draft {
            to: parse(&self.to),
            cc: parse(&self.cc),
            bcc: parse(&self.bcc),
            subject: self.subject.to_string().trim().to_owned(),
            importance: i32::from(self.important),
            request_receipt: self.request_receipt,
            ephemeral_seconds: i64::from(self.disappear_seconds),
            // The composer always decides; it never leaves it open.
            encryption: if self.encrypt { SendEncryption::Required } else { SendEncryption::Plaintext },
            html,
            text,
            ..self.draft.clone()
        }
    }

    fn evaluate(mut self: Pin<&mut Self>) {
        let to: Vec<String> = [&self.to, &self.cc, &self.bcc].into_iter().flat_map(parse).map(|a| a.addr).collect();
        let to = || to.iter().map(String::as_str);
        // What policy alone would do is where the padlock starts.
        let looked = session::account(|a| a.mailbox.readiness(to(), SendEncryption::Auto));
        let Some(Ok(usual)) = looked else { return };
        let locked = usual.padlock_locked();
        let encrypt = if self.padlock_set && !locked { self.encrypt } else { usual.will_encrypt || locked };
        let wish = if encrypt { SendEncryption::Required } else { SendEncryption::Plaintext };
        let Some(Ok(ready)) = session::account(|a| a.mailbox.readiness(to(), wish)) else { return };
        let words = match &ready.refusal {
            _ if to().next().is_none() => tr!("Composer", "Add a recipient."),
            Some(why) => words::refusal(why),
            None if encrypt => tr!("Composer", "Will be sent end-to-end encrypted."),
            None if ready.missing_keys.is_empty() => tr!("Composer", "Will be sent unencrypted."),
            None => tr!("Composer", "Will be sent unencrypted: no key for %1.", ready.missing_keys.join(", ")),
        };
        let mut this = self.as_mut().rust_mut();
        this.padlock_locked = locked;
        this.encrypt = encrypt;
        this.can_send = ready.can_send() && to().next().is_some();
        this.readiness = QString::from(&words);
        self.readiness_changed();
    }

    /// Changes the mailbox. None after saying what went wrong.
    fn write<T>(self: Pin<&mut Self>, f: impl FnOnce(&mut Write<'_>) -> mail::Result<T>) -> Option<T> {
        let done = session::account(|a| {
            let out = a.mailbox.write(f)?;
            a.changed();
            Ok(out)
        });
        match done? {
            Ok(out) => Some(out),
            Err(e) => {
                self.failed(QString::from(&words::mail_error(&e)));
                None
            }
        }
    }

    pub fn save_draft(mut self: Pin<&mut Self>, doc: *mut QQuickTextDocument) -> bool {
        let d = self.collect(doc);
        let saved = self.as_mut().write(|w| compose::save_draft(w, &d));
        if saved.is_some() {
            self.as_mut().rust_mut().draft.id = saved;
        }
        saved.is_some()
    }

    pub fn send(mut self: Pin<&mut Self>, doc: *mut QQuickTextDocument) -> bool {
        // A recipient typed just now may have a key. The other way round, a
        // padlock shown closed does not open unseen: that is refused.
        let shown = self.encrypt;
        self.as_mut().evaluate();
        self.as_mut().rust_mut().encrypt |= shown;
        let d = self.collect(doc);
        if self.as_mut().write(|w| compose::queue(w, &d)).is_none() {
            return false;
        }
        // It is queued: what goes wrong now shows as the account's status.
        if let Some(Err(e)) = session::account(session::sync) {
            tracing::error!("sending: {e}");
        }
        self.sent();
        true
    }

    pub fn discard(mut self: Pin<&mut Self>) {
        if let Some(id) = self.draft.id {
            self.as_mut().write(|w| compose::delete_draft(w, id));
        }
        self.start_new();
    }
}
