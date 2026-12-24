// SPDX-License-Identifier: MPL-2.0
#include "NetworkBarrier.h"
#include "controllers/Device.h"
#include "controllers/Languages.h"

#include "e3qt/src/qobjects.cxxqt.h"
#include "e3qt/src/start.cxxqt.h"

#include <QCommandLineParser>
#include <QGuiApplication>
#ifndef Q_OS_LINUX // which Android defines too
#include <QApplication> // the system tray, for notifications
#endif
#include <QIcon>
#ifdef Q_OS_ANDROID
#include <QJniEnvironment>
#include <QJniObject>
#include <QStandardPaths>
#endif
#include <QQmlApplicationEngine>

#include "InlineImages.h"
#include "QrImageProvider.h"
#include "UnlockGate.h"
#include <QWindow>
#include <QQuickStyle>
#include <QQuickWindow>
#include <QTimer>

#include <algorithm>
#include <cstdio>
#include <iterator>
#include <utility>

namespace {

// What --page shows that is no page of Main.qml, and the function of it that
// does.
constexpr std::pair<const char *, const char *> kPages[] = {
    {"formatting", "composeFormatted"},        // compose, with the toolbar
    {"signature", "editSignature"},            // the default one, in its editor
    {"devices", "showDevices"},                // settings, at Devices
    {"pair", "showPairing"},                   // settings, pairing a device
    {"join", "showJoin"},                      // first run, copying an account
    {"scan", "showScan"},                      // the same, reading the code with the camera
    {"verify", "showVerify"},                  // contacts, verifying someone in person
    {"contact", "showContact"},                // contacts, the first one opened
    {"setup-oauth", "showSetupOAuth"},         // first run, a Gmail address
    {"restore", "showRestore"},                // first run, restoring a backup
    {"backups", "showBackups"},                // settings, at Backups
    {"menu", "openMenu"},                      // the narrow layout's drawer
    {"source", "showSource"},                  // of the message --open selected
    {"calendar-event", "showCalendarEvent"},   // the calendar, its first event opened
    {"calendar-new", "showCalendarNew"},       // the calendar, a new event
    {"calendar-week", "showCalendarWeek"},     // the calendar, a week of hours
    {"calendar-day", "showCalendarDay"},       // the calendar, one day
};

void show(QObject *root, const QString &page, qint64 selected)
{
    const auto *known = std::find_if(std::begin(kPages), std::end(kPages),
                                     [&page](const auto &p) { return page == QLatin1String(p.first); });
    if (known != std::end(kPages))
        QMetaObject::invokeMethod(root, known->second);
    else if (page == QLatin1String("compose"))
        QMetaObject::invokeMethod(root, "compose", Q_ARG(QVariant, QStringLiteral("new")), Q_ARG(QVariant, 0));
    else if (page == QLatin1String("reply")) // to the message --open selected
        QMetaObject::invokeMethod(root, "compose", Q_ARG(QVariant, page), Q_ARG(QVariant, selected));
    else
        root->setProperty("page", page);
}

} // namespace

