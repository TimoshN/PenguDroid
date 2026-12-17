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
            "package": packageField.text.trim(),
            "displayName": nameField.text.trim(),
            "version": versionField.text.trim(),
            "release": releaseField.text.trim(),
            "summary": summaryField.text.trim(),
            "license": licenseField.text.trim(),
            "url": urlField.text.trim(),
            "orientation": orientationValues[orientationCombo.currentIndex],
            "iconMode": iconModeValues[iconModeCombo.currentIndex],
            "categories": [categoryValues[categoryCombo.currentIndex]],
            "permissions": permissions,
            "customIconPath": page.customIcon,
            "webView": webViewSwitch.checked,
            "sign": packager.signingAvailable
        }
    }

    readonly property bool packageIdValid: packager.validPackageId(packageField.text.trim())
    readonly property bool ready: !packager.busy && packageIdValid
                                    && nameField.text.trim().length > 0 && versionField.text.trim().length > 0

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
                        text: page.analysis.nativeLibCount > 0
                              ? qsTr("Нативных библиотек: %1").arg(page.analysis.nativeLibCount)
                              : qsTr("Без нативных библиотек")
                        color: page.analysis.hostAbiPresent ? Theme.secondaryColor : Theme.errorColor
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

            TextField {
                id: nameField
                width: parent.width
                label: qsTr("Название")
                text: page.analysis.label || ""
                EnterKey.enabled: text.trim().length > 0
                EnterKey.iconSource: "image://theme/icon-m-enter-next"
                EnterKey.onClicked: packageField.focus = true
            }
            TextField {
                id: packageField
                width: parent.width
                label: qsTr("Идентификатор пакета (ru.example.MyApp)")
                text: page.analysis.suggestedPackage || ""
                inputMethodHints: Qt.ImhNoPredictiveText | Qt.ImhNoAutoUppercase
                EnterKey.enabled: page.packageIdValid
                EnterKey.iconSource: "image://theme/icon-m-enter-next"
                EnterKey.onClicked: versionField.focus = true
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: !page.packageIdValid
                wrapMode: Text.Wrap
                font.pixelSize: Theme.fontSizeSmall
                color: Theme.errorColor
                text: qsTr("Укажите идентификатор вида ru.example.MyApp. Имя AndroidApp зарезервировано.")
            }
            Row {
                width: parent.width
                spacing: Theme.paddingMedium
                TextField {
                    id: versionField
                    width: parent.width / 2 - Theme.paddingMedium
                    label: qsTr("Версия (X.Y.Z)")
                    text: page.analysis.suggestedVersion || "1.0"
                    inputMethodHints: Qt.ImhDigitsOnly | Qt.ImhNoPredictiveText
                    EnterKey.iconSource: "image://theme/icon-m-enter-next"
                    EnterKey.onClicked: releaseField.focus = true
                }
                TextField {
                    id: releaseField
                    width: parent.width / 2 - Theme.paddingMedium
                    label: qsTr("Релиз")
                    text: "1"
                    inputMethodHints: Qt.ImhDigitsOnly | Qt.ImhNoPredictiveText
                }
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
                id: webViewSwitch
                width: parent.width
                text: qsTr("Системный WebView")
                checked: packager.templateInfo.webViewPresent === true
                enabled: packager.templateInfo.webViewPresent === true
                description: packager.templateInfo.arch === "armv7hl"
                             ? qsTr("Web-страницы внутри приложения. На ARMv7 некоторые страницы могут отображаться без текста.")
                             : qsTr("Web-страницы внутри приложения. Увеличивает размер RPM.")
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
                      ? qsTr("Пакет будет подписан ключом regular, сохранён в «Документы/PenguDroid/%1/» и открыт для установки.").arg(nameField.text.trim())
                      : qsTr("Ключ подписи не найден: пакет будет сохранён в «Документы/PenguDroid/%1/» без подписи и не сможет быть установлен.").arg(nameField.text.trim())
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
