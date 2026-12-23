// SPDX-License-Identifier: MPL-2.0
#pragma once

#include <QString>

// The engine's HTML rules (e3core, mime/html.rs), for the C++ that deals
// with the editor's documents.
namespace Html {

QString escape(const QString &text);
// The address in its canonical form if it is http(s) or mailto, else empty.
QString safeHref(const QString &href);
QString sanitize(const QString &html);

} // namespace Html