int main(int argc, char *argv[])
{
#ifdef Q_OS_LINUX
    QGuiApplication app(argc, argv);
#else
    QApplication app(argc, argv);
#endif
    QGuiApplication::setApplicationName(QStringLiteral("e3mail"));
    QGuiApplication::setApplicationDisplayName(QStringLiteral("e3mail"));
    QGuiApplication::setOrganizationName(QStringLiteral("e3mail"));
    QGuiApplication::setApplicationVersion(QStringLiteral(E3MAIL_VERSION));
    QGuiApplication::setDesktopFileName(QStringLiteral("e3mail"));
    QGuiApplication::setWindowIcon(QIcon(QStringLiteral(":/qt/qml/E3mail/qml/icons/e3mail.svg")));

    QCommandLineParser p;
    p.setApplicationDescription(QStringLiteral("An end-to-end encrypted email client."));
    p.addHelpOption();
    p.addVersionOption();
    const QCommandLineOption dataDir(QStringLiteral("data-dir"), QStringLiteral("Use this data directory."),
                                     QStringLiteral("dir"));
    const QCommandLineOption smoke(QStringLiteral("smoke-test"), QStringLiteral("Load the UI and exit."));
    const QCommandLineOption grab(QStringLiteral("grab"), QStringLiteral("Save a screenshot of the window and exit."),
                                  QStringLiteral("png"));
    const QCommandLineOption offline(QStringLiteral("offline"), QStringLiteral("Do not connect to mail servers."));
    const QCommandLineOption page(QStringLiteral("page"), QStringLiteral("Start on this page (for screenshots)."),
                                  QStringLiteral("mail|compose|reply|contacts|settings|menu"));
    const QCommandLineOption open(QStringLiteral("open"), QStringLiteral("Open the newest message in a tag (for screenshots)."),
                                  QStringLiteral("tag"));
    const QCommandLineOption lang(QStringLiteral("lang"),
                                  QStringLiteral("Show the interface in this language, without saving it."),
                                  QStringLiteral("code"));
    const QCommandLineOption size(QStringLiteral("size"), QStringLiteral("Open the window at this size (for screenshots)."),
                                  QStringLiteral("WxH"));
    p.addOptions({dataDir, smoke, grab, offline, page, open, lang, size});
    p.process(app);
    e3qt::log_to_qt();
#ifdef Q_OS_ANDROID
    // The application's own context, which outlives any activity.
    const QJniObject context = QJniObject(QNativeInterface::QAndroidApplication::context())
                                   .callMethod<QJniObject>("getApplicationContext", "()Landroid/content/Context;");
    e3qt::android_context(std::uintptr_t(QJniEnvironment::javaVM()),
                          std::uintptr_t(QJniEnvironment()->NewGlobalRef(context.object())));
    const QString dir = e3qt::data_directory(QStandardPaths::writableLocation(QStandardPaths::AppDataLocation));
#else
    const QString dir = e3qt::data_directory(p.value(dataDir));
#endif
    if (dir.isEmpty()) {
        std::fputs("e3mail: no data directory\n", stderr);
        return 1;
    }
    Device device(dir);
    Languages::install(p.isSet(lang) ? p.value(lang) : device.language());

    QQuickStyle::setStyle(QStringLiteral("Basic"));

    if (p.value(page) == QLatin1String("unlock")) {
        UnlockGate::grab(p.value(grab));
        return 0;
    }
    const bool alone = p.isSet(offline) || p.isSet(smoke) || p.isSet(grab);
    if (const QString why = e3qt::open(dir, alone); !why.isEmpty()) {
        std::fprintf(stderr, "e3mail: %s\n", qPrintable(why));
        return 1;
    }
    const auto closing = qScopeGuard([] { e3qt::close(); });
    // A passphrase guards the accounts (ADR 0023). E3MAIL_PASSPHRASE answers
    // for scripts and tests.
    if (e3qt::is_locked() && !UnlockGate::run(qEnvironmentVariable("E3MAIL_PASSPHRASE")))
        return 0;
    e3qt::start_all();

    QQmlApplicationEngine engine;
    NetworkBarrierFactory barrier;
    engine.setNetworkAccessManagerFactory(&barrier);
    auto *mailApp = engine.singletonInstance<MailApp *>("E3mail.Engine", "MailApp");
    if (!mailApp)
        return 1;
    device.announceFor(mailApp);
    QObject::connect(&device, &Device::languageChanged, &engine, [&engine, mailApp] {
        engine.retranslate();
        mailApp->refresh(); // it writes dates in the language of the interface
    });
    QObject::connect(
        &engine, &QQmlApplicationEngine::objectCreationFailed, &app, [] { QCoreApplication::exit(1); },
        Qt::QueuedConnection);
    engine.addImageProvider(QStringLiteral("cid"), new InlineImages); // the engine owns it
    engine.addImageProvider(QStringLiteral("qr"), new QrImageProvider);
    engine.loadFromModule("E3mail", "Main");
    if (engine.rootObjects().isEmpty())
        return 1;

    QObject *root = engine.rootObjects().first();
    if (p.isSet(size)) {
        root->setProperty("width", p.value(size).section(u'x', 0, 0).toInt());
        root->setProperty("height", p.value(size).section(u'x', 1, 1).toInt());
    }
#ifdef Q_OS_ANDROID
    // Android drops the IDLE connections of an app in the background; catch up
    // when it comes back. There is no background service (ADR 0016).
    QObject::connect(&app, &QGuiApplication::applicationStateChanged, mailApp, [mailApp](Qt::ApplicationState s) {
        if (s == Qt::ApplicationActive)
            mailApp->syncNow();
    });
#endif
    // A clicked notification brings the window to the front.
    if (auto *w = qobject_cast<QWindow *>(root)) {
        QObject::connect(&device, &Device::raiseRequested, w, [w] {
            w->show();
            w->raise();
            w->requestActivate();
        });
    }
    if (p.isSet(open)) {
        // "inbox" or "inbox:2" (the third newest)
        mailApp->selectTag(p.value(open).section(u':', 0, 0));
        if (const qint64 id = mailApp->messageList()->idAt(p.value(open).section(u':', 1, 1).toInt()))
            mailApp->selectMessage(id);
    }
    if (p.isSet(page))
        show(root, p.value(page), mailApp->getSelectedMessageId());
    // In the narrow layout, the opened message covers the list.
    if (p.isSet(open) && (!p.isSet(page) || p.value(page) == QLatin1String("source")))
        root->setProperty("reading", true);

    if (p.isSet(smoke) || p.isSet(grab)) {
        auto *window = qobject_cast<QQuickWindow *>(engine.rootObjects().first());
        const QString out = p.value(grab);
        QTimer::singleShot(1500, &app, [window, out] {
            int code = 0;
            if (!out.isEmpty() && window)
                code = window->grabWindow().save(out) ? 0 : 2;
            QCoreApplication::exit(code);
        });
    }
    device.resume();
    return app.exec();
}
