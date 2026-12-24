// SPDX-License-Identifier: MPL-2.0
#include "UnlockGate.h"

#include "e3qt/src/start.cxxqt.h"

#include <QEventLoop>
#include <QGuiApplication>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickWindow>
#include <QTimer>

#include <functional>

namespace {

// Shows Unlock.qml while `f` runs. Closing it does not end the application.
void withWindow(UnlockGate &gate, const std::function<void(QQuickWindow *, QEventLoop &)> &f)
{
    const bool quitOnClose = QGuiApplication::quitOnLastWindowClosed();
    QGuiApplication::setQuitOnLastWindowClosed(false);
    {
        QQmlApplicationEngine engine;
        engine.rootContext()->setContextProperty(QStringLiteral("Gate"), &gate);
        engine.loadFromModule("E3mail", "Unlock");
        auto *window = engine.rootObjects().isEmpty() ? nullptr : qobject_cast<QQuickWindow *>(engine.rootObjects().first());
        if (window) {
            QEventLoop loop;
            f(window, loop);
            window->close();
        }
    }
    QGuiApplication::setQuitOnLastWindowClosed(quitOnClose);
}

} // namespace

bool UnlockGate::unlock(const QString &passphrase)
{
    if (!e3qt::unlock(passphrase))
        return false;
    Q_EMIT opened();
    return true;
}

bool UnlockGate::run(const QString &given)
{
    UnlockGate gate;
    if (gate.unlock(given))
        return true;
    withWindow(gate, [&gate](QQuickWindow *window, QEventLoop &loop) {
        QObject::connect(&gate, &UnlockGate::opened, &loop, &QEventLoop::quit);
        QObject::connect(window, &QWindow::visibleChanged, &loop, [&loop](bool visible) {
            if (!visible)
                loop.quit();
        });
        loop.exec();
    });
    return !e3qt::is_locked();
}

void UnlockGate::grab(const QString &file)
{
    UnlockGate gate;
    withWindow(gate, [&file](QQuickWindow *window, QEventLoop &loop) {
        QTimer::singleShot(1500, &loop, &QEventLoop::quit);
        loop.exec();
        window->grabWindow().save(file);
    });
}
