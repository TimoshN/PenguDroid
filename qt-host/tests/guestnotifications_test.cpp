#include "../src/guestnotifications.h"

#include <QCoreApplication>
#include <QDataStream>
#include <QDBusConnection>
#include <QEventLoop>
#include <QTimer>
#include <QVariantMap>

class NotificationSink : public QObject
{
    Q_OBJECT
    Q_CLASSINFO("D-Bus Interface", "org.freedesktop.Notifications")
public:
    int calls = 0;
    QString title;
    QString body;
    QVariantMap hints;

public slots:
    uint Notify(const QString &, uint, const QString &, const QString &summary,
                const QString &message, const QStringList &, const QVariantMap &options, int)
    {
        title = summary;
        body = message;
        hints = options;
        emit received();
        return ++calls;
    }

signals:
    void received();
};

static QByteArray post(const QString &title, const QString &body, quint8 visibility)
{
    QByteArray packet;
    QDataStream out(&packet, QIODevice::WriteOnly);
    out.setByteOrder(QDataStream::LittleEndian);
    out << qint32(42) << quint8(0) << qint32(1) << quint8(0);
    for (const auto &bytes : {title.toUtf8(), body.toUtf8()}) {
        out << quint32(bytes.size());
        out.writeRawData(bytes.constData(), bytes.size());
    }
    out << visibility << quint8(0);
    return packet;
}

#define CHECK(expr) do { if (!(expr)) qFatal("failed: %s", #expr); } while (false)

static void checkPreview(const QString &title, const QString &body, quint8 visibility,
                         const QString &preview)
{
    auto bus = QDBusConnection::sessionBus();
    const QString path = QStringLiteral("/org/freedesktop/Notifications");
    NotificationSink sink;
    CHECK(bus.registerObject(path, &sink, QDBusConnection::ExportAllSlots));
    GuestNotifications host(QStringLiteral("Example app"), QString());
    QEventLoop loop;
    QObject::connect(&sink, &NotificationSink::received, &loop, &QEventLoop::quit);
    host.receive(post(title, body, visibility));
    if (!sink.calls) {
        QTimer::singleShot(2000, &loop, &QEventLoop::quit);
        loop.exec();
    }
    CHECK(sink.calls == 1);
    bus.unregisterObject(path);

    CHECK(sink.title == (visibility == 2 || title.isEmpty() ? QStringLiteral("New notification") : title));
    CHECK(sink.body == (visibility == 2 ? QString() : body));
    CHECK(sink.hints.value(QStringLiteral("x-nemo-preview-summary")).toString() == preview);
    if (visibility == 0) {
        CHECK(sink.hints.value(QStringLiteral("x-nemo-visibility")).toString() == QStringLiteral("private"));
        CHECK(!sink.hints.contains(QStringLiteral("urgency")));
        CHECK(sink.hints.value(QStringLiteral("x-nemo-display-on")) == QVariant(false));
        CHECK(sink.hints.contains(QStringLiteral("x-nemo-preview-body")));
        CHECK(sink.hints.value(QStringLiteral("x-nemo-preview-body")).toString().isEmpty());
    } else if (visibility == 1) {
        CHECK(sink.hints.value(QStringLiteral("x-nemo-visibility")).toString() == QStringLiteral("public"));
        CHECK(sink.hints.value(QStringLiteral("x-nemo-preview-body")).toString() == body);
    } else {
        CHECK(!sink.hints.contains(QStringLiteral("x-nemo-preview-summary")));
        CHECK(!sink.hints.contains(QStringLiteral("x-nemo-preview-body")));
    }
}

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    CHECK(QDBusConnection::sessionBus().registerService(QStringLiteral("org.freedesktop.Notifications")));
    checkPreview(QStringLiteral("Аня"), QStringLiteral("Привет!\nКак дела?"), 0,
                 QStringLiteral("Аня: Привет! Как дела?"));
    checkPreview(QString(), QStringLiteral("Text"), 0, QStringLiteral("Text"));
    checkPreview(QStringLiteral("Sender"), QString(), 0, QStringLiteral("Sender"));
    checkPreview(QString(), QString(), 0, QStringLiteral("New notification"));
    checkPreview(QStringLiteral("Sender"), QStringLiteral("Text"), 1, QStringLiteral("Sender"));
    checkPreview(QStringLiteral("Hidden sender"), QStringLiteral("Hidden text"), 2, QString());
    qInfo("Guest notification preview and privacy cases passed");
}
#include "guestnotifications_test.moc"
