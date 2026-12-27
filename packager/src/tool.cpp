/*
 * `--tool` command line. See tool.h.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
#include "tool.h"
#include "apkinfo.h"
#include "axml.h"
#include "packager.h"
#include "resources.h"
#include "rpmwriter.h"
#include "zipreader.h"

#include <QCommandLineParser>
#include <QCoreApplication>
#include <QDir>
#include <QFile>
#include <QFileInfo>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QStandardPaths>

#include <stdio.h>

namespace Tool {

void emitJson(const QJsonObject &object)
{
    QFile out;
    out.open(stdout, QIODevice::WriteOnly);
    out.write(QJsonDocument(object).toJson(QJsonDocument::Compact));
    out.write("\n", 1);
    out.flush();
}

namespace {

void emitError(const QString &message)
{
    QJsonObject out;
    out.insert(QStringLiteral("event"), QStringLiteral("error"));
    out.insert(QStringLiteral("message"), message);
    emitJson(out);
}

QJsonObject parseObject(const QString &json, bool *ok)
{
    QJsonParseError error;
    const QJsonDocument doc = QJsonDocument::fromJson(json.toUtf8(), &error);
    *ok = error.error == QJsonParseError::NoError && doc.isObject();
    return *ok ? doc.object() : QJsonObject();
}

int info(const QString &root)
{
    using namespace Packager;
    QJsonObject out;
    out.insert(QStringLiteral("event"), QStringLiteral("info"));
    out.insert(QStringLiteral("template"), Template::discover(root.isEmpty() ? defaultTemplateRoot() : root).toJson());
    out.insert(QStringLiteral("defaultOutputDir"), defaultOutputDir());
    out.insert(QStringLiteral("defaultWorkDir"), defaultWorkDir());
    out.insert(QStringLiteral("documents"), QStandardPaths::writableLocation(QStandardPaths::DocumentsLocation));
    out.insert(QStringLiteral("downloads"), QStandardPaths::writableLocation(QStandardPaths::DownloadLocation));
    out.insert(QStringLiteral("imageFormats"), QJsonArray::fromStringList(imageReaderFormats()));
    emitJson(out);
    return 0;
}

int analyze(const QCommandLineParser &parser)
{
    using namespace Packager;
    AnalyzeResult result;
    QString error;
    const bool ok = Packager::analyze(
        parser.value(QStringLiteral("apk")), parser.value(QStringLiteral("work")), &result,
        [](const QString &message) {
            QJsonObject out;
            out.insert(QStringLiteral("event"), QStringLiteral("log"));
            out.insert(QStringLiteral("message"), message);
            emitJson(out);
        },
        &error);
    if (!ok) {
        emitError(error);
        return 1;
    }
    QJsonObject out = result.toJson();
    out.insert(QStringLiteral("event"), QStringLiteral("analysis"));
    emitJson(out);
    return 0;
}

int build(const QCommandLineParser &parser)
{
    using namespace Packager;
    BuildConfig config;
    if (parser.isSet(QStringLiteral("config"))) {
        bool ok = false;
        const QJsonObject json = parseObject(parser.value(QStringLiteral("config")), &ok);
        if (!ok) {
            emitError(QStringLiteral("--config is not a JSON object"));
            return 2;
        }
        config = BuildConfig::fromJson(json);
    } else {
        auto option = [&](const char *name) -> QString {
            const QString key = QString::fromLatin1(name);
            return parser.isSet(key) && !parser.value(key).isEmpty() ? parser.value(key) : QString();
        };
        config.apkPath = parser.value(QStringLiteral("apk"));
        config.package = parser.value(QStringLiteral("package"));
        config.displayName = parser.value(QStringLiteral("name"));
        config.version = parser.value(QStringLiteral("version"));
        config.release = option("release");
        config.summary = option("summary");
        if (!option("license").isEmpty())
            config.license = option("license");
        config.url = option("url");
        config.orientation = option("orientation");
        if (!option("icon-mode").isEmpty())
            config.iconMode = option("icon-mode");
        config.customIconPath = option("icon");
        config.outputDir = option("output-dir");
        config.templateRoot = option("template");
        config.workDir = option("work");
        config.keyFile = option("key");
        config.certFile = option("cert");
        for (const QString &value : parser.values(QStringLiteral("permission")))
            config.permissions.append(value);
        if (parser.isSet(QStringLiteral("permission"))) {
            // Explicit permissions replace the defaults.
            config.permissions.removeAll(QStringLiteral("Internet"));
            config.permissions.removeAll(QStringLiteral("Audio"));
            config.permissions.removeAll(QStringLiteral("Downloads"));
            config.permissions.removeAll(QStringLiteral("Documents"));
            config.permissions.append(QStringLiteral("Internet"));
            config.permissions.append(QStringLiteral("Audio"));
            config.permissions.append(QStringLiteral("Downloads"));
            config.permissions.append(QStringLiteral("Documents"));
            config.permissions.removeDuplicates();
        }
        if (parser.isSet(QStringLiteral("category"))) {
            config.categories.clear();
            for (const QString &value : parser.values(QStringLiteral("category")))
                config.categories.append(value);
        }
        if (parser.isSet(QStringLiteral("level")))
            config.gzipLevel = parser.value(QStringLiteral("level")).toInt();
        config.aot = parser.isSet(QStringLiteral("aot"));
        if (parser.isSet(QStringLiteral("aot-jobs"))) {
            bool ok;
            config.aotJobs = option("aot-jobs").toInt(&ok);
            if (!ok) {
                emitError(QStringLiteral("--aot-jobs requires an integer from 0 to 8"));
                return 2;
            }
        }
        config.standalone = parser.isSet(QStringLiteral("standalone"));
        config.webView = !parser.isSet(QStringLiteral("no-webview"));
        config.auroraWebView = parser.isSet(QStringLiteral("aurora-webview"));
        config.sign = !parser.isSet(QStringLiteral("no-sign"));
        config.verify = !parser.isSet(QStringLiteral("no-verify"));
    }
    BuildResult result;
    QString error;
    const bool ok = Packager::build(
        config, &result,
        [](const QString &stage, const QString &message, qint64 done, qint64 total) {
            QJsonObject out;
            out.insert(QStringLiteral("event"), QStringLiteral("progress"));
            out.insert(QStringLiteral("stage"), stage);
            out.insert(QStringLiteral("message"), message);
            out.insert(QStringLiteral("done"), double(done));
            out.insert(QStringLiteral("total"), double(total));
            emitJson(out);
        },
        [](const QString &message) {
            QJsonObject out;
            out.insert(QStringLiteral("event"), QStringLiteral("log"));
            out.insert(QStringLiteral("message"), message);
            emitJson(out);
        },
        &error);
    if (!ok) {
        emitError(error);
        return 1;
    }
    for (const QString &warning : result.warnings) {
        QJsonObject out;
        out.insert(QStringLiteral("event"), QStringLiteral("warning"));
        out.insert(QStringLiteral("message"), warning);
        emitJson(out);
    }
    QJsonObject out = result.toJson();
    out.insert(QStringLiteral("event"), QStringLiteral("result"));
    emitJson(out);
    return 0;
}

int sign(const QCommandLineParser &parser)
{
    using namespace Packager;
    const Template tpl = Template::discover(parser.value(QStringLiteral("template")).isEmpty()
                                                ? defaultTemplateRoot()
                                                : parser.value(QStringLiteral("template")));
    const QString key = parser.value(QStringLiteral("key")).isEmpty() ? tpl.keyFile : parser.value(QStringLiteral("key"));
    const QString cert = parser.value(QStringLiteral("cert")).isEmpty() ? tpl.certFile : parser.value(QStringLiteral("cert"));
    QString output;
    QString error;
    if (!signRpm(parser.value(QStringLiteral("rpm")), tpl.signTool, key, cert, &output, &error)) {
        emitError(error);
        return 1;
    }
    QJsonObject out;
    out.insert(QStringLiteral("event"), QStringLiteral("signed"));
    out.insert(QStringLiteral("output"), output);
    QString dump;
    if (describeSignature(parser.value(QStringLiteral("rpm")), tpl.signTool, &dump, &error))
        out.insert(QStringLiteral("signature"), dump);
    emitJson(out);
    return 0;
}

QJsonObject nodeToJson(const Apk::XmlNode &node)
{
    QJsonObject out;
    out.insert(QStringLiteral("name"), node.name);
    QJsonObject attrs;
    for (const auto &pair : node.attributes)
        attrs.insert(pair.first, pair.second.kind == Apk::AttrValue::Reference
                                       ? QStringLiteral("@0x%1").arg(pair.second.reference, 8, 16, QLatin1Char('0'))
                                       : pair.second.toString());
    out.insert(QStringLiteral("attributes"), attrs);
    QJsonArray children;
    for (const Apk::XmlNode &child : node.children)
        children.append(nodeToJson(child));
    out.insert(QStringLiteral("children"), children);
    return out;
}

/** Debug aid: dump a binary/text XML entry, the manifest, or the values of a resource. */
int dump(const QCommandLineParser &parser)
{
    using namespace Packager;
    using namespace Apk;
    ZipReader zip;
    QString error;
    if (!zip.open(parser.value(QStringLiteral("apk")), &error)) {
        emitError(error);
        return 1;
    }
    QJsonObject out;
    out.insert(QStringLiteral("event"), QStringLiteral("dump"));
    const QString entry = parser.value(QStringLiteral("entry"));
    const QString idText = parser.value(QStringLiteral("id"));
    if (!idText.isEmpty()) {
        ResourceTable table;
        table.parse(zip.readNamed(QStringLiteral("resources.arsc"), 256 << 20, nullptr), nullptr);
        bool ok = false;
        const quint32 id = idText.toUInt(&ok, 16);
        QJsonArray values;
        for (const ConfigValue &cv : table.values(id)) {
            QJsonObject item;
            item.insert(QStringLiteral("density"), cv.density);
            item.insert(QStringLiteral("sdk"), cv.sdk);
            item.insert(QStringLiteral("locale"), cv.locale);
            item.insert(QStringLiteral("type"), cv.value.type);
            item.insert(QStringLiteral("data"), double(cv.value.data));
            if (cv.value.isString())
                item.insert(QStringLiteral("string"), table.stringValue(cv.value));
            values.append(item);
        }
        out.insert(QStringLiteral("valid"), table.isValid());
        out.insert(QStringLiteral("values"), values);
        out.insert(QStringLiteral("resolved"), table.resolveString(id));
    } else {
        const QString name = entry.isEmpty() ? QStringLiteral("AndroidManifest.xml") : entry;
        const QByteArray bytes = zip.readNamed(name, 16 << 20, &error);
        if (bytes.isEmpty()) {
            emitError(error);
            return 1;
        }
        Apk::XmlNode root;
        QString parseError;
        if (!Apk::BinaryXml::parse(bytes, &root, &parseError)) {
            out.insert(QStringLiteral("error"), parseError);
            out.insert(QStringLiteral("head"), QString::fromLatin1(bytes.left(64).toHex()));
        } else {
            out.insert(QStringLiteral("root"), nodeToJson(root));
        }
    }
    emitJson(out);
    return 0;
}

