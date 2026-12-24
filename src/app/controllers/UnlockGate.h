// SPDX-License-Identifier: MPL-2.0
#pragma once

#include <QObject>
#include <QString>

// What Unlock.qml asks before the app is shown (ADR 0023): whether a
// passphrase opens the accounts.
class UnlockGate : public QObject
{
    Q_OBJECT
public:
    Q_INVOKABLE bool unlock(const QString &passphrase);

    // Asks with Unlock.qml until the passphrase is right or the window is
    // closed. `given` (E3MAIL_PASSPHRASE) is tried first. Returns whether the
    // accounts are open.
    static bool run(const QString &given);
    // Saves a picture of the window instead (screenshots).
    static void grab(const QString &file);

Q_SIGNALS:
    void opened();
};
