// SPDX-License-Identifier: Apache-2.0
#include "hostopenuri.h"

#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QUrl>
#ifdef PENGUDROID_RUNTIME_MANAGER
#include <RuntimeManager/RuntimeDispatcher>
#endif

HostOpenUri::HostOpenUri(const QString &dataDir, QWindow *window) : m_window(window)
{
#ifdef PENGUDROID_RUNTIME_MANAGER
    QFile file(dataDir + QStringLiteral("/pengudroid-app.json"));
    if (!window || !file.open(QIODevice::ReadOnly))
        return;
    const auto metadata = QJsonDocument::fromJson(file.readAll()).object();
    const auto targets = metadata.value(QStringLiteral("openUriTargets")).toArray();
    for (const auto &target : targets) {
        if (!target.toString().isEmpty())
            m_targets.append(target.toString());
    }
    if (m_targets.isEmpty())
        return;
    using RuntimeManager::RuntimeDispatcher;
    auto *dispatcher = RuntimeDispatcher::instance();
    dispatcher->registerIntent(QStringLiteral("OpenURI"),
        [this](const QJsonObject &params, const RuntimeDispatcher::HandlerCb &reply) {
            receive(params.value(QStringLiteral("uri")).toString());
            reply(QJsonObject());
        });
    dispatcher->registerIntent(QStringLiteral("Start"),
        [this](const QJsonObject &, const RuntimeDispatcher::HandlerCb &reply) {
            activate();
            reply(QJsonObject());
        });
    if (dispatcher->startService()) {
        dispatcher->unregisterIntent(QStringLiteral("OpenURI"));
        dispatcher->unregisterIntent(QStringLiteral("Start"));
        qWarning("OpenURI: RuntimeManager registration failed");
        return;
    }
    m_registered = true;
    qInfo("OpenURI: registered %d literal targets", m_targets.size());
#else
    Q_UNUSED(dataDir);
#endif
}

HostOpenUri::~HostOpenUri()
{
#ifdef PENGUDROID_RUNTIME_MANAGER
    if (m_registered) {
        auto *dispatcher = RuntimeManager::RuntimeDispatcher::instance();
        dispatcher->unregisterIntent(QStringLiteral("OpenURI"));
        dispatcher->unregisterIntent(QStringLiteral("Start"));
    }
#endif
}

void HostOpenUri::activate()
{
    if (m_window) {
        m_window->raise();
        m_window->requestActivate();
    }
}

void HostOpenUri::attach(QProcess *guest)
{
    if (!m_registered)
        return;
    auto env = guest->processEnvironment();
    if (env.isEmpty())
        env = QProcessEnvironment::systemEnvironment();
    env.insert(QStringLiteral("PENGUDROID_OPEN_URI_STDIN"), QStringLiteral("1"));
    guest->setProcessEnvironment(env);
    m_guest = guest;
    connect(guest, &QProcess::started, this, &HostOpenUri::flush);
}

void HostOpenUri::receive(const QString &uri)
{
    // Compare the exact encoded destination. Don't normalize paths, decode
    // percent escapes, or rewrite the query/fragment passed to Android.
    const QByteArray bytes = uri.toUtf8();
    if (bytes.isEmpty() || bytes.size() > 8192)
        return;
    for (const unsigned char c : bytes) {
        if (c <= 32 || c >= 127 || c == '\\')
            return;
    }
    const QString target = uri.section(QLatin1Char('?'), 0, 0).section(QLatin1Char('#'), 0, 0);
    if (!m_targets.contains(target) || !QUrl::fromEncoded(bytes, QUrl::StrictMode).isValid()) {
        qWarning("OpenURI: rejected unmatched or invalid destination");
        return;
    }
    if (m_pending.size() + (m_guest ? m_guest->bytesToWrite() : 0) > 32768)
        return;
    m_pending.append(bytes).append('\n');
    flush();
    activate();
}

void HostOpenUri::flush()
{
    if (m_pending.isEmpty() || !m_guest || m_guest->state() != QProcess::Running)
        return;
    if (m_guest->write(m_pending) != m_pending.size())
        qWarning("OpenURI: guest pipe write failed");
    else
        qInfo("OpenURI: forwarded to guest");
    m_pending.clear();
}
