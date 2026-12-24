// SPDX-License-Identifier: MPL-2.0
//! The app's main object and its list of messages, as QML sees them. What
//! they do is in `mail_app` and `message_list`.
#![allow(unsafe_code, clippy::too_many_arguments)]

pub use ffi::{MailApp, MessageListModel, QAbstractListModel};

use crate::mail_app::MailAppRust;
use crate::message_list::MessageListModelRust;

#[cxx_qt::bridge]
pub mod ffi {
    unsafe extern "C++Qt" {
        include!(<QtCore/QAbstractListModel>);
        #[qobject]
        type QAbstractListModel;
    }

    unsafe extern "C++" {
        include!("cxx-qt-lib/qbytearray.h");
        include!("cxx-qt-lib/qdatetime.h");
        type QDateTime = cxx_qt_lib::QDateTime;
        include!("cxx-qt-lib/qhash.h");
        type QHash_i32_QByteArray = cxx_qt_lib::QHash<cxx_qt_lib::QHashPair_i32_QByteArray>;
        include!("cxx-qt-lib/qlist.h");
        type QList_QVariant = cxx_qt_lib::QList<cxx_qt_lib::QVariant>;
        include!("cxx-qt-lib/qmap.h");
        type QMap_QString_QVariant = cxx_qt_lib::QMap<cxx_qt_lib::QMapPair_QString_QVariant>;
        include!("cxx-qt-lib/qmodelindex.h");
        type QModelIndex = cxx_qt_lib::QModelIndex;
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
        include!("cxx-qt-lib/qstringlist.h");
        type QStringList = cxx_qt_lib::QStringList;
        include!("cxx-qt-lib/qurl.h");
        type QUrl = cxx_qt_lib::QUrl;
        include!("cxx-qt-lib/qvariant.h");
        type QVariant = cxx_qt_lib::QVariant;

        include!("Shim.h");
        type QQuickTextDocument = crate::shim::ffi::QQuickTextDocument;
    }

    #[namespace = "rust::cxxqtlib1"]
    unsafe extern "C++" {
        include!("cxx-qt-lib/common.h");
        #[cxx_name = "make_unique"]
        fn new_message_list() -> UniquePtr<MessageListModel>;
        #[cxx_name = "make_unique"]
        fn new_mail_app() -> UniquePtr<MailApp>;
    }

    // The list pane: one row a message.
    #[auto_cxx_name]
    unsafe extern "RustQt" {
        #[qobject]
        #[base = QAbstractListModel]
        #[qml_element]
        #[qml_uncreatable]
        #[qproperty(i32, count, READ = length, NOTIFY = count_changed)]
        type MessageListModel = super::MessageListModelRust;

        #[qsignal]
        fn count_changed(self: Pin<&mut MessageListModel>);
        fn length(self: &MessageListModel) -> i32;
        /// The row of a message, or -1.
        #[qinvokable]
        fn index_of(self: &MessageListModel, id: i64) -> i32;
        #[qinvokable]
        fn id_at(self: &MessageListModel, row: i32) -> i64;

        #[cxx_override]
        fn row_count(self: &MessageListModel, parent: &QModelIndex) -> i32;
        #[cxx_override]
        fn data(self: &MessageListModel, index: &QModelIndex, role: i32) -> QVariant;
        #[cxx_override]
        fn role_names(self: &MessageListModel) -> QHash_i32_QByteArray;
        #[inherit]
        fn index(self: &MessageListModel, row: i32, column: i32, parent: &QModelIndex) -> QModelIndex;
        #[inherit]
        fn begin_reset_model(self: Pin<&mut MessageListModel>);
        #[inherit]
        fn end_reset_model(self: Pin<&mut MessageListModel>);
    }

