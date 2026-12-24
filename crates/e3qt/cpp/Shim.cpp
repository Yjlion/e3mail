// SPDX-License-Identifier: MPL-2.0
#include "Shim.h"

#include "FileIo.h"
#include "InlineImages.h"
#include "RichText.h"

#include <QCoreApplication>
#include <QDateTime>
#include <QDesktopServices>
#include <QLocale>
#include <QLoggingCategory>
#include <QMimeDatabase>
#include <QSysInfo>
#include <QTextCursor>
#include <QTextDocument>

Q_LOGGING_CATEGORY(engineLog, "e3.engine")

namespace e3qt {

QString translate(rust::Str context, rust::Str text, int n)
{
    // Not terminated by a zero, as a Str is not.
    const std::string c(context), t(text);
    return QCoreApplication::translate(c.c_str(), t.c_str(), nullptr, n);
}

void log(int level, rust::Str text)
{
    const QByteArray line(text.data(), qsizetype(text.size()));
    switch (level) {
    case 3: qCCritical(engineLog, "%s", line.constData()); break;
    case 2: qCWarning(engineLog, "%s", line.constData()); break;
    case 1: qCInfo(engineLog, "%s", line.constData()); break;
    default: qCDebug(engineLog, "%s", line.constData());
    }
}

QString locale_name()
{
    return QLocale().name();
}

QString long_date(const QDate &d)
{
    return QLocale().toString(d, QLocale::LongFormat);
}

QString short_date(const QDate &d)
{
    return QLocale().toString(d, QLocale::ShortFormat);
}

QString short_time(const QTime &t)
{
    return QLocale().toString(t, QLocale::ShortFormat);
}

QString short_date_time(const QDate &d, const QTime &t)
{
    return QLocale().toString(QDateTime(d, t), QLocale::ShortFormat);
}

QString long_date_time(const QDate &d, const QTime &t)
{
    return QLocale().toString(QDateTime(d, t), QLocale::LongFormat);
}

QString data_size(::std::int64_t bytes)
{
    return QLocale().formattedDataSize(bytes);
}

QString day_name(int weekday, bool brief)
{
    return brief ? QLocale().standaloneDayName(weekday, QLocale::ShortFormat)
                 : QLocale().dayName(weekday, QLocale::LongFormat);
}

QString number(int n)
{
    return QLocale().toString(n);
}

QString separated_list(const QStringList &items)
{
    return QLocale().createSeparatedList(items);
}

int first_day_of_week()
{
    return int(QLocale().firstDayOfWeek());
}

bool write_file(const QUrl &url, const QByteArray &data)
{
    return FileIo::write(url, data);
}

bool read_file(const QUrl &url, QByteArray &data)
{
    const auto read = FileIo::read(url);
    data = read.value_or(QByteArray());
    return read.has_value();
}

QString file_name(const QUrl &url)
{
    return FileIo::displayName(url);
}

QString mime_type_for(const QString &file_name)
{
    return QMimeDatabase().mimeTypeForFile(file_name, QMimeDatabase::MatchExtension).name();
}

bool open_in_browser(const QString &url)
{
    return QDesktopServices::openUrl(QUrl(url));
}

QString machine_name()
{
    const QString host = QSysInfo::machineHostName().section(u'.', 0, 0);
    return host.isEmpty() || host == QLatin1String("localhost") ? QSysInfo::prettyProductName() : host;
}

QString put_inline_image(const QString &message, int index, const QByteArray &data, const QString &mime_type)
{
    const QImage img = InlineImages::decode(data, mime_type);
    return img.isNull() ? QString() : InlineImages::put(message, index, img);
}

void fill_document(QQuickTextDocument *doc, const QString &html, const QString &text)
{
    if (!doc)
        return;
    QTextDocument *td = doc->textDocument();
    td->clear();
    if (html.isEmpty())
        td->setPlainText(text);
    else
        RichText::load(td, html);
}

void read_document(QQuickTextDocument *doc, QString &html, QString &text)
{
    if (!doc)
        return;
    const RichText::Output out = RichText::render(doc->textDocument());
    html = out.html;
    text = out.text;
}

std::unique_ptr<SignatureRange> new_signature_range()
{
    return std::make_unique<SignatureRange>();
}

void place_signature(QQuickTextDocument *doc, SignatureRange &range, const QString &html, const QString &text)
{
    if (!doc)
        return;
    // Then comes the quote, which starts with empty lines of its own.
    QTextCursor c(doc->textDocument());
    c.beginEditBlock();
    c.insertText(QStringLiteral("\n\n"));
    range.place(c, html, text);
    c.endEditBlock();
}

void swap_signature(QQuickTextDocument *doc, SignatureRange &range, const QString &html, const QString &text,
                    int position)
{
    if (!doc)
        return;
    const bool any = !html.isEmpty() || !text.isEmpty();
    QTextDocument *td = doc->textDocument();
    QTextCursor c(td);
    c.beginEditBlock();
    if (range.take(c)) {
        if (any)
            range.place(c, html, text);
    } else if (any) {
        c.setPosition(qBound(0, position, td->characterCount() - 1));
        c.insertBlock();
        range.place(c, html, text);
        c.insertBlock();
    }
    c.endEditBlock();
}

} // namespace e3qt
