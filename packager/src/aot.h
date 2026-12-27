/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
#ifndef PENGUDROID_PACKAGER_AOT_H
#define PENGUDROID_PACKAGER_AOT_H

#include "packager.h"

namespace Packager {

struct AotPair {
    int apkIndex;
    QString stem;
};

bool isAppDex(const QString &name);
bool hasDex2oat(const Template &tpl);
QString aotIsa();
int maxAotJobs();
int defaultAotJobs();
bool compileDex(const Template &tpl, const QList<Apk::ZipReader *> &apks, const QString &scratch,
                int requestedJobs, QList<AotPair> *pairs, const ProgressCallback &progress, QString *error);

} // namespace Packager
#endif