bool packageIdsSelftest()
{
    using Packager::packageIdFromApk;
    using Packager::validatePackageId;
    const QString manifestId = QStringLiteral("ru.sberbankmobile");
    const QString expected = QStringLiteral("io.github.denizomer10.ru_sberbankmobile");
    const QString genshin = QStringLiteral("com.miHoYo.GenshinImpact");
    const QString hashed = packageIdFromApk(QStringLiteral("ru.") + QString(60, QLatin1Char('a')));
    const QString escapedOverflow = packageIdFromApk(QStringLiteral("ru.bank") + QString(26, QLatin1Char('_')));
    QString error;
    return packageIdFromApk(QStringLiteral("org.pengudroid.simpleactivity"))
                == QLatin1String("io.github.denizomer10.org_pengudroid_simpleactivity")
        && packageIdFromApk(manifestId) == expected
        && packageIdFromApk(QStringLiteral("ru.otherbank")) != expected
        && packageIdFromApk(QStringLiteral("com.kiloo.subwaysurf"))
               == QLatin1String("io.github.denizomer10.com_kiloo_subwaysurf")
        && packageIdFromApk(QStringLiteral("com.kiloo_subwaysurf"))
               == QLatin1String("io.github.denizomer10.com_kiloo__subwaysurf")
        && packageIdFromApk(QStringLiteral("com.kiloo_.subwaysurf"))
               == QLatin1String("io.github.denizomer10.com_kiloo___subwaysurf")
        && packageIdFromApk({}).isEmpty()
        && !validatePackageId(QStringLiteral("io.github.denizomer10.AndroidApp"), &error)
        && !validatePackageId(QStringLiteral("ru.example.androidapp"), &error)
        && validatePackageId(expected, &error)
        && validatePackageId(QStringLiteral("io.github.denizomer10.com_kiloo_subwaysurf"), &error)
        && validatePackageId(QStringLiteral("io.github.denizomer10.com_kiloo.subwaysurf"), &error)
        && !validatePackageId(QStringLiteral("io.github.denizomer10.Com_kiloo.subwaysurf"), &error)
        && !validatePackageId(QStringLiteral("io.github.denizomer10.com_kiloo_subwaysurf\n"), &error)
        && !validatePackageId(QStringLiteral("io.github.denizomer10._subwaysurf"), &error)
        && !validatePackageId(QStringLiteral("io.github.denizomer10.") + QString(60, QLatin1Char('a')), &error)
        && validatePackageId(hashed, &error)
        && hashed.startsWith(QLatin1String("io.github.denizomer10.apkid.h"))
        && escapedOverflow.startsWith(QLatin1String("io.github.denizomer10.apkid.h"))
        && escapedOverflow != hashed && validatePackageId(escapedOverflow, &error)
        && packageIdFromApk(genshin) == QLatin1String("io.github.denizomer10.com_miHoYo_GenshinImpact")
        && validatePackageId(QStringLiteral(
               "io.github.denizomer10.apkid.h9a652c046e178fdc33f66e316544d1bd23e55f9cec7116fc"), &error)
        && hashed != packageIdFromApk(hashed.section(QLatin1Char('.'), 3));
}

