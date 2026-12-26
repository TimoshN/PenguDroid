/*
 * Package and runtime details, opened from the task-switcher cover.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0

Page {
    id: infoPage
    objectName: "pengudroidInfoPage"
    allowedOrientations: Orientation.All
    backNavigation: !hostStorage.busy

    property real memoryBytes: -1

    function formatBytes(bytes) {
        if (bytes < 0)
            return qsTr("Нет данных")
        if (bytes < 1024)
            return qsTr("%1 Б").arg(bytes)
        if (bytes < 1048576)
            return qsTr("%1 КБ").arg((bytes / 1024).toLocaleString(Qt.locale(), 'f', 0))
        if (bytes < 1073741824)
            return qsTr("%1 МБ").arg((bytes / 1048576).toLocaleString(Qt.locale(), 'f', 1))
        return qsTr("%1 ГБ").arg((bytes / 1073741824).toLocaleString(Qt.locale(), 'f', 2))
    }

    Timer {
        interval: 2000
        repeat: true
        triggeredOnStart: true
        running: infoPage.status === PageStatus.Active && Qt.application.state === Qt.ApplicationActive
        onTriggered: infoPage.memoryBytes = hostStorage.guestMemoryBytes()
    }

    Component.onCompleted: hostStorage.refresh()
    // On first launch the settings provider may create the ID after this page opens.
    readonly property bool guestReady: hostDiagnostics.firstFrameSeen
    onGuestReadyChanged: {
        if (guestReady && !hostStorage.androidId)
            hostStorage.refresh()
    }

    Component {
        id: clearDataDialog
        Dialog {
            allowedOrientations: Orientation.All
            canAccept: hostStorage.ready
            onAccepted: hostStorage.clearData()

            SilicaFlickable {
                anchors.fill: parent
                contentHeight: confirmation.height
                VerticalScrollDecorator {}
                Column {
                    id: confirmation
                    width: parent.width
                    DialogHeader {
                        title: qsTr("Очистить данные приложения?")
                        acceptText: qsTr("Удалить")
                        cancelText: qsTr("Отмена")
                    }
                    Label {
                        x: Theme.horizontalPageMargin
                        width: parent.width - 2 * x
                        wrapMode: Text.Wrap
                        textFormat: Text.PlainText
                        text: qsTr("Приложение «%1» закроется. Его локальные файлы, настройки, данные входа и кэш будут удалены без возможности восстановления. Device ID не изменится.").arg(hostDisplayName)
                    }
                }
            }
        }
    }

    SilicaFlickable {
        anchors.fill: parent
        contentHeight: content.height + Theme.paddingLarge
        VerticalScrollDecorator {}

        Column {
            id: content
            width: parent.width
            spacing: Theme.paddingMedium

            PageHeader {
                title: qsTr("О PenguDroid")
                description: hostDisplayName
            }
            DetailItem {
                label: qsTr("Версия PenguDroid")
                value: hostDiagnostics.runtimeVersion
            }
            DetailItem {
                label: qsTr("Приложение Android")
                value: hostDiagnostics.apkId || qsTr("Не определено")
            }
            DetailItem {
                label: qsTr("Device ID")
                value: hostStorage.androidId || (hostStorage.busy ? qsTr("Загрузка…") : qsTr("Нет данных"))
            }
            DetailItem {
                label: qsTr("Версия APK")
                value: hostDiagnostics.apkVersion || qsTr("Не определена")
            }
            DetailItem {
                label: qsTr("Код версии APK")
                value: hostDiagnostics.apkVersionCode || qsTr("Не определён")
            }
            DetailItem {
                label: qsTr("Пакет Aurora")
                value: hostDiagnostics.packageId
            }
            DetailItem {
                label: qsTr("Версия RPM")
                value: hostDiagnostics.rpmVersion || qsTr("Не определена")
            }
            SectionHeader { text: qsTr("Память") }
            DetailItem {
                label: qsTr("Оперативная память (RSS)")
                value: infoPage.formatBytes(infoPage.memoryBytes)
            }
            DetailItem {
                label: qsTr("Всего на диске")
                value: hostStorage.measuring ? qsTr("Подсчёт…")
                       : infoPage.formatBytes(hostStorage.appBytes + hostStorage.dataBytes + hostStorage.cacheBytes)
            }
            DetailItem {
                label: qsTr("Приложение и среда Android")
                value: infoPage.formatBytes(hostStorage.appBytes)
            }
            DetailItem {
                label: qsTr("Данные")
                value: infoPage.formatBytes(hostStorage.dataBytes)
            }
            DetailItem {
                label: qsTr("Кэш")
                value: infoPage.formatBytes(hostStorage.cacheBytes)
            }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Очистить кэш")
                enabled: hostStorage.ready
                onClicked: hostStorage.clearCache()
            }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Очистить данные")
                enabled: hostStorage.ready
                onClicked: pageStack.push(clearDataDialog)
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                text: hostStorage.message
                visible: text.length > 0
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                font.pixelSize: Theme.fontSizeSmall
                color: hostStorage.failed ? Theme.errorColor : Theme.secondaryColor
            }
            SectionHeader { text: qsTr("Параметры запуска") }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Настройки запуска")
                enabled: hostStorage.ready
                onClicked: pageStack.push(Qt.resolvedUrl("LaunchSettingsPage.qml"))
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: hostStorage.restartRequired || hostStorage.invalidSettings
                text: hostStorage.invalidSettings
                      ? qsTr("Не удалось прочитать launch.json. Используются настройки по умолчанию.")
                      : qsTr("Настройки сохранены. Перезапустите приложение, чтобы применить их. Ниже показан текущий запуск.")
                color: hostStorage.invalidSettings ? Theme.errorColor : Theme.secondaryColor
                font.pixelSize: Theme.fontSizeSmall
                wrapMode: Text.Wrap
            }
            DetailItem {
                visible: !profileSection.profile.abi
                label: qsTr("Профиль ART")
                value: hostDiagnostics.error || hostDiagnostics.firstFrameSeen
                       ? qsTr("Нет данных") : qsTr("Определяется…")
            }
            Column {
                id: profileSection
                readonly property var profile: hostDiagnostics.launchProfile
                visible: !!profile.abi
                width: parent.width
                spacing: Theme.paddingMedium

                DetailItem {
                    label: qsTr("Архитектура ART")
                    value: profileSection.profile.abi || ""
                }
                DetailItem {
                    label: qsTr("Режим -Xint")
                    value: profileSection.profile.xint === "true" ? qsTr("Включён") : qsTr("Выключен")
                }
                DetailItem {
                    label: "JIT"
                    value: profileSection.profile.jit === "true" ? qsTr("Включён") : qsTr("Выключен")
                }
                DetailItem {
                    visible: profileSection.profile.jit === "true" && profileSection.profile.warmup !== "default"
                    label: qsTr("Порог прогрева JIT")
                    value: profileSection.profile.warmup || ""
                }
                DetailItem {
                    visible: profileSection.profile.jit === "true" && profileSection.profile.threshold !== "default"
                    label: qsTr("Порог компиляции JIT")
                    value: profileSection.profile.threshold || ""
                }
                DetailItem {
                    label: qsTr("AOT приложения")
                    value: profileSection.profile.aot === "off" ? qsTr("Отключена")
                           : profileSection.profile.aot === "error" ? qsTr("Ошибка подготовки")
                           : profileSection.profile.aot === "0" ? qsTr("Нет файлов")
                           : qsTr("Пар ODEX/VDEX: %1").arg(profileSection.profile.aot || "")
                }
                DetailItem {
                    label: qsTr("Лимит кучи ART")
                    value: profileSection.profile.heap === "unknown" ? qsTr("Нет данных")
                           : "-Xmx" + (profileSection.profile.heap || "")
                }
                DetailItem {
                    label: qsTr("Профиль кодеков (Codec2)")
                    value: profileSection.profile.codec2 === "streamcamera" ? "AVC (StreamCamera) + AAC"
                           : profileSection.profile.codec2 === "software" ? qsTr("AVC (программно) + AAC")
                           : profileSection.profile.codec2 === "off" ? qsTr("Сервис отключён") : qsTr("По умолчанию")
                }
                DetailItem {
                    label: qsTr("Графика")
                    value: profileSection.profile.graphics === "ring" ? "Gralloc Ring"
                           : profileSection.profile.graphics === "gralloc" ? "Gralloc"
                           : profileSection.profile.graphics === "dmabuf" ? "DMA-BUF"
                           : profileSection.profile.graphics === "shm" ? "SHM" : qsTr("Авто")
                }
                DetailItem {
                    label: "WebView"
                    value: profileSection.profile.webview === "aurora" ? qsTr("Системный WebView Авроры")
                           : profileSection.profile.webview === "off" ? qsTr("Отключён")
                           : profileSection.profile.webview === "software" ? qsTr("Программный рендеринг")
                           : qsTr("Авто")
                }
            }
            SectionHeader { text: qsTr("Запуск Android") }
            DetailItem {
                label: qsTr("Состояние")
                value: hostDiagnostics.error
                       ? (hostDiagnostics.firstFrameSeen ? qsTr("Сбой после запуска") : qsTr("Ошибка запуска"))
                       : (hostDiagnostics.firstFrameSeen ? qsTr("Первый кадр получен") : qsTr("Запуск…"))
            }
            DetailItem {
                visible: hostDiagnostics.stage > 0
                label: qsTr("Этап ART")
                value: qsTr("%1 из %2").arg(hostDiagnostics.stage).arg(hostDiagnostics.stageCount)
            }
            DetailItem {
                label: qsTr("Время запуска")
                value: qsTr("%1 с").arg((hostDiagnostics.elapsedMs / 1000).toFixed(1))
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: text.length > 0
                text: hostDiagnostics.error || hostDiagnostics.status
                textFormat: Text.PlainText
                wrapMode: Text.WrapAnywhere
                color: hostDiagnostics.error ? Theme.errorColor : Theme.secondaryColor
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: text.length > 0
                text: hostDiagnostics.startupDetails
                textFormat: Text.PlainText
                wrapMode: Text.WrapAnywhere
                font.pixelSize: Theme.fontSizeSmall
                color: Theme.secondaryColor
            }
            SectionHeader { text: qsTr("Журналы") }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Посмотреть журналы")
                onClicked: pageStack.push(Qt.resolvedUrl("HostLogsPage.qml"))
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                text: qsTr("Полный журнал сохраняется в папку «Документы/PenguDroid».")
                horizontalAlignment: Text.AlignHCenter
                wrapMode: Text.Wrap
                font.pixelSize: Theme.fontSizeSmall
                color: Theme.secondaryColor
            }
            HostLogActions {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
            }
        }
    }
}
