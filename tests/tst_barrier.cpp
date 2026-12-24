// SPDX-License-Identifier: MPL-2.0
// The second barrier of ADR 0009, without the first: an unsanitized page in
// an engine set up as the app's reaches nobody.
#include "NetworkBarrier.h"

#include <QQmlComponent>
#include <QQmlEngine>
#include <QQuickItem>
#include <QTcpServer>
#include <QTemporaryFile>
#include <QtTest>

class TestBarrier : public QObject
{
    Q_OBJECT

    // What `qml` did: whether anyone was asked, and how much was refused.
    static std::pair<bool, int> load(const QByteArray &qml, bool barrier, const QTcpServer &server)
    {
        const int before = BlockingNetworkAccessManager::blockedCount();
        NetworkBarrierFactory factory;
        QQmlEngine engine;
        if (barrier)
            engine.setNetworkAccessManagerFactory(&factory);
        QQmlComponent component(&engine);
        component.setData(QByteArray("import QtQuick\n") + qml, QUrl(QStringLiteral("qrc:/test.qml")));
        const std::unique_ptr<QObject> item(component.create());
        if (!item)
            qFatal("%s", qPrintable(component.errorString()));
        const bool asked = QTest::qWaitFor([&] { return server.hasPendingConnections(); }, 500);
        return {asked, BlockingNetworkAccessManager::blockedCount() - before};
    }

private Q_SLOTS:
    void nothingRemoteIsAsked_data()
    {
        QTest::addColumn<QString>("qml");
        QTest::newRow("image") << QStringLiteral("Image { source: \"%1/pixel.png\" }");
        QTest::newRow("rich text") << QStringLiteral(
            "Text { width: 99; textFormat: Text.RichText; text: '<p>Hi</p><img src=\"%1/pixel.png\">' }");
        QTest::newRow("editor") << QStringLiteral(
            "TextEdit { textFormat: TextEdit.RichText; text: '<img src=\"%1/pixel.png\">' }");
        QTest::newRow("script") << QStringLiteral("Item { Component.onCompleted: { const r = new XMLHttpRequest();"
                                                  " r.open('GET', '%1/x'); r.send() } }");
    }

    void nothingRemoteIsAsked()
    {
        QFETCH(QString, qml);
        QTcpServer server;
        QVERIFY(server.listen(QHostAddress::LocalHost));
        const QByteArray page = qml.arg(QStringLiteral("http://127.0.0.1:%1").arg(server.serverPort())).toUtf8();
        const auto [asked, refused] = load(page, true, server);
        QVERIFY(!asked);
        QVERIFY(refused > 0);
        // Without the barrier it is asked, so the test sees what it should.
        QVERIFY(load(page, false, server).first);
    }

    void ownFilesOnly()
    {
        BlockingNetworkAccessManager m;
        const auto error = [&](const QUrl &url) {
            const std::unique_ptr<QNetworkReply> reply(m.get(QNetworkRequest(url)));
            if (!QTest::qWaitFor([&] { return reply->isFinished(); }))
                qFatal("no answer");
            return reply->error();
        };
        QTemporaryFile file;
        QVERIFY(file.open());
        QCOMPARE(error(QUrl::fromLocalFile(file.fileName())), QNetworkReply::NoError);
        // Windows would fetch this from another machine.
        QCOMPARE(error(QUrl(QStringLiteral("file://elsewhere.example/share/pixel.png"))),
                 QNetworkReply::ContentAccessDenied);
        QCOMPARE(error(QUrl(QStringLiteral("ftp://elsewhere.example/pixel.png"))), QNetworkReply::ContentAccessDenied);
    }
};

QTEST_MAIN(TestBarrier)
#include "tst_barrier.moc"
