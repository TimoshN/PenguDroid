// SPDX-License-Identifier: Apache-2.0
#include "packageopen.h"

#include <QCoreApplication>
#include <QFileInfo>
#include <QFileOpenEvent>
#include <QJsonObject>
#include <QUrl>
#include <QWindow>
#include <RuntimeManager/RuntimeDispatcher>

using RuntimeManager::RuntimeDispatcher;

PackageOpen::PackageOpen(QWindow *window) : m_window(window)
{
    QCoreApplication::instance()->installEventFilter(this);
    auto *dispatcher = RuntimeDispatcher::instance();
    dispatcher->registerIntent(QStringLiteral("OpenURI"),
        [this](const QJsonObject &params, const RuntimeDispatcher::HandlerCb &reply) {
            request(params.value(QStringLiteral("uri")).toString());
            reply(QJsonObject());
        });
    dispatcher->registerIntent(QStringLiteral("Start"),
        [this](const QJsonObject &, const RuntimeDispatcher::HandlerCb &reply) {
            activate();
            reply(QJsonObject());
        });
    const auto error = dispatcher->startService();
    if (error)
        qWarning("Packager OpenURI registration failed: %s", qPrintable(error.message()));
}

PackageOpen::~PackageOpen()
{
    auto *dispatcher = RuntimeDispatcher::instance();
    dispatcher->unregisterIntent(QStringLiteral("OpenURI"));
    dispatcher->unregisterIntent(QStringLiteral("Start"));
}

void PackageOpen::activate()
{
    m_window->raise();
    m_window->requestActivate();
}

bool PackageOpen::eventFilter(QObject *watched, QEvent *event)
{
    if (event->type() != QEvent::FileOpen)
        return QObject::eventFilter(watched, event);
    const auto *open = static_cast<QFileOpenEvent *>(event);
    request(open->url().toString(QUrl::FullyEncoded));
    return true;
}

void PackageOpen::request(const QString &source)
{
    m_source = source;
    if (!m_pending) {
        m_pending = true;
        emit pendingChanged();
    }
    activate();
}

QString PackageOpen::takePath()
{
    if (!m_pending)
        return {};
    m_pending = false;
    const QString path = localPath(m_source);
    m_source.clear();
    emit pendingChanged();
    return path;
}

QString PackageOpen::localPath(const QString &source)
{
    // RuntimeManager may send either a file URI or a plain absolute path.
    // A literal '%' in the latter must not be decoded a second time.
    QString path = source;
    if (source.startsWith(QLatin1String("file:"), Qt::CaseInsensitive)) {
        const QUrl url(QString(source).replace(QLatin1Char(' '), QStringLiteral("%20")), QUrl::StrictMode);
        if (!url.isValid() || !url.isLocalFile() || url.hasQuery() || url.hasFragment()
                || (!url.authority().isEmpty() && url.authority() != QLatin1String("localhost")))
            return {};
        path = url.path(QUrl::FullyDecoded);
    }
    // XAPK has no shared-mime-info glob on Aurora 5.2 and is reported as ZIP.
    // Do not feed arbitrary ZIPs, remote URLs, directories or pipes to the worker.
    if (!path.startsWith(QLatin1Char('/')) || path.startsWith(QLatin1String("//"))
            || path.contains(QChar::Null)
            || !(path.endsWith(QLatin1String(".apk"), Qt::CaseInsensitive)
                 || path.endsWith(QLatin1String(".xapk"), Qt::CaseInsensitive)))
        return {};
    const QFileInfo file(path);
    return file.isFile() && file.isReadable() ? path : QString();
}
