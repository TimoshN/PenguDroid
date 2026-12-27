/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
import QtQuick 2.0
import Sailfish.Silica 1.0

Page {
    id: page
    objectName: "pengudroidLaunchSettingsPage"
    allowedOrientations: Orientation.All
    backNavigation: !hostStorage.busy

    readonly property bool interpreter: execution.currentIndex === 2
    readonly property bool heapValid: !heap.text || (Number(heap.text) >= 64 && Number(heap.text) <= 2048)
    readonly property bool thresholdsValid: interpreter || (!warmup.text && !threshold.text)
        || (Number(warmup.text) > 0 && Number(warmup.text) < Number(threshold.text) && Number(threshold.text) <= 65535)

    function load(settings) {
        execution.currentIndex = Math.max(0, execution.keys.indexOf(settings.execution))
        useAot.checked = hostDiagnostics.aotPairs !== 0 && !settings.disableAot
        heap.text = settings.heapMb || ""
        warmup.text = settings.jitWarmup || ""
        threshold.text = settings.jitThreshold || ""
        codec.currentIndex = Math.max(0, codec.keys.indexOf(settings.codec2))
        graphics.currentIndex = Math.max(0, graphics.keys.indexOf(settings.graphics))
        webview.currentIndex = Math.max(0, webview.keys.indexOf(settings.webview))
    }

    function save() {
        var values = {
            execution: execution.keys[execution.currentIndex],
            disableAot: hostDiagnostics.aotPairs === 0 ? !!hostStorage.launchSettings.disableAot : !useAot.checked,
            codec2: codec.keys[codec.currentIndex],
            graphics: graphics.keys[graphics.currentIndex],
            webview: webview.keys[webview.currentIndex]
        }
        if (heap.text)
            values.heapMb = Number(heap.text)
        if (!interpreter && warmup.text) {
            values.jitWarmup = Number(warmup.text)
            values.jitThreshold = Number(threshold.text)
        }
        hostStorage.saveSettings(values)
    }

    Component.onCompleted: load(hostStorage.launchSettings)
    Connections {
        target: hostStorage
        onSettingsSaved: pageStack.pop()
    }

    SilicaFlickable {
        anchors.fill: parent
        contentHeight: content.height + Theme.paddingLarge
        VerticalScrollDecorator {}

        Column {
            id: content
            width: parent.width
            spacing: Theme.paddingMedium
            enabled: !hostStorage.busy

            PageHeader {
                title: qsTr("Настройки запуска")
                description: hostDisplayName
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                wrapMode: Text.Wrap
                font.pixelSize: Theme.fontSizeSmall
                color: Theme.secondaryColor
                text: qsTr("Изменения применятся при следующем запуске этого приложения. Оставьте числовые поля пустыми для автоматической настройки.")
            }
            SectionHeader { text: qsTr("Среда Android (ART)") }
            ComboBox {
                id: execution
                width: parent.width
                label: qsTr("Исполнение")
                readonly property var keys: ["auto", "jit", "xint"]
                menu: ContextMenu {
                    MenuItem { text: qsTr("Авто") }
                    MenuItem { text: qsTr("JIT-компиляция") }
                    MenuItem { text: qsTr("Интерпретатор (-Xint)") }
                }
            }
            TextSwitch {
                id: useAot
                enabled: !page.interpreter && hostDiagnostics.aotPairs !== 0
                text: qsTr("Использовать AOT")
                description: page.interpreter ? qsTr("В режиме -Xint код выполняет интерпретатор.")
                             : hostDiagnostics.aotPairs === 0 ? qsTr("В пакете нет AOT. Чтобы добавить его, пересоберите приложение с dex2oat в Packager.")
                             : hostDiagnostics.aotPairs > 0 ? qsTr("Пар ODEX/VDEX в пакете: %1. При отключении файлы останутся в пакете.").arg(hostDiagnostics.aotPairs)
                             : qsTr("Использовать готовые файлы ODEX/VDEX, если они есть в пакете. Новые файлы не компилируются.")
            }
            TextField {
                id: heap
                width: parent.width
                label: qsTr("Лимит кучи ART (-Xmx), МБ")
                placeholderText: qsTr("Куча ART: авто (64–2048 МБ)")
                inputMethodHints: Qt.ImhDigitsOnly | Qt.ImhNoPredictiveText
                validator: RegExpValidator { regExp: /[0-9]{0,4}/ }
                errorHighlight: !page.heapValid
            }
            TextField {
                id: warmup
                visible: !page.interpreter
                width: parent.width
                label: qsTr("Порог прогрева JIT")
                placeholderText: qsTr("Порог прогрева JIT: авто")
                inputMethodHints: Qt.ImhDigitsOnly | Qt.ImhNoPredictiveText
                validator: RegExpValidator { regExp: /[0-9]{0,5}/ }
            }
            TextField {
                id: threshold
                visible: !page.interpreter
                width: parent.width
                label: qsTr("Порог компиляции JIT")
                placeholderText: qsTr("Порог компиляции JIT: авто")
                inputMethodHints: Qt.ImhDigitsOnly | Qt.ImhNoPredictiveText
                validator: RegExpValidator { regExp: /[0-9]{0,5}/ }
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: !page.heapValid || !page.thresholdsValid
                wrapMode: Text.Wrap
                color: Theme.errorColor
                font.pixelSize: Theme.fontSizeSmall
                text: !page.heapValid ? qsTr("Укажите лимит от 64 до 2048 МБ.")
                                      : qsTr("Задайте оба порога от 1 до 65535. Порог прогрева должен быть меньше порога компиляции.")
            }
            SectionHeader { text: qsTr("Видео и графика") }
            ComboBox {
                id: codec
                width: parent.width
                label: qsTr("Кодеки (Codec2)")
                readonly property var keys: ["auto", "software", "streamcamera", "off"]
                menu: ContextMenu {
                    MenuItem { text: qsTr("Авто") }
                    MenuItem { text: qsTr("Программный AVC + AAC") }
                    MenuItem { text: "StreamCamera AVC + AAC" }
                    MenuItem { text: qsTr("Отключить сервис") }
                }
            }
            ComboBox {
                id: graphics
                width: parent.width
                label: qsTr("Графика")
                readonly property var keys: ["auto", "gralloc", "ring", "dmabuf", "shm"]
                menu: ContextMenu {
                    MenuItem { text: qsTr("Авто") }
                    MenuItem { text: "Gralloc" }
                    MenuItem { text: "Gralloc Ring" }
                    MenuItem { text: "DMA-BUF" }
                    MenuItem { text: "SHM" }
                }
            }
            ComboBox {
                id: webview
                width: parent.width
                label: "WebView"
                readonly property var keys: ["auto", "software", "hardware", "off"]
                menu: ContextMenu {
                    MenuItem { text: qsTr("Авто") }
                    MenuItem { text: qsTr("Программный рендеринг") }
                    MenuItem { text: qsTr("Разрешить ускорение") }
                    MenuItem { text: qsTr("Отключить") }
                }
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                wrapMode: Text.Wrap
                color: Theme.secondaryColor
                font.pixelSize: Theme.fontSizeSmall
                text: qsTr("Доступность режимов зависит от устройства и состава пакета. Если возникнут проблемы с запуском, верните настройки по умолчанию.")
            }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Сохранить")
                enabled: hostStorage.ready && page.heapValid && page.thresholdsValid
                onClicked: page.save()
            }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("По умолчанию")
                onClicked: page.load({})
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: hostStorage.failed || hostStorage.busy || hostStorage.invalidSettings
                text: hostStorage.failed || hostStorage.busy ? hostStorage.message
                      : qsTr("Файл launch.json повреждён. При сохранении он будет заменён.")
                color: hostStorage.busy ? Theme.secondaryColor : Theme.errorColor
                font.pixelSize: Theme.fontSizeSmall
                wrapMode: Text.Wrap
            }
        }
    }
}
