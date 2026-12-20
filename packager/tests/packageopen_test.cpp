// SPDX-License-Identifier: Apache-2.0
#include "../src/packageopen.h"

#include <QCoreApplication>
#include <QDir>
#include <QFile>
#include <QTemporaryDir>
#include <QUrl>

int main(int argc, char **argv)
{
    QCoreApplication app(argc, argv);
    QTemporaryDir root;
    if (!root.isValid())
        return 1;
    for (const QString &name : {QStringLiteral("Тест + 100% #1.Apk"), QStringLiteral("split%20name.xAPK")}) {
        const QString path = root.path() + QLatin1Char('/') + name;
        QFile file(path);
        if (!file.open(QIODevice::WriteOnly))
            return 2;
        file.close();
        const QString uri = QUrl::fromLocalFile(path).toString(QUrl::FullyEncoded);
        if (PackageOpen::localPath(path) != path || PackageOpen::localPath(uri) != path
                || PackageOpen::localPath(uri + "?extra") != QString()
                || PackageOpen::localPath(uri + "#fragment") != QString()
                || !PackageOpen::localPath("file://remote" + path).isEmpty()
                || !PackageOpen::localPath("https://remote" + path).isEmpty())
            return 3;
    }
    const QString zip = root.path() + "/normal.zip";
    const QString dir = root.path() + "/folder.apk";
    QFile file(zip);
    if (!file.open(QIODevice::WriteOnly) || !QDir().mkdir(dir))
        return 4;
    if (!PackageOpen::localPath(zip).isEmpty() || !PackageOpen::localPath(dir).isEmpty()
            || !PackageOpen::localPath(root.path() + "/missing.apk").isEmpty()
            || !PackageOpen::localPath("relative.xapk").isEmpty())
        return 5;
    return 0;
}
