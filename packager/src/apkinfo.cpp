/*
 * Manifest reader. See apkinfo.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "apkinfo.h"
#include "axml.h"

#include <QRegularExpression>
#include <QSet>

namespace Apk {

namespace {

QString resolveName(const QString &package, const QString &name)
{
    if (name.startsWith(QLatin1Char('.')))
        return package + name;
    if (!name.contains(QLatin1Char('.')))
        return package + QLatin1Char('.') + name;
    return name;
}

bool isLauncher(const XmlNode &activity)
{
    bool main = false;
    bool launcher = false;
    for (const XmlNode *filter : activity.childrenNamed(QStringLiteral("intent-filter"))) {
        bool filterMain = false;
        bool filterLauncher = false;
        for (const XmlNode *action : filter->childrenNamed(QStringLiteral("action")))
            if (action->attrString(QStringLiteral("name")) == QLatin1String("android.intent.action.MAIN"))
                filterMain = true;
        for (const XmlNode *category : filter->childrenNamed(QStringLiteral("category")))
            if (category->attrString(QStringLiteral("name")) == QLatin1String("android.intent.category.LAUNCHER"))
                filterLauncher = true;
        main = main || filterMain;
        launcher = launcher || filterLauncher;
    }
    return main && launcher;
}

// Never turn arbitrary Android VIEW filters into system browser handlers.
// Keep only literal, package-specific destinations. No host wildcards,
// path prefixes, resource references, ports or combined alternatives.
QString callbackTarget(const XmlNode &filter, const QString &package)
{
    const auto has = [&filter](const QString &tag, const QString &name) {
        for (const XmlNode *child : filter.childrenNamed(tag))
            if (child->attrString(QStringLiteral("name")) == name)
                return true;
        return false;
    };
    if (!has(QStringLiteral("action"), QStringLiteral("android.intent.action.VIEW"))
            || !has(QStringLiteral("category"), QStringLiteral("android.intent.category.DEFAULT"))
            || !has(QStringLiteral("category"), QStringLiteral("android.intent.category.BROWSABLE"))
            || filter.child(QStringLiteral("uri-relative-filter-group")))
        return {};
    QString scheme, host, path;
    for (const XmlNode *data : filter.childrenNamed(QStringLiteral("data"))) {
        for (const auto &attr : data->attributes) {
            QString *part = attr.first == QLatin1String("scheme") ? &scheme
                          : attr.first == QLatin1String("host") ? &host
                          : attr.first == QLatin1String("path") ? &path : nullptr;
            if (!part || !part->isEmpty() || !attr.second.isString() || attr.second.string.isEmpty())
                return {};
            *part = attr.second.string;
        }
    }
    static const QRegularExpression name(QStringLiteral("^[a-z][a-z0-9-]*(?:[.][a-z0-9-]+)*\\z"));
    static const QRegularExpression literalPath(QStringLiteral("^(/[a-zA-Z0-9._~-]+)+\\z"));
    if (!name.match(scheme).hasMatch() || !name.match(host).hasMatch()
            || (!path.isEmpty() && !literalPath.match(path).hasMatch()))
        return {};
    if (scheme == QLatin1String("https")) {
        const auto *verify = filter.attr(QStringLiteral("autoVerify"));
        const QStringList segments = path.split(QLatin1Char('/'));
        if (!verify || !verify->boolean || !segments.contains(package)
                || segments.contains(QStringLiteral(".")) || segments.contains(QStringLiteral("..")))
            return {};
    } else if (scheme != package && !scheme.startsWith(package + QLatin1Char('.'))) {
        return {};
    }
    return scheme + QStringLiteral("://") + host + path;
}

void readActivity(const XmlNode &node, const QString &package, bool alias, ActivityInfo *out)
{
    out->alias = alias;
    out->name = resolveName(package, node.attrString(QStringLiteral("name")));
    if (const AttrValue *label = node.attr(QStringLiteral("label"))) {
        if (label->isString())
            out->label = label->string;
        else if (label->isReference())
            out->labelRef = label->reference;
    }
    if (const AttrValue *icon = node.attr(QStringLiteral("icon")))
        if (icon->isReference())
            out->icon = icon->reference;
    if (const AttrValue *orientation = node.attr(QStringLiteral("screenOrientation")))
        out->screenOrientation = orientation->integer;
    if (const AttrValue *enabled = node.attr(QStringLiteral("enabled"))) {
        if (enabled->kind == AttrValue::Bool)
            out->enabled = enabled->boolean;
        else if (enabled->isString())
            out->enabled = enabled->string.compare(QLatin1String("true"), Qt::CaseInsensitive) == 0;
    }
    out->launcher = isLauncher(node);
}

} // namespace

bool Manifest::parse(const QByteArray &axml, QString *error)
{
    XmlNode root;
    if (!BinaryXml::parse(axml, &root, error))
        return false;
    if (root.name != QLatin1String("manifest")) {
        *error = QStringLiteral("AndroidManifest.xml has no <manifest> root");
        return false;
    }
    package = root.attrString(QStringLiteral("package"));
    splitName = root.attrString(QStringLiteral("split"));
    if (package.isEmpty()) {
        *error = QStringLiteral("AndroidManifest.xml declares no package name");
        return false;
    }
    versionName = root.attrString(QStringLiteral("versionName"));
    quint64 code = 0;
    if (const AttrValue *v = root.attr(QStringLiteral("versionCode")))
        code = quint64(quint32(v->integer));
    if (const AttrValue *major = root.attr(QStringLiteral("versionCodeMajor")))
        code |= quint64(quint32(major->integer)) << 32;
    versionCode = code;
    compileSdkVersion = root.attrString(QStringLiteral("compileSdkVersion"));

    for (const XmlNode *sdk : root.childrenNamed(QStringLiteral("uses-sdk"))) {
        if (const AttrValue *min = sdk->attr(QStringLiteral("minSdkVersion")))
            minSdk = min->isString() ? min->string.toUInt() : quint32(min->integer);
        if (const AttrValue *target = sdk->attr(QStringLiteral("targetSdkVersion")))
            targetSdk = target->isString() ? target->string.toUInt() : quint32(target->integer);
    }
    for (const XmlNode *permission : root.childrenNamed(QStringLiteral("uses-permission")))
        permissions.append(permission->attrString(QStringLiteral("name")));
    for (const XmlNode *permission : root.childrenNamed(QStringLiteral("uses-permission-sdk-23")))
        permissions.append(permission->attrString(QStringLiteral("name")));

    const XmlNode *application = root.child(QStringLiteral("application"));
    if (!application) {
        if (!splitName.isEmpty())
            return true;
        *error = QStringLiteral("AndroidManifest.xml has no <application>");
        return false;
    }
    applicationClass = resolveName(package, application->attrString(QStringLiteral("name")));
    if (const AttrValue *label = application->attr(QStringLiteral("label"))) {
        if (label->isString())
            appLabel = label->string;
        else if (label->isReference())
            appLabelRef = label->reference;
    }
    if (const AttrValue *icon = application->attr(QStringLiteral("icon")))
        if (icon->isReference())
            appIcon = icon->reference;
    if (const AttrValue *icon = application->attr(QStringLiteral("roundIcon")))
        if (icon->isReference())
            appRoundIcon = icon->reference;
    // The first <activity> named by an <activity-alias> is the launcher when the
    // alias targets it; aliases carry their own label/icon.
    for (const XmlNode *node : application->childrenNamed(QStringLiteral("activity"))) {
        ActivityInfo info;
        readActivity(*node, package, false, &info);
        activities.append(info);
        const auto *exported = node->attr(QStringLiteral("exported"));
        if (!info.enabled || !exported || !exported->boolean || !package.contains(QLatin1Char('.'))
                || node->hasAttr(QStringLiteral("permission"))
                || application->hasAttr(QStringLiteral("permission")))
            continue;
        for (const XmlNode *filter : node->childrenNamed(QStringLiteral("intent-filter"))) {
            const QString target = callbackTarget(*filter, package);
            if (!target.isEmpty() && !openUriTargets.contains(target))
                openUriTargets.append(target);
        }
    }
    for (const XmlNode *node : application->childrenNamed(QStringLiteral("activity-alias"))) {
        ActivityInfo info;
        readActivity(*node, package, true, &info);
        info.name = resolveName(package, node->attrString(QStringLiteral("targetActivity")));
        activities.append(info);
    }
    return true;
}

const ActivityInfo *Manifest::launcherActivity() const
{
    for (const ActivityInfo &info : activities)
        if (info.launcher && info.enabled)
            return &info;
    for (const ActivityInfo &info : activities)
        if (info.launcher)
            return &info;
    return nullptr;
}

QString Manifest::resolvedLabel(const ResourceTable *table) const
{
    QString label;
    if (!appLabel.isEmpty())
        label = appLabel;
    else if (table && appLabelRef)
        label = table->resolveString(appLabelRef);
    if (label.isEmpty()) {
        if (const ActivityInfo *launcher = launcherActivity()) {
            if (!launcher->label.isEmpty())
                label = launcher->label;
            else if (table && launcher->labelRef)
                label = table->resolveString(launcher->labelRef);
        }
    }
    if (label.isEmpty())
        label = package.section(QLatin1Char('.'), -1);
    return label.trimmed();
}

QStringList suggestedPermissions(const QStringList &androidPermissions)
{
    QSet<QString> out;
    for (const QString &permission : androidPermissions) {
        const QString name = permission.toLower();
        auto has = [&](const char *needle) { return name.contains(QString::fromLatin1(needle)); };
        if (has("internet") || has("network") || has("wifi") || has("connectivity"))
            out.insert(QStringLiteral("Internet"));
        if (has("audio_settings") || has("media") || has("audio"))
            out.insert(QStringLiteral("Audio"));
        if (name == QLatin1String("android.permission.record_audio"))
            out.insert(QStringLiteral("Microphone"));
        if (name == QLatin1String("android.permission.manage_own_calls"))
            out.insert(QStringLiteral("Call"));
        if (name == QLatin1String("android.permission.camera"))
            out.insert(QStringLiteral("Camera"));
        if (name == QLatin1String("android.permission.nfc"))
            out.insert(QStringLiteral("NFC"));
        if (has("location"))
            out.insert(QStringLiteral("Location"));
        if (has("contacts"))
            out.insert(QStringLiteral("Contacts"));
        if (has("external_storage") || has("manage_all_files") || has("media_images") || has("media_video"))
            out.insert(QStringLiteral("Downloads"));
        if (has("media_images") || has("read_images") || has("pictures"))
            out.insert(QStringLiteral("Pictures"));
        if (has("media_video") || has("read_video") || has("movies"))
            out.insert(QStringLiteral("Videos"));
        if (has("read_media_audio") || has("music"))
            out.insert(QStringLiteral("Music"));
    }
    QStringList list = out.values();
    list.sort();
    return list;
}

} // namespace Apk
