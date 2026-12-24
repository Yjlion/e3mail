// SPDX-License-Identifier: MPL-2.0
//! What Rust asks of Qt that cxx-qt-lib does not have (cpp/Shim.h), and what
//! the C++ of the editor asks of the engine (cpp/Html.h).
// cxx leaves the comments of its functions out. Those that take a document
// need a living one.
#![allow(unsafe_code, clippy::missing_safety_doc, clippy::not_unsafe_ptr_arg_deref)]

use cxx_qt_lib::QString;

#[cxx_qt::bridge(namespace = "e3qt")]
pub mod ffi {
    #[namespace = ""]
    unsafe extern "C++" {
        include!("cxx-qt-lib/qbytearray.h");
        type QByteArray = cxx_qt_lib::QByteArray;
        include!("cxx-qt-lib/qdate.h");
        type QDate = cxx_qt_lib::QDate;
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
        include!("cxx-qt-lib/qstringlist.h");
        type QStringList = cxx_qt_lib::QStringList;
        include!("cxx-qt-lib/qtime.h");
        type QTime = cxx_qt_lib::QTime;
        include!("cxx-qt-lib/qurl.h");
        type QUrl = cxx_qt_lib::QUrl;

        include!("Shim.h");
        type QQuickTextDocument;
        type SignatureRange;
        fn clear(self: Pin<&mut SignatureRange>);
    }

    unsafe extern "C++" {
        fn translate(context: &str, text: &str, n: i32) -> QString;

        fn log(level: i32, text: &str);

        fn locale_name() -> QString;
        fn long_date(d: &QDate) -> QString;
        fn short_date(d: &QDate) -> QString;
        fn short_time(t: &QTime) -> QString;
        fn short_date_time(d: &QDate, t: &QTime) -> QString;
        fn long_date_time(d: &QDate, t: &QTime) -> QString;
        fn data_size(bytes: i64) -> QString;
        fn day_name(weekday: i32, brief: bool) -> QString;
        fn number(n: i32) -> QString;
        fn separated_list(items: &QStringList) -> QString;
        fn first_day_of_week() -> i32;

        fn write_file(url: &QUrl, data: &QByteArray) -> bool;
        fn read_file(url: &QUrl, data: &mut QByteArray) -> bool;
        fn file_name(url: &QUrl) -> QString;
        fn mime_type_for(file_name: &QString) -> QString;
        fn open_in_browser(url: &QString) -> bool;
        fn machine_name() -> QString;
        fn put_inline_image(message: &QString, index: i32, data: &QByteArray, mime_type: &QString) -> QString;

        /// # Safety
        /// `doc` is null or points to a live document.
        unsafe fn fill_document(doc: *mut QQuickTextDocument, html: &QString, text: &QString);
        /// # Safety
        /// `doc` is null or points to a live document.
        unsafe fn read_document(doc: *mut QQuickTextDocument, html: &mut QString, text: &mut QString);
        fn new_signature_range() -> UniquePtr<SignatureRange>;
        /// # Safety
        /// `doc` is null or points to a live document.
        unsafe fn place_signature(
            doc: *mut QQuickTextDocument,
            range: Pin<&mut SignatureRange>,
            html: &QString,
            text: &QString,
        );
        /// # Safety
        /// `doc` is null or points to a live document.
        unsafe fn swap_signature(
            doc: *mut QQuickTextDocument,
            range: Pin<&mut SignatureRange>,
            html: &QString,
            text: &QString,
            position: i32,
        );
    }

    extern "Rust" {
        fn escape_html(text: &QString) -> QString;
        fn safe_href(href: &QString) -> QString;
        fn sanitize_html(html: &QString) -> QString;
    }
}

fn escape_html(text: &QString) -> QString {
    QString::from(&e3core::mime::html::escape_html(&text.to_string()))
}

fn safe_href(href: &QString) -> QString {
    QString::from(&e3core::mime::html::safe_href(&href.to_string()).unwrap_or_default())
}

fn sanitize_html(html: &QString) -> QString {
    QString::from(&e3core::mime::html::sanitize_html(&html.to_string()).html)
}

/// The HTML and the plain text of an editor's document, through the
/// composer's whitelist. Empty for a null one.
pub fn read_document(doc: *mut ffi::QQuickTextDocument) -> (String, String) {
    let (mut html, mut text) = (QString::default(), QString::default());
    // SAFETY: QML passes a live document or null.
    unsafe { ffi::read_document(doc, &mut html, &mut text) };
    (html.to_string(), text.to_string())
}

pub fn fill_document(doc: *mut ffi::QQuickTextDocument, html: &str, text: &str) {
    // SAFETY: as above.
    unsafe { ffi::fill_document(doc, &QString::from(html), &QString::from(text)) };
}
