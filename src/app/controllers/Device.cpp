// SPDX-License-Identifier: MPL-2.0
#include "Device.h"

#include "AndroidSync.h"
#include "Languages.h"
#include "Notifier.h"
#include "NotifierBackends.h"

#include "e3qt/src/qobjects.cxxqt.h"

#include <QGuiApplication>
#include <QQmlEngine>
#include <QSettings>

Device *Device::s_instance = nullptr;

Device::Device(const QString &dataDir, QObject *parent)
    : QObject(parent), m_file(dataDir + QStringLiteral("/app.ini")),
      m_notifier(new Notifier(makeSystemNotifierBackend(), this))
{
    s_instance = this;
    m_notifier->setMode(Notifier::modeFromString(setting(QStringLiteral("notifications")).toString()));
    m_notifier->setWindowActive([] { return QGuiApplication::applicationState() == Qt::ApplicationActive; });
    androidsync::onStopPressed([this] { setBackgroundSync(false); });
}

Device::~Device()
{
    s_instance = nullptr;
}

Device *Device::create(QQmlEngine *, QJSEngine *)
{
    QQmlEngine::setObjectOwnership(s_instance, QQmlEngine::CppOwnership);
    return s_instance;
}

void Device::announceFor(MailApp *app)
{
    const auto count = [this, app] { m_notifier->setAccountCount(int(app->accountList().size())); };
    connect(app, &MailApp::accountsChanged, m_notifier, count);
    count();
    connect(app, &MailApp::newMail, m_notifier, &Notifier::arrived);
    connect(app, &MailApp::reminderDue, m_notifier, &Notifier::remind);
    connect(m_notifier, &Notifier::activated, app, [this, app](int accountId, qint64 msgId) {
        if (accountId >= 0) {
            app->selectAccount(accountId);
            app->selectTag(QStringLiteral("inbox"));
            if (msgId)
                app->selectMessage(msgId);
        }
        Q_EMIT raiseRequested();
    });
    connect(m_notifier, &Notifier::reminderActivated, app, [this, app](int accountId, const QString &uid) {
        app->selectAccount(accountId);
        Q_EMIT app->showEventRequested(uid);
        Q_EMIT raiseRequested();
    });
}

void Device::resume()
{
    if (backgroundSync())
        androidsync::start();
}

QVariant Device::setting(const QString &key) const
{
    return QSettings(m_file, QSettings::IniFormat).value(key);
}

void Device::setSetting(const QString &key, const QVariant &value)
{
    QSettings(m_file, QSettings::IniFormat).setValue(key, value);
}

QString Device::language() const
{
    return setting(QStringLiteral("language")).toString();
}

void Device::setLanguage(const QString &code)
{
    if (code == language())
        return;
    if (code.isEmpty())
        QSettings(m_file, QSettings::IniFormat).remove(QStringLiteral("language"));
    else
        setSetting(QStringLiteral("language"), code);
    Languages::install(code);
    Q_EMIT languageChanged();
}

QVariantList Device::languages() const
{
    QVariantList out;
    for (const Languages::Entry &e : Languages::available())
        out.append(QVariantMap{{QStringLiteral("code"), e.code}, {QStringLiteral("name"), e.name}});
    return out;
}

QString Device::notificationMode() const
{
    return Notifier::modeToString(m_notifier->mode());
}

void Device::setNotificationMode(const QString &mode)
{
    const Notifier::Mode m = Notifier::modeFromString(mode);
    if (m == m_notifier->mode())
        return;
    m_notifier->setMode(m);
    setSetting(QStringLiteral("notifications"), Notifier::modeToString(m));
    Q_EMIT notificationModeChanged();
}

bool Device::notificationsAvailable() const
{
    return m_notifier->available();
}

bool Device::backgroundSync() const
{
    return androidsync::available() && setting(QStringLiteral("backgroundSync")).toBool();
}

void Device::setBackgroundSync(bool on)
{
    if (!androidsync::available() || on == backgroundSync())
        return;
    setSetting(QStringLiteral("backgroundSync"), on);
    on ? androidsync::start() : androidsync::stop();
    Q_EMIT backgroundSyncChanged();
}

bool Device::backgroundSyncAvailable() const
{
    return androidsync::available();
}

QString Device::calendarMode() const
{
    const QString mode = setting(QStringLiteral("calendarMode")).toString();
    return mode == QLatin1String("week") || mode == QLatin1String("day") ? mode : QStringLiteral("month");
}

void Device::setCalendarMode(const QString &mode)
{
    if (mode == calendarMode()
        || (mode != QLatin1String("month") && mode != QLatin1String("week") && mode != QLatin1String("day")))
        return;
    setSetting(QStringLiteral("calendarMode"), mode);
    Q_EMIT calendarModeChanged();
}

bool Device::scanAvailable() const
{
#ifdef E3MAIL_HAVE_CAMERA
    return true;
#else
    return false;
#endif
}
