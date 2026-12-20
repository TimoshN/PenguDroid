/*
 * What the packager needs to know about an APK: identity from the binary
 * manifest, the launcher activity, requested permissions and native ABIs.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#ifndef PENGUDROID_PACKAGER_APKINFO_H
#define PENGUDROID_PACKAGER_APKINFO_H

#include "resources.h"

#include <QList>
#include <QString>
#include <QStringList>
#include <QtGlobal>

namespace Apk {

struct ActivityInfo {
    QString name;               //!< fully-qualified class
    QString label;
    quint32 labelRef = 0;
    quint32 icon = 0;
    qint32 screenOrientation = -1;
    bool enabled = true;
    bool launcher = false;
    bool alias = false;
};

struct Manifest {
    QString package;
    QString splitName;          //!< empty for the base APK
    QString versionName;
    quint64 versionCode = 0;
    quint32 minSdk = 0;
    quint32 targetSdk = 0;
    QString compileSdkVersion;
    QString appLabel;
    quint32 appLabelRef = 0;
    quint32 appIcon = 0;
    quint32 appRoundIcon = 0;
    QString applicationClass;
    QList<ActivityInfo> activities;
    QStringList permissions;
    QStringList openUriTargets; //!< exported, literal, package-specific browser return routes

    bool parse(const QByteArray &axml, QString *error);
    /** The activity (or alias) that handles MAIN/LAUNCHER, if any. */
    const ActivityInfo *launcherActivity() const;
    /** Label with references resolved through `table`; falls back to the package tail. */
    QString resolvedLabel(const ResourceTable *table) const;
};

/** Android permission names mapped to the Aurora permissions they imply. */
QStringList suggestedPermissions(const QStringList &androidPermissions);

} // namespace Apk

#endif // PENGUDROID_PACKAGER_APKINFO_H
