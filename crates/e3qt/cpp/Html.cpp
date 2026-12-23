// SPDX-License-Identifier: MPL-2.0
#include "Html.h"

#include "e3qt/src/shim.cxxqt.h"

namespace Html {

QString escape(const QString &text)
{
    return e3qt::escape_html(text);
}

QString safeHref(const QString &href)
{
    return e3qt::safe_href(href);
}

QString sanitize(const QString &html)
{
    return e3qt::sanitize_html(html);
}

} // namespace Html
