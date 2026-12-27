/*
 * About: version, bundled runtime and signing status.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Aurora.Controls 1.0

Page {
    allowedOrientations: Orientation.All

    function availability(present) {
        return present ? qsTr("доступно") : qsTr("недоступно")
    }

    AppBar {
        id: appBar
        headerText: qsTr("О приложении")
    }

    SilicaFlickable {
        anchors.fill: parent
        anchors.topMargin: appBar.height + SafeZoneRect.insets.top
        anchors.leftMargin: SafeZoneRect.insets.left
        anchors.rightMargin: SafeZoneRect.insets.right
        anchors.bottomMargin: SafeZoneRect.insets.bottom
        contentHeight: column.height + Theme.paddingLarge

        VerticalScrollDecorator {}

        Column {
            id: column
            width: parent.width
            spacing: Theme.paddingMedium

            Item {
                width: parent.width
                height: Theme.paddingMedium
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                text: qsTr("PenguDroid Packager собирает установочный RPM для ОС Аврора из APK или XAPK: добавляет среду PenguDroid, нативные библиотеки приложения, иконку и desktop-файл, подписывает пакет ключом regular и открывает его для установки.")
                wrapMode: Text.Wrap
            }
            SectionHeader { text: qsTr("Компоненты") }
            DetailItem { label: qsTr("Версия"); value: packager.templateInfo.version || "" }
            DetailItem { label: qsTr("Архитектура"); value: packager.templateInfo.arch || "" }
            DetailItem { label: qsTr("Android ABI"); value: packager.templateInfo.hostAbi || "" }
            DetailItem { label: qsTr("PenguDroid"); value: packager.templateInfo.pengudroidBinaryPresent ? qsTr("установлен") : qsTr("не найден") }
            DetailItem { label: qsTr("Библиотеки"); value: packager.templateInfo.libDirPresent ? qsTr("установлены") : qsTr("не найдены") }
            DetailItem { label: qsTr("Среда Android"); value: packager.templateInfo.runtimePresent ? qsTr("установлена") : qsTr("не найдена") }
            SectionHeader { text: qsTr("Состав среды выполнения") }
            DetailItem { label: qsTr("Версия PenguDroid"); value: packager.templateInfo.runtimeVersion || "—" }
            DetailItem { label: qsTr("Профиль Android 17"); value: packager.templateInfo.runtimeProfile || "—" }
            DetailItem { label: "Qt Host"; value: availability(packager.templateInfo.qtHostPresent) }
            DetailItem { label: "AOT (dex2oat)"; value: availability(packager.templateInfo.aotAvailable) }
            DetailItem { label: "Android WebView"; value: availability(packager.templateInfo.webViewPresent) }
            DetailItem { label: qsTr("WebView Авроры"); value: availability(packager.templateInfo.auroraWebViewPresent) }
            DetailItem { label: qsTr("Codec2: воспроизведение"); value: availability(packager.templateInfo.codec2Available) }
            DetailItem { label: qsTr("Codec2: запись"); value: availability(packager.templateInfo.recordingAvailable) }
            SectionHeader { text: qsTr("Сборка пакетов") }
            DetailItem { label: qsTr("Подпись (rpmsign-external)"); value: packager.signingAvailable ? qsTr("доступна") : qsTr("недоступна") }
            DetailItem { label: qsTr("Каталог данных"); value: packager.templateInfo.root || ""; alignment: Qt.AlignLeft; forceValueBelow: true }
            DetailItem { label: qsTr("Каталог пакетов"); value: packager.outputDir; alignment: Qt.AlignLeft; forceValueBelow: true }
        }
    }
}
