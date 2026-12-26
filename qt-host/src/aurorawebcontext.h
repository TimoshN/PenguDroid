// SPDX-License-Identifier: Apache-2.0
#pragma once

#include <QDir>
#include <QFile>
#include <cerrno>
#include <sys/stat.h>
#include <unistd.h>

// Call before WebEngineContext::StartProcess, including in CEF subprocesses.
// Aurora 5.1 can load CSP on the first ordinary HTTPS connection. Without
// an explicit state directory it attempts to create ~/Public/.config and
// aborts in a normal sandbox. Keep the system TLS provider and trust store.
inline bool prepareWebViewStorage(const QString &organization, const QString &application)
{
    if (!qgetenv("CPRO_VAR_PATH").isEmpty())
        return true;
    QString base = QString::fromLocal8Bit(qgetenv("XDG_DATA_HOME"));
    if (!QDir::isAbsolutePath(base))
        base = QDir::homePath() + "/.local/share/" + organization + '/' + application;
    if (!QDir().mkpath(base))
        return false;
    const auto path = QFile::encodeName(QDir(base).filePath("csp-var"));
    if (::mkdir(path.constData(), 0700) != 0 && errno != EEXIST)
        return false;
    struct stat st{};
    if (::lstat(path.constData(), &st) != 0 || !S_ISDIR(st.st_mode) || st.st_uid != ::geteuid())
        return false;
    return qputenv("CPRO_VAR_PATH", path);
}