    // Everything the UI reads and does, for the selected account. What
    // belongs to one account (selection, thread, labels, counts) is reset in
    // one place, `switch_account`, so that a label's or message's id from one
    // account can never be shown against another.
    #[auto_cxx_name]
    unsafe extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qml_singleton]
        #[qproperty(QString, version, READ, CONSTANT)]
        #[qproperty(bool, portable, READ, CONSTANT)]
        // What the code of a device that adds another starts with.
        #[qproperty(QString, pairing_prefix, READ, CONSTANT)]
        #[qproperty(bool, first_run_acknowledged, READ = is_first_run_acknowledged, NOTIFY = first_run_changed)]
        #[qproperty(bool, has_accounts, READ = any_accounts, NOTIFY = accounts_changed)]
        #[qproperty(QList_QVariant, accounts, READ = account_list, NOTIFY = accounts_changed)]
        #[qproperty(i32, current_account_id, READ = selected_account, NOTIFY = account_changed)]
        #[qproperty(QString, account_addr, READ = selected_addr, NOTIFY = account_changed)]
        #[qproperty(QString, account_name, READ = selected_name, NOTIFY = account_changed)]
        // online, offline, auth or cert.
        #[qproperty(QString, account_status, READ = selected_status, NOTIFY = status_changed)]
        #[qproperty(QString, account_status_detail, READ = selected_status_detail, NOTIFY = status_changed)]
        // The provider the account signs in with (ADR 0019), "Google" or
        // "Microsoft"; empty for a password.
        #[qproperty(QString, account_signs_in_with, READ = selected_provider, NOTIFY = status_changed)]
        // Older mail the first sync is still downloading, newest first.
        #[qproperty(i32, older_remaining, READ = older_to_come, NOTIFY = status_changed)]
        // While the status is "cert": {server, fingerprint}; otherwise empty.
        #[qproperty(QMap_QString_QVariant, refused_certificate, READ = refused, NOTIFY = status_changed)]
        // Other devices of this account (ADR 0010): [{id, name, online, lastSeen}]
        #[qproperty(QList_QVariant, devices, READ = device_list, NOTIFY = devices_changed)]
        #[qproperty(QString, device_name, READ = this_device, WRITE = set_device_name, NOTIFY = devices_changed)]
        // The device that removed this one from the account while it was
        // away, until the person has seen it; empty otherwise.
        #[qproperty(QString, removed_by, READ = remover, NOTIFY = devices_changed)]
        // "default", "off", or a relay URL.
        #[qproperty(QString, relay, READ = relay_setting, WRITE = set_relay, NOTIFY = devices_changed)]
        #[qproperty(QString, current_tag, READ, NOTIFY = view_changed)]
        #[qproperty(i64, current_label_id, READ, NOTIFY = view_changed)]
        #[qproperty(QString, search_text, READ, NOTIFY = view_changed)]
        #[qproperty(*mut MessageListModel, messages, READ = message_list, CONSTANT)]
        #[qproperty(QList_QVariant, labels, READ, NOTIFY = labels_changed)]
        #[qproperty(QMap_QString_QVariant, counts, READ, NOTIFY = counts_changed)]
        // [{id, name, preview, isDefault}], sorted by name.
        #[qproperty(QList_QVariant, signatures, READ, NOTIFY = signatures_changed)]
        // An id, or empty for no signature on new mail.
        #[qproperty(QString, default_signature, READ, WRITE = choose_signature, NOTIFY = signatures_changed)]
        #[qproperty(i64, selected_message_id, READ, NOTIFY = selection_changed)]
        #[qproperty(QList_QVariant, thread, READ, NOTIFY = selection_changed)]
        type MailApp = super::MailAppRust;

        #[qsignal]
        fn first_run_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn accounts_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn account_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn status_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn view_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn labels_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn counts_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn signatures_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn selection_changed(self: Pin<&mut MailApp>);
        #[qsignal]
        fn devices_changed(self: Pin<&mut MailApp>);
        /// An event, an answer, or another device changed it.
        #[qsignal]
        fn calendar_changed(self: Pin<&mut MailApp>);
        /// A reminder was clicked: show this event.
        #[qsignal]
        fn show_event_requested(self: Pin<&mut MailApp>, uid: QString);
        /// For the person to read, in passing.
        #[qsignal]
        fn notify(self: Pin<&mut MailApp>, message: QString);
        /// In any account, not only the one on screen.
        #[qsignal]
        fn new_mail(
            self: Pin<&mut MailApp>,
            account_id: i32,
            addr: QString,
            message_id: i64,
            from: QString,
            subject: QString,
        );
        #[qsignal]
        fn reminder_due(self: Pin<&mut MailApp>, account_id: i32, uid: QString, title: QString, body: QString);

        // Pairing, on the device that has the account: the code is ready to
        // be shown; someone read it, and waits for allowPairing or
        // denyPairing; it is over.
        #[qsignal]
        fn pairing_ready(self: Pin<&mut MailApp>, code: QString);
        #[qsignal]
        fn pairing_requested(self: Pin<&mut MailApp>, device_name: QString);
        #[qsignal]
        fn pairing_progress(self: Pin<&mut MailApp>, percent: i32);
        #[qsignal]
        fn pairing_finished(self: Pin<&mut MailApp>, ok: bool, message: QString);
        // And on the new one.
        #[qsignal]
        fn join_waiting(self: Pin<&mut MailApp>);
        #[qsignal]
        fn join_progress(self: Pin<&mut MailApp>, percent: i32);
        #[qsignal]
        fn join_finished(self: Pin<&mut MailApp>, ok: bool, message: QString);

        fn is_first_run_acknowledged(self: &MailApp) -> bool;
        fn any_accounts(self: &MailApp) -> bool;
        fn account_list(self: &MailApp) -> QList_QVariant;
        fn selected_account(self: &MailApp) -> i32;
        fn selected_addr(self: &MailApp) -> QString;
        fn selected_name(self: &MailApp) -> QString;
        fn selected_status(self: &MailApp) -> QString;
        fn selected_status_detail(self: &MailApp) -> QString;
        fn selected_provider(self: &MailApp) -> QString;
        fn older_to_come(self: &MailApp) -> i32;
        fn refused(self: &MailApp) -> QMap_QString_QVariant;
        fn device_list(self: &MailApp) -> QList_QVariant;
        fn this_device(self: &MailApp) -> QString;
        fn set_device_name(self: Pin<&mut MailApp>, name: QString);
        fn remover(self: &MailApp) -> QString;
        fn relay_setting(self: &MailApp) -> QString;
        fn set_relay(self: Pin<&mut MailApp>, relay: QString);
        fn message_list(self: &MailApp) -> *mut MessageListModel;
        fn choose_signature(self: Pin<&mut MailApp>, id: QString);

        // Accounts.
        #[qinvokable]
        fn acknowledge_first_run(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn select_account(self: Pin<&mut MailApp>, id: i32);
        #[qinvokable]
        fn remove_account(self: Pin<&mut MailApp>, id: i32);
        /// Signs in again in the browser, for an account whose sign-in a
        /// provider no longer renews.
        #[qinvokable]
        fn sign_in_again(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn trust_refused_certificate(self: Pin<&mut MailApp>);
        /// "in" or "smtp": back to TLS's own judgement.
        #[qinvokable]
        fn forget_certificate(self: Pin<&mut MailApp>, server: &QString);
        #[qinvokable]
        fn sync_now(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn refresh(self: Pin<&mut MailApp>);

        // What is shown.
        #[qinvokable]
        fn select_tag(self: Pin<&mut MailApp>, tag: &QString);
        #[qinvokable]
        fn select_label(self: Pin<&mut MailApp>, label_id: i64);
        #[qinvokable]
        fn set_search(self: Pin<&mut MailApp>, text: &QString);
        #[qinvokable]
        fn select_message(self: Pin<&mut MailApp>, id: i64);

        // Messages.
        #[qinvokable]
        fn mark_read(self: Pin<&mut MailApp>, id: i64, read: bool);
        #[qinvokable]
        fn trash(self: Pin<&mut MailApp>, id: i64);
        #[qinvokable]
        fn restore(self: Pin<&mut MailApp>, id: i64);
        #[qinvokable]
        fn purge(self: Pin<&mut MailApp>, id: i64);
        #[qinvokable]
        fn archive(self: Pin<&mut MailApp>, id: i64, archived: bool);
        #[qinvokable]
        fn empty_trash(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn accept(self: Pin<&mut MailApp>, addr: &QString);
        #[qinvokable]
        fn block(self: Pin<&mut MailApp>, pattern: &QString);
        #[qinvokable]
        fn unblock(self: Pin<&mut MailApp>, pattern: &QString);
        #[qinvokable]
        fn blocklist(self: &MailApp) -> QStringList;
        #[qinvokable]
        fn set_label(self: Pin<&mut MailApp>, message_id: i64, label_id: i64, on: bool);
        #[qinvokable]
        fn create_label(self: Pin<&mut MailApp>, name: &QString, color: &QString) -> i64;
        #[qinvokable]
        fn rename_label(self: Pin<&mut MailApp>, label_id: i64, name: &QString, color: &QString);
        #[qinvokable]
        fn delete_label(self: Pin<&mut MailApp>, label_id: i64);
        #[qinvokable]
        fn suggested_file_name(self: &MailApp, message_id: i64, index: i32) -> QString;
        #[qinvokable]
        fn save_attachment(self: Pin<&mut MailApp>, message_id: i64, index: i32, dest: &QUrl) -> bool;
        /// For the source dialog: {retained, encrypted, original, decrypted,
        /// decryptError, subject, fileName}, and outline and innerOutline:
        /// [{depth, type, encoding, filename, size}].
        #[qinvokable]
        fn message_source(self: &MailApp, message_id: i64) -> QMap_QString_QVariant;
        #[qinvokable]
        fn shorten_source(self: &MailApp, source: &QString) -> QString;
        /// What can be saved: {retained, encrypted}.
        #[qinvokable]
        fn export_info(self: &MailApp, message_id: i64) -> QMap_QString_QVariant;
        /// The message as a .eml: as received or sent, or decrypted.
        #[qinvokable]
        fn save_message(self: Pin<&mut MailApp>, message_id: i64, dest: &QUrl, decrypted: bool) -> bool;
        #[qinvokable]
        fn suggested_eml_name(self: &MailApp, message_id: i64) -> QString;
        #[qinvokable]
        fn open_link(self: &MailApp, url: &QString);
        /// A disappearing message's lifetime in words: "1 hour", "4 weeks".
        #[qinvokable]
        fn lifetime(self: &MailApp, seconds: i32) -> QString;

        // The calendar (ADR 0025).
        /// Occurrences in [from, to): [{uid, title, start, end, allDay,
        /// location, description, url, organizer, organizerName, mine,
        /// status, myStatus, recurring, recurrence, attendees: [{addr, name,
        /// status}], reminder, when, timeText, day, lastDay, movable, sent}].
        #[qinvokable]
        fn calendar_events(self: &MailApp, from: &QDateTime, to: &QDateTime) -> QList_QVariant;
        /// One event as the editor holds it: also {startDate, startTime,
        /// endDate, endTime, attendees (a line), freq, interval, byDay:
        /// [1..7], ends (never|count|until), count, untilDate}.
        #[qinvokable]
        fn calendar_event(self: &MailApp, uid: &QString) -> QMap_QString_QVariant;
        /// Saves what the editor holds. The uid, or empty after a toast.
        #[qinvokable]
        fn save_event(self: Pin<&mut MailApp>, fields: &QMap_QString_QVariant, send_update: bool) -> QString;
        #[qinvokable]
        fn cancel_event(self: Pin<&mut MailApp>, uid: &QString, send_cancel: bool);
        #[qinvokable]
        fn remove_event(self: Pin<&mut MailApp>, uid: &QString);
        /// accept | tentative | decline
        #[qinvokable]
        fn reply_to_invitation(self: Pin<&mut MailApp>, message_id: i64, answer: &QString);
        #[qinvokable]
        fn add_invitation_to_calendar(self: Pin<&mut MailApp>, message_id: i64);
        /// A structured card's item (ADR 0024).
        #[qinvokable]
        fn add_structured_to_calendar(self: Pin<&mut MailApp>, message_id: i64, item: i32) -> QString;
        #[qinvokable]
        fn export_event(self: Pin<&mut MailApp>, uid: &QString, dest: &QUrl) -> bool;
        #[qinvokable]
        fn suggested_event_file_name(self: &MailApp, uid: &QString) -> QString;
        #[qinvokable]
        fn describe_recurrence(self: &MailApp, rrule: &QString) -> QString;
        /// Whether mail to these attendees would be encrypted, and who lacks
        /// a key: {encrypt, missing: [addr], canSend}.
        #[qinvokable]
        fn attendee_policy(self: &MailApp, attendees: &QString) -> QMap_QString_QVariant;
        #[qinvokable]
        fn calendar_reminder_default(self: &MailApp) -> i32;
        /// An ISO date as the locale writes it in full.
        #[qinvokable]
        fn format_day(self: &MailApp, iso_date: &QString) -> QString;
        /// `days` days from `first_day` (an ISO date) as a grid of hours:
        /// {title, briefTitle, first, hours: [24 labels], days: [{iso,
        /// weekday, number, label, today, blocks: [an occurrence, with
        /// startMin, endMin, column, columns, before, after]}], bars: [an
        /// occurrence with firstDay, days, lane, before, after], lanes}.
        #[qinvokable]
        fn calendar_grid(self: &MailApp, first_day: &QString, days: i32) -> QMap_QString_QVariant;
        /// The first day of the week it is in, as the locale counts weeks.
        #[qinvokable]
        fn week_start(self: &MailApp, iso_date: &QString) -> QString;
        /// Dragged in the grid: it starts at `start_min` minutes into `day`
        /// and lasts as long as before. The uid, or empty when it may not be
        /// moved.
        #[qinvokable]
        fn reschedule_event(
            self: Pin<&mut MailApp>,
            uid: &QString,
            day: &QString,
            start_min: i32,
            send_update: bool,
        ) -> QString;
        /// Its lower edge dragged: it ends at `end_min` minutes into `day`.
        #[qinvokable]
        fn stretch_event(
            self: Pin<&mut MailApp>,
            uid: &QString,
            day: &QString,
            end_min: i32,
            send_update: bool,
        ) -> QString;

        // Contacts.
        #[qinvokable]
        fn contacts(self: &MailApp, filter: &QString) -> QList_QVariant;
        #[qinvokable]
        fn contact(self: &MailApp, id: i64) -> QMap_QString_QVariant;
        #[qinvokable]
        fn complete_address(self: &MailApp, prefix: &QString) -> QStringList;
        /// The new id, or 0.
        #[qinvokable]
        fn create_contact(self: Pin<&mut MailApp>, addr: &QString, name: &QString) -> i64;
        /// name, organization, title, notes, birthday, phones: [{label,
        /// number}]
        #[qinvokable]
        fn set_contact_details(self: Pin<&mut MailApp>, id: i64, details: &QMap_QString_QVariant);
        #[qinvokable]
        fn remove_contact(self: Pin<&mut MailApp>, id: i64);
        /// -1 inherits the account's mode; 0 lenient, 1 opportunistic,
        /// 2 strict.
        #[qinvokable]
        fn set_contact_encryption(self: Pin<&mut MailApp>, id: i64, mode: i32);
        /// Trust set by hand (ADR 0022): "on", "off" or "auto".
        #[qinvokable]
        fn set_contact_trust(self: Pin<&mut MailApp>, id: i64, trust: &QString);
        #[qinvokable]
        fn import_contacts(self: Pin<&mut MailApp>, file: &QUrl);
        /// The address book, as "vcf" or "csv".
        #[qinvokable]
        fn export_contacts(self: Pin<&mut MailApp>, file: &QUrl, format: &QString);
        #[qinvokable]
        fn export_contact(self: Pin<&mut MailApp>, id: i64, file: &QUrl);
        #[qinvokable]
        fn suggested_contact_file_name(self: &MailApp, id: i64) -> QString;

        // SecureJoin (ADR 0021).
        /// This account's invite, as a QR code's text.
        #[qinvokable]
        fn secure_join_invite(self: Pin<&mut MailApp>) -> QString;
        /// A new one, which revokes the old.
        #[qinvokable]
        fn renew_secure_join_invite(self: Pin<&mut MailApp>) -> QString;
        #[qinvokable]
        fn is_secure_join_invite(self: &MailApp, text: &QString) -> bool;
        #[qinvokable]
        fn secure_join_address(self: &MailApp, text: &QString) -> QString;
        /// Starts from someone else's. What stopped it, or empty once the
        /// first message is queued.
        #[qinvokable]
        fn secure_join(self: Pin<&mut MailApp>, text: &QString) -> QString;
        /// none | waiting | done | failed, for the address an invite named.
        #[qinvokable]
        fn secure_join_state(self: &MailApp, addr: &QString) -> QString;

        // Devices.
        #[qinvokable]
        fn start_pairing(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn allow_pairing(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn deny_pairing(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn cancel_pairing(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn remove_device(self: Pin<&mut MailApp>, id: &QString);
        #[qinvokable]
        fn dismiss_removed(self: Pin<&mut MailApp>);
        /// The account a code is for; empty if it is not a code.
        #[qinvokable]
        fn code_account(self: &MailApp, code: &QString) -> QString;
        /// False if it is not a code.
        #[qinvokable]
        fn join_device(self: Pin<&mut MailApp>, code: &QString, device_name: &QString) -> bool;
        #[qinvokable]
        fn cancel_join(self: Pin<&mut MailApp>);
        #[qinvokable]
        fn default_device_name(self: &MailApp) -> QString;

        // Settings.
        #[qinvokable]
        fn settings(self: &MailApp) -> QMap_QString_QVariant;
        #[qinvokable]
        fn set_setting(self: Pin<&mut MailApp>, key: &QString, value: &QVariant);
        /// The passphrase that guards every account's key (ADR 0023): set,
        /// changed, or removed with an empty `next`. What stopped it.
        #[qinvokable]
        fn set_passphrase(self: Pin<&mut MailApp>, current: &QString, next: &QString) -> QString;
        #[qinvokable]
        fn has_passphrase(self: &MailApp) -> bool;
        /// The signature editor's document, filled from a signature and
        /// saved to one. The id: a new one when `id` is empty.
        #[qinvokable]
        fn load_signature(self: &MailApp, id: &QString, doc: *mut QQuickTextDocument);
        #[qinvokable]
        fn save_signature(
            self: Pin<&mut MailApp>,
            id: &QString,
            name: &QString,
            doc: *mut QQuickTextDocument,
        ) -> QString;
        #[qinvokable]
        fn remove_signature(self: Pin<&mut MailApp>, id: &QString);
        #[qinvokable]
        fn signature_name(self: &MailApp, id: &QString) -> QString;
    }

    impl cxx_qt::Initialize for MailApp {}
    impl cxx_qt::Threading for MailApp {}
}