/** Debug aid: header round trip, launch profiles and Aurora package IDs. */
int selftest()
{
    Rpm::Header header(Rpm::Tag::Headerimmutable);
    header.add(Rpm::Tag::FileSizes, Rpm::HeaderValue::int32(QList<qint32>() << 1 << 2 << 3));
    header.add(Rpm::Tag::FileModes, Rpm::HeaderValue::int16(QList<qint16>() << 4 << 5));
    header.add(Rpm::Tag::FileDigests, Rpm::HeaderValue::strings(QStringList() << QStringLiteral("aa") << QStringLiteral("bb")));
    QByteArray bytes;
    QString error;
    QJsonObject out;
    out.insert(QStringLiteral("event"), QStringLiteral("selftest"));
    if (!header.encode(&bytes, &error)) {
        out.insert(QStringLiteral("encodeError"), error);
    } else {
        Rpm::Header parsed;
        int used = 0;
        if (!Rpm::Header::parse(bytes, &parsed, &used, &error)) {
            out.insert(QStringLiteral("parseError"), error);
        } else {
            out.insert(QStringLiteral("sizes"), parsed.get(Rpm::Tag::FileSizes) ? int(parsed.get(Rpm::Tag::FileSizes)->count()) : -1);
            out.insert(QStringLiteral("modes"), parsed.get(Rpm::Tag::FileModes) ? int(parsed.get(Rpm::Tag::FileModes)->count()) : -1);
            out.insert(QStringLiteral("digests"), parsed.get(Rpm::Tag::FileDigests) ? int(parsed.get(Rpm::Tag::FileDigests)->count()) : -1);
            out.insert(QStringLiteral("bytes"), QString::fromLatin1(bytes.toHex()));
        }
    }
    const QStringList requested{QStringLiteral("android.permission.CAMERA"),
                                QStringLiteral("android.permission.RECORD_AUDIO")};
    const QStringList allowed{QStringLiteral("Camera"), QStringLiteral("Microphone")};
    const QStringList voip{QStringLiteral("android.permission.MANAGE_OWN_CALLS")};
    const QStringList callPermission{QStringLiteral("Call")};
    using Packager::qtLaunchArguments;
    using Packager::Codec2Profile;
    const bool profilesOk = qtLaunchArguments(requested, allowed, Codec2Profile::Recording)
                             == QStringList({QStringLiteral("--media-codec2"), QStringLiteral("--microphone"),
                                             QStringLiteral("--camera2-video")})
                         && qtLaunchArguments(requested, allowed, Codec2Profile::Playback)
                             == QStringList({QStringLiteral("--media-codec2"), QStringLiteral("--microphone"),
                                             QStringLiteral("--camera2-photo")})
                         && qtLaunchArguments(requested, allowed, Codec2Profile::Disabled)
                             == QStringList({QStringLiteral("--microphone"), QStringLiteral("--camera2-photo")})
                         && qtLaunchArguments(requested, {QStringLiteral("Camera")}, Codec2Profile::Recording)
                             == QStringList({QStringLiteral("--media-codec2"), QStringLiteral("--camera2-photo")})
                         && qtLaunchArguments({}, allowed, Codec2Profile::Disabled).isEmpty()
                         && qtLaunchArguments(requested, {}, Codec2Profile::Disabled).isEmpty()
                         && qtLaunchArguments(voip, callPermission, Codec2Profile::Disabled) == QStringList({QStringLiteral("--calls")})
                         && qtLaunchArguments(voip, allowed, Codec2Profile::Disabled).isEmpty()
                         && qtLaunchArguments(requested, callPermission, Codec2Profile::Disabled).isEmpty();
    out.insert(QStringLiteral("qtProfilesOk"), profilesOk);
    const bool packageIdsOk = packageIdsSelftest();
    out.insert(QStringLiteral("packageIdsOk"), packageIdsOk);
    const bool headerOk = !out.contains(QStringLiteral("encodeError")) && !out.contains(QStringLiteral("parseError"));
    emitJson(out);
    return profilesOk && packageIdsOk && headerOk ? 0 : 1;
}

