// SPDX-License-Identifier: MPL-2.0
#pragma once

#include "SignatureRange.h"

#include "rust/cxx.h"

#include <QByteArray>
#include <QDate>
#include <QQuickTextDocument>
#include <QString>
#include <QStringList>
#include <QTime>
#include <QUrl>

// What the Rust side asks of Qt: translations, the locale, files that may be
// content:// on Android, and the editor's documents.
namespace e3qt {

// QCoreApplication::translate. `n` below 0: not counted.
QString translate(rust::Str context, rust::Str text, int n);

// 3 error, 2 warning, 1 information, 0 less; in the category e3.engine.
// From any thread.
void log(int level, rust::Str text);

// The locale the interface is shown in (Languages.cpp sets the default one).
QString locale_name(); // "de_DE"
QString long_date(const QDate &d);
QString short_date(const QDate &d);
QString short_time(const QTime &t);
QString short_date_time(const QDate &d, const QTime &t);
QString long_date_time(const QDate &d, const QTime &t);
QString data_size(::std::int64_t bytes);
QString day_name(int weekday, bool brief); // 1: Monday
QString number(int n);
QString separated_list(const QStringList &items);
int first_day_of_week(); // 1: Monday

bool write_file(const QUrl &url, const QByteArray &data);
// False, and nothing in `data`, if it cannot be read.
bool read_file(const QUrl &url, QByteArray &data);
QString file_name(const QUrl &url);
QString mime_type_for(const QString &file_name);
bool open_in_browser(const QString &url);
// The machine's name, or failing that the system's.
QString machine_name();

// Keeps an image a message carries, for image://cid/. Empty if it is none
// that is shown.
QString put_inline_image(const QString &message, int index, const QByteArray &data, const QString &mime_type);

// The editor's documents. A null document is left alone.
void fill_document(QQuickTextDocument *doc, const QString &html, const QString &text);
void read_document(QQuickTextDocument *doc, QString &html, QString &text);

std::unique_ptr<SignatureRange> new_signature_range();
// Two empty lines to write in, then the signature, at the top.
void place_signature(QQuickTextDocument *doc, SignatureRange &range, const QString &html, const QString &text);
// Swaps the signature for another, or takes it out when `html` and `text`
// are empty. One that was edited stays, and the new one goes in at
// `position`.
void swap_signature(QQuickTextDocument *doc, SignatureRange &range, const QString &html, const QString &text,
                    int position);

} // namespace e3qt
