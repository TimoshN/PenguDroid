/*
 * Configure the package: identity, icons, orientation and permissions.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Sailfish.Pickers 1.0
import Aurora.Controls 1.0

Page {
    id: page
    allowedOrientations: Orientation.All

    // The analysis object produced by `--tool analyze`.
    property var analysis: ({})
    property string customIcon: ""

    readonly property var orientationValues: ["All", "Portrait", "Landscape"]
    readonly property var orientationLabels: [qsTr("Любая"), qsTr("Портрет"), qsTr("Альбом")]
    readonly property var iconModeValues: ["Scale", "Crop"]
    readonly property var iconModeLabels: [qsTr("Масштабировать"), qsTr("Обрезать")]
    readonly property var categoryValues: ["Utility", "Network", "Game", "Office", "AudioVideo", "Finance",
                                           "Graphics", "Education", "Development", "System", "Settings"]
    readonly property var categoryLabels: [qsTr("Утилиты"), qsTr("Сеть"), qsTr("Игры"), qsTr("Офис"),
                                           qsTr("Медиа"), qsTr("Финансы"), qsTr("Графика"), qsTr("Образование"),
                                           qsTr("Разработка"), qsTr("Система"), qsTr("Настройки")]
    readonly property var permissionOptions: [
        { "value": "Internet",   "label": qsTr("Интернет") },
        { "value": "Audio",      "label": qsTr("Звук") },
        { "value": "Downloads",  "label": qsTr("Загрузки") },
        { "value": "Documents",  "label": qsTr("Документы") },
        { "value": "Pictures",   "label": qsTr("Изображения") },
        { "value": "Music",      "label": qsTr("Музыка") },
        { "value": "Videos",     "label": qsTr("Видео") },
        { "value": "Microphone", "label": qsTr("Микрофон") },
        { "value": "Camera",     "label": qsTr("Камера") },
        { "value": "Location",   "label": qsTr("Геолокация") },
        { "value": "Contacts",   "label": qsTr("Контакты") },
        { "value": "NFC",        "label": qsTr("NFC") },
        { "value": "Call",       "label": qsTr("Звонки") }
    ]

    function initialPermissions() {
        var selected = ["Internet", "Audio", "Downloads", "Documents"]
        var suggested = analysis.suggestedPermissions || []
        for (var i = 0; i < suggested.length; i++)
            if (selected.indexOf(suggested[i]) < 0)
                selected.push(suggested[i])
        return selected
    }

    function collectConfig() {
        var permissions = []
        for (var i = 0; i < permissionSwitches.children.length; i++)
            if (permissionSwitches.children[i].checked)
                permissions.push(permissionSwitches.children[i].value)
        return {
            "apkPath": analysis.path,
            "release": releaseField.text === page.analysis.suggestedRelease ? "" : releaseField.text,
            "summary": summaryField.text.trim(),
            "license": licenseField.text.trim(),
            "url": urlField.text.trim(),
            "orientation": orientationValues[orientationCombo.currentIndex],
            "iconMode": iconModeValues[iconModeCombo.currentIndex],
            "categories": [categoryValues[categoryCombo.currentIndex]],
            "permissions": permissions,
            "customIconPath": page.customIcon,
            "aot": aotSwitch.checked,
            "aotJobs": aotSwitch.checked ? Math.max(0, aotJobs.currentIndex) : 0,
            "webView": webView.currentIndex !== 2,
            "auroraWebView": webView.currentIndex === 1,
            "sign": packager.signingAvailable
        }
    }

    readonly property bool ready: !packager.busy && page.analysis.ok === true
                                    && page.analysis.hostAbiPresent === true
                                    && (releaseField.acceptableInput || releaseField.text === "")

    AppBar {
        id: appBar
        headerText: qsTr("Параметры пакета")
        subHeaderText: page.analysis.label || ""
        AppBarSpacer {}
        AppBarButton {
            icon.source: "image://theme/icon-m-accept"
            text: qsTr("Собрать RPM")
            enabled: page.ready
            onClicked: page.startBuild()
        }
    }

    SilicaFlickable {
        id: flick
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
                height: Theme.paddingSmall
            }

            Row {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                spacing: Theme.paddingMedium

                Image {
                    id: iconPreview
                    width: Theme.itemSizeLarge
                    height: width
                    fillMode: Image.PreserveAspectFit
                    source: page.analysis.iconPreview
                               ? "file://" + (page.customIcon !== "" ? page.customIcon : page.analysis.iconPreview)
                               : ""
                }
                Column {
                    width: parent.width - iconPreview.width - Theme.paddingMedium
                    anchors.verticalCenter: iconPreview.verticalCenter
                    Label {
                        width: parent.width
                        text: page.analysis.androidPackage || ""
                        color: Theme.secondaryColor
                        font.pixelSize: Theme.fontSizeSmall
                    }
                    Label {
                        width: parent.width
                        text: qsTr("Версия %1 (%2)").arg(page.analysis.versionName || "?").arg(page.analysis.versionCode || "?")
                        color: Theme.secondaryColor
                        font.pixelSize: Theme.fontSizeSmall
                    }
                    Label {
                        width: parent.width
                        visible: !page.analysis.hostAbiPresent
                        text: qsTr("Пакет требует %1, а Packager использует %2.")
                                  .arg((page.analysis.abis || []).join(", ")).arg(page.analysis.hostAbi || "")
                        wrapMode: Text.WordWrap
                        color: Theme.errorColor
                        font.pixelSize: Theme.fontSizeSmall
                    }
                    Label {
                        width: parent.width
                        visible: page.analysis.splitCount > 0
                        text: qsTr("Дополнительных APK: %1").arg(page.analysis.splitCount)
                        color: Theme.secondaryColor
                        font.pixelSize: Theme.fontSizeSmall
                    }
                    Label {
                        width: parent.width
                        visible: page.analysis.hostAbiPresent === true
                        text: page.analysis.nativeLibCount > 0
                              ? qsTr("Нативных библиотек: %1").arg(page.analysis.nativeLibCount)
                              : qsTr("Без нативных библиотек")
                        color: Theme.secondaryColor
                        font.pixelSize: Theme.fontSizeSmall
                    }
                }
            }

            Row {
                anchors.horizontalCenter: parent.horizontalCenter
                spacing: Theme.paddingMedium
                enabled: !packager.busy
                Button {
                    text: page.customIcon !== "" ? qsTr("Выбрать другую иконку…") : qsTr("Выбрать свою иконку…")
                    icon.source: "image://theme/icon-m-image"
                    preferredWidth: Theme.buttonWidthLarge
                    onClicked: pageStack.push(iconPicker)
                }
                Button {
                    visible: page.customIcon !== ""
                    text: qsTr("Иконка из APK")
                    onClicked: page.customIcon = ""
                }
            }

            SectionHeader {
                text: qsTr("Идентификация")
            }

            DetailItem {
                width: parent.width
                label: qsTr("Название из APK")
                value: page.analysis.label || ""
                alignment: Qt.AlignLeft
                forceValueBelow: true
            }
            DetailItem {
                width: parent.width
                label: qsTr("Идентификатор пакета Aurora")
                value: page.analysis.suggestedPackage || ""
                alignment: Qt.AlignLeft
                forceValueBelow: true
            }
            DetailItem {
                width: parent.width
                label: qsTr("Версия RPM из APK")
                value: page.analysis.suggestedVersion || ""
                alignment: Qt.AlignLeft
                forceValueBelow: true
            }
            TextField {
                id: releaseField
                width: parent.width
                label: qsTr("Релиз")
                text: page.analysis.suggestedRelease || ""
                placeholderText: qsTr("Следующий номер автоматически")
                validator: RegExpValidator { regExp: /[1-9][0-9]*/ }
                inputMethodHints: Qt.ImhDigitsOnly | Qt.ImhNoPredictiveText
            }
            TextField {
                id: summaryField
                width: parent.width
                label: qsTr("Краткое описание")
                text: page.analysis.label ? page.analysis.label : ""
            }
            TextField {
                id: licenseField
                width: parent.width
                label: qsTr("Лицензия")
                text: "Proprietary"
            }
            TextField {
                id: urlField
                width: parent.width
                label: qsTr("Сайт (необязательно)")
                text: ""
                inputMethodHints: Qt.ImhUrlCharactersOnly | Qt.ImhNoPredictiveText | Qt.ImhNoAutoUppercase
            }

            SectionHeader {
                text: qsTr("Оформление")
            }

            ComboBox {
                id: orientationCombo
                width: parent.width
                label: qsTr("Ориентация")
                menu: ContextMenu {
                    Repeater {
                        model: page.orientationLabels
                        MenuItem { text: modelData }
                    }
                }
                Component.onCompleted: currentIndex = Math.max(0, page.orientationValues.indexOf(page.analysis.orientation || "All"))
            }
            ComboBox {
                id: iconModeCombo
                width: parent.width
                label: qsTr("Отображение иконки")
                menu: ContextMenu {
                    Repeater {
                        model: page.iconModeLabels
                        MenuItem { text: modelData }
                    }
                }
            }
            ComboBox {
                id: categoryCombo
                width: parent.width
                label: qsTr("Категория")
                menu: ContextMenu {
                    Repeater {
                        model: page.categoryLabels
                        MenuItem { text: modelData }
                    }
                }
            }

            SectionHeader {
                text: qsTr("Среда Android")
            }
            TextSwitch {
                id: aotSwitch
                width: parent.width
                enabled: packager.templateInfo.aotAvailable === true && page.analysis.dexCount > 0
                text: qsTr("Компилировать DEX заранее (AOT)")
                description: packager.templateInfo.aotChecking ? qsTr("Проверка загрузчика dex2oat…")
                             : packager.templateInfo.aotLoaderFailed ? qsTr("Не удалось запустить загрузчик dex2oat. Доступна сборка без AOT. Подробности в ui.log.")
                             : !packager.templateInfo.aotAvailable ? qsTr("В этой сборке Packager нет dex2oat.")
                             : !page.analysis.dexCount ? qsTr("В приложении нет classes.dex.")
                             : qsTr("Файлов DEX: %1. Компиляция с dex2oat требует памяти и времени, увеличивает размер RPM и может ускорить запуск.").arg(page.analysis.dexCount)
            }
            ComboBox {
                id: aotJobs
                visible: aotSwitch.checked
                width: parent.width
                label: qsTr("Потоки AOT")
                description: qsTr("Больше потоков может ускорить сборку, но увеличивает нагрев. При сбоях выберите один поток.")
                currentIndex: 0
                menu: ContextMenu {
                    Repeater {
                        model: 1 + (packager.templateInfo.aotMaxJobs || 1)
                        MenuItem {
                            text: index === 0 ? qsTr("Авто (%1)").arg(packager.templateInfo.aotDefaultJobs || 1)
                                              : String(index)
                        }
                    }
                }
            }
            ComboBox {
                id: webView
                width: parent.width
                label: "WebView"
                currentIndex: packager.templateInfo.webViewPresent ? 0 : 2
                description: currentIndex === 1 ? qsTr("Экспериментальный режим без Android Chromium. Не все функции поддерживаются.")
                             : currentIndex === 2 ? qsTr("Встроенные веб-страницы могут не открыться.")
                             : packager.templateInfo.arch === "armv7hl" ? qsTr("На ARMv7 некоторые страницы могут отображаться без текста.")
                             : qsTr("Добавляет Android Chromium в RPM.")
                menu: ContextMenu {
                    MenuItem { text: "Android Chromium"; enabled: packager.templateInfo.webViewPresent === true }
                    MenuItem { text: qsTr("Аврора (экспериментальный)"); enabled: packager.templateInfo.auroraWebViewPresent === true }
                    MenuItem { text: qsTr("Отключить") }
                }
            }

            SectionHeader {
                text: qsTr("Разрешения")
            }
            Column {
                id: permissionSwitches
                width: parent.width
                property var initial: page.initialPermissions()
                Repeater {
                    model: page.permissionOptions
                    TextSwitch {
                        property string value: modelData.value
                        width: parent.width
                        text: modelData.label
                        checked: permissionSwitches.initial.indexOf(value) >= 0
                    }
                }
            }

            Item {
                width: parent.width
                height: Theme.paddingMedium
            }

            Button {
                id: buildButton
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Собрать RPM")
                icon.source: "image://theme/icon-m-accept"
                preferredWidth: Theme.buttonWidthLarge
                enabled: page.ready
                onClicked: page.startBuild()
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                text: packager.signingAvailable
                      ? qsTr("Пакет будет подписан ключом regular, сохранён в «Документы/PenguDroid/%1/» и открыт для установки.").arg(page.analysis.outputSubdirectory || "")
                      : qsTr("Ключ подписи не найден: пакет будет сохранён в «Документы/PenguDroid/%1/» без подписи и не сможет быть установлен.").arg(page.analysis.outputSubdirectory || "")
                wrapMode: Text.Wrap
                horizontalAlignment: Text.AlignHCenter
                font.pixelSize: Theme.fontSizeSmall
                color: Theme.secondaryColor
            }
        }
    }

    Component {
        id: iconPicker
        ImagePickerPage {
            allowedOrientations: Orientation.All
            title: qsTr("Иконка приложения")
            onSelectedContentChanged: {
                if (selectedContentProperties && selectedContentProperties.filePath)
                    page.customIcon = selectedContentProperties.filePath
            }
        }
    }

    function startBuild() {
        packager.build(collectConfig())
        pageStack.replace(Qt.resolvedUrl("BuildPage.qml"))
    }
}