int inspect(const QCommandLineParser &parser)
{
    QJsonObject report;
    QString error;
    if (!Packager::inspectRpm(parser.value(QStringLiteral("rpm")), !parser.isSet(QStringLiteral("no-verify")),
                              &report, &error)) {
        emitError(error);
        return 1;
    }
    report.insert(QStringLiteral("event"), QStringLiteral("inspection"));
    emitJson(report);
    return 0;
}

} // namespace

int run(int argc, char *argv[])
{
    QCoreApplication app(argc, argv);
    // The same names as the desktop file, so QStandardPaths resolves to the
    // sandbox's whitelisted cache directory.
    app.setOrganizationName(QStringLiteral("io.github.denizomer10"));
    app.setApplicationName(QStringLiteral("PenguDroidPackager"));
    QCommandLineParser parser;
    parser.setApplicationDescription(QStringLiteral("PenguDroid Packager tool"));
    parser.addHelpOption();
    const QCommandLineOption apkOption({QStringLiteral("a"), QStringLiteral("apk")}, QStringLiteral("APK file"), QStringLiteral("file"));
    const QCommandLineOption workOption(QStringLiteral("work"), QStringLiteral("work directory"), QStringLiteral("dir"));
    const QCommandLineOption configOption(QStringLiteral("config"), QStringLiteral("build configuration as JSON"), QStringLiteral("json"));
    const QCommandLineOption packageOption(QStringLiteral("package"), QStringLiteral("Aurora package id"), QStringLiteral("id"));
    const QCommandLineOption nameOption(QStringLiteral("name"), QStringLiteral("display name"), QStringLiteral("name"));
    const QCommandLineOption versionOption(QStringLiteral("version"), QStringLiteral("version"), QStringLiteral("x.y.z"));
    const QCommandLineOption releaseOption(QStringLiteral("release"), QStringLiteral("RPM release (default: next for the APK package)"), QStringLiteral("n"));
    const QCommandLineOption summaryOption(QStringLiteral("summary"), QStringLiteral("summary"), QStringLiteral("text"));
    const QCommandLineOption licenseOption(QStringLiteral("license"), QStringLiteral("license"), QStringLiteral("spdx"));
    const QCommandLineOption urlOption(QStringLiteral("url"), QStringLiteral("URL"), QStringLiteral("url"));
    const QCommandLineOption orientationOption(QStringLiteral("orientation"), QStringLiteral("Portrait, Landscape or All"), QStringLiteral("o"));
    const QCommandLineOption iconModeOption(QStringLiteral("icon-mode"), QStringLiteral("Scale or Crop"), QStringLiteral("m"));
    const QCommandLineOption iconOption(QStringLiteral("icon"), QStringLiteral("custom icon image"), QStringLiteral("file"));
    const QCommandLineOption outputOption(QStringLiteral("output-dir"),
                                           QStringLiteral("output directory (default: ~/Documents/PenguDroid/<Android package>)"),
                                           QStringLiteral("dir"));
    const QCommandLineOption templateOption(QStringLiteral("template"), QStringLiteral("packager data root"), QStringLiteral("dir"));
    const QCommandLineOption keyOption(QStringLiteral("key"), QStringLiteral("signing key"), QStringLiteral("pem"));
    const QCommandLineOption certOption(QStringLiteral("cert"), QStringLiteral("signing certificate"), QStringLiteral("pem"));
    const QCommandLineOption permissionOption(QStringLiteral("permission"), QStringLiteral("Aurora permission"), QStringLiteral("name"));
    const QCommandLineOption categoryOption(QStringLiteral("category"), QStringLiteral("desktop category"), QStringLiteral("name"));
    const QCommandLineOption levelOption(QStringLiteral("level"), QStringLiteral("gzip level 0-9"), QStringLiteral("n"), QStringLiteral("6"));
    const QCommandLineOption entryOption(QStringLiteral("entry"), QStringLiteral("ZIP entry to dump"), QStringLiteral("name"));
    const QCommandLineOption idOption(QStringLiteral("id"), QStringLiteral("resource id, e.g. 0x7f0c0001"), QStringLiteral("hex"));
    const QCommandLineOption rpmOption(QStringLiteral("rpm"), QStringLiteral("RPM file"), QStringLiteral("file"));
    const QCommandLineOption noVerifyOption(QStringLiteral("no-verify"), QStringLiteral("skip digest verification"));
    parser.addOptions({apkOption, workOption, configOption, packageOption, nameOption, versionOption, releaseOption,
                       summaryOption, licenseOption, urlOption, orientationOption, iconModeOption, iconOption,
                       outputOption, templateOption, keyOption, certOption, permissionOption, categoryOption,
                       levelOption, entryOption, idOption, rpmOption, noVerifyOption,
                       QCommandLineOption(QStringLiteral("aot"), QStringLiteral("compile app DEX with dex2oat (Qt host only)")),
                       QCommandLineOption(QStringLiteral("aot-jobs"), QStringLiteral("dex2oat threads: 0 (auto) or 1 to 8"), QStringLiteral("n")),
                       QCommandLineOption(QStringLiteral("standalone"), QStringLiteral("use the legacy launcher without Qt host or WebView")),
                       QCommandLineOption(QStringLiteral("aurora-webview"), QStringLiteral("use experimental Aurora WebView instead of bundling Android Chromium")),
                       QCommandLineOption(QStringLiteral("no-webview"), QStringLiteral("omit the system WebView provider")),
                       QCommandLineOption(QStringLiteral("no-sign"), QStringLiteral("leave the RPM unsigned"))});
    parser.addPositionalArgument(QStringLiteral("command"),
                                 QStringLiteral("info | analyze | build | sign | inspect"), QStringLiteral("command"));
    parser.process(app.arguments());

    const QStringList positional = parser.positionalArguments();
    if (positional.isEmpty()) {
        emitError(QStringLiteral("missing command"));
        return 2;
    }
    const QString command = positional.first();
    if (command == QLatin1String("info"))
        return info(parser.value(templateOption));
    if (command == QLatin1String("analyze")) {
        if (parser.value(apkOption).isEmpty()) {
            emitError(QStringLiteral("--apk is required"));
            return 2;
        }
        return analyze(parser);
    }
    if (command == QLatin1String("build"))
        return build(parser);
    if (command == QLatin1String("sign")) {
        if (parser.value(rpmOption).isEmpty()) {
            emitError(QStringLiteral("--rpm is required"));
            return 2;
        }
        return sign(parser);
    }
    if (command == QLatin1String("dump"))
        return dump(parser);
    if (command == QLatin1String("selftest"))
        return selftest();
    if (command == QLatin1String("inspect")) {
        if (parser.value(rpmOption).isEmpty()) {
            emitError(QStringLiteral("--rpm is required"));
            return 2;
        }
        return inspect(parser);
    }
    emitError(QStringLiteral("unknown command %1").arg(command));
    return 2;
}

} // namespace Tool
