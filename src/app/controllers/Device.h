// SPDX-License-Identifier: MPL-2.0
#pragma once

#include <QObject>
#include <QString>
#include <QVariantList>
#include <QtQml/qqmlregistration.h>

class MailApp;
class Notifier;
class QJSEngine;
class QQmlEngine;

// What belongs to this device and to no account: the language, notifications,
// staying connected in the background, how the calendar was last looked at.
// Kept in app.ini in the data directory.
class Device : public QObject
{
    Q_OBJECT
    QML_ELEMENT
    QML_SINGLETON
    // Empty: the system's.
    Q_PROPERTY(QString language READ language WRITE setLanguage NOTIFY languageChanged)
    Q_PROPERTY(QVariantList languages READ languages CONSTANT) // [{code, name}]
    // off | sender | full
    Q_PROPERTY(QString notificationMode READ notificationMode WRITE setNotificationMode NOTIFY notificationModeChanged)
    Q_PROPERTY(bool notificationsAvailable READ notificationsAvailable CONSTANT)
    // Android: a foreground service that keeps e3mail running (ADR 0018).
    Q_PROPERTY(bool backgroundSync READ backgroundSync WRITE setBackgroundSync NOTIFY backgroundSyncChanged)
    Q_PROPERTY(bool backgroundSyncAvailable READ backgroundSyncAvailable CONSTANT)
    // month | week | day
    Q_PROPERTY(QString calendarMode READ calendarMode WRITE setCalendarMode NOTIFY calendarModeChanged)
    // Whether this build reads pairing codes with a camera.
    Q_PROPERTY(bool scanAvailable READ scanAvailable CONSTANT)

public:
    explicit Device(const QString &dataDir, QObject *parent = nullptr);
    ~Device() override;
    // The one main() made.
    static Device *create(QQmlEngine *, QJSEngine *);

    // Announces what `app` hears of, and shows it what was clicked.
    void announceFor(MailApp *app);
    // Shows the background service, if it was on. Only at launch, while
    // e3mail is in front, may it be started.
    void resume();

    QString language() const;
    void setLanguage(const QString &code);
    QVariantList languages() const;
    QString notificationMode() const;
    void setNotificationMode(const QString &mode);
    bool notificationsAvailable() const;
    bool backgroundSync() const;
    void setBackgroundSync(bool on);
    bool backgroundSyncAvailable() const;
    QString calendarMode() const;
    void setCalendarMode(const QString &mode);
    bool scanAvailable() const;

Q_SIGNALS:
    void languageChanged();
    void notificationModeChanged();
    void backgroundSyncChanged();
    void calendarModeChanged();
    // A notification was clicked: bring the window to the front.
    void raiseRequested();

private:
    QVariant setting(const QString &key) const;
    void setSetting(const QString &key, const QVariant &value);

    static Device *s_instance;
    QString m_file;
    Notifier *m_notifier;
};
