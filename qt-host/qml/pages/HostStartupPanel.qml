/*
 * Live startup progress and persistent errors, above the Android surface.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0

Rectangle {
    id: panel
    color: "#10161d"
    readonly property bool failed: hostDiagnostics.error.length > 0
    readonly property bool cameraTest: !failed && (cameraProbe.offered || cameraProbe.measuring)
    readonly property var explanations: [
        qsTr("Поиск системных файлов Android и библиотек ART."),
        qsTr("Подключение брокера окон, ввода и системных служб."),
        qsTr("Согласование размеров окна, ориентации и плотности экрана."),
        qsTr("Подготовка окружения и запуск отдельного процесса ART."),
        qsTr("Загрузка libart и зависимостей рантайма Android."),
        qsTr("Поиск точки входа JNI и необходимых функций виртуальной машины."),
        qsTr("Настройка памяти, путей системных классов и режима исполнения."),
        qsTr("Создание виртуальной машины и загрузка базовых классов Java."),
        qsTr("Подключение нативных методов системного фреймворка Android."),
        qsTr("Подключение HWUI для отрисовки Android-интерфейса."),
        qsTr("Установка адаптера звука и связанных JNI-методов."),
        qsTr("Подготовка главной очереди сообщений Android."),
        qsTr("Запуск ActivityThread и подключение к службам рантайма."),
        qsTr("Подключение обработчика событий главного потока."),
        qsTr("Чтение манифеста: версия, разрешения и компоненты APK."),
        qsTr("Подготовка приватных каталогов приложения и ресурсов."),
        qsTr("Поиск и подготовка библиотек APK для архитектуры устройства."),
        qsTr("Проверка объявленных провайдеров данных и зависимостей."),
        qsTr("Подключение совместимых реализаций системных служб Android."),
        qsTr("Формирование ApplicationInfo: пути, ресурсы и окружение."),
        qsTr("Создание загрузчика DEX и подключение ресурсов APK."),
        qsTr("Инициализация приложения, контекста и провайдеров данных."),
        qsTr("Поиск класса главного экрана в APK."),
        qsTr("Создание главного экрана и выполнение Activity.onCreate."),
        qsTr("Запуск и возобновление Activity; ожидание первого кадра.")
    ]

    SilicaFlickable {
        anchors.fill: parent
        anchors.topMargin: SafeZoneRect.insets.top
        contentHeight: content.height + 2 * Theme.paddingLarge
        VerticalScrollDecorator {}

        Column {
            id: content
            x: Theme.horizontalPageMargin
            y: Theme.paddingLarge
            width: parent.width - 2 * x
            spacing: Theme.paddingMedium

            Image {
                visible: !panel.failed
                anchors.horizontalCenter: parent.horizontalCenter
                width: 96 * Theme.pixelRatio
                height: width
                sourceSize.width: width
                sourceSize.height: height
                source: hostIconSource
                fillMode: Image.PreserveAspectFit
                smooth: true
                asynchronous: true
            }
            Label {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                text: hostDisplayName
                textFormat: Text.PlainText
                wrapMode: Text.WrapAnywhere
                font.pixelSize: Theme.fontSizeLarge
                color: "#f2f5f7"
            }
            Label {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                text: qsTr("PenguDroid %1").arg(hostVersion)
                color: "#bac6cf"
                font.pixelSize: Theme.fontSizeSmall
            }
            BusyIndicator {
                anchors.horizontalCenter: parent.horizontalCenter
                visible: !panel.failed && !panel.cameraTest
                running: panel.visible && visible
                size: BusyIndicatorSize.Medium
            }

            Column {
                width: parent.width
                spacing: Theme.paddingMedium
                visible: panel.cameraTest

                Label {
                    width: parent.width
                    wrapMode: Text.Wrap
                    color: "#f2f5f7"
                    text: cameraProbe.measuring
                          ? qsTr("Идёт тест фронтальной камеры. После теста приложение запустится автоматически.")
                          : qsTr("Проверить частоту кадров фронтальной камеры до запуска приложения? 10 секунд, без сохранения кадров и без микрофона.")
                }
                Button {
                    anchors.horizontalCenter: parent.horizontalCenter
                    visible: cameraProbe.offered
                    text: qsTr("Начать тест")
                    onClicked: cameraProbe.choose(true)
                }
                Button {
                    anchors.horizontalCenter: parent.horizontalCenter
                    text: cameraProbe.measuring ? qsTr("Остановить") : qsTr("Пропустить")
                    onClicked: cameraProbe.measuring ? cameraProbe.cancel() : cameraProbe.choose(false)
                }
            }

            ProgressBar {
                width: parent.width
                visible: !panel.failed && !panel.cameraTest && hostDiagnostics.stage > 0
                maximumValue: Math.max(1, hostDiagnostics.stageCount)
                value: hostDiagnostics.stage
                valueText: qsTr("Этап %1 из %2").arg(value).arg(maximumValue)
            }
            Label {
                width: parent.width
                visible: !panel.failed && !panel.cameraTest
                text: hostDiagnostics.stage > 0 && hostDiagnostics.stageCount === panel.explanations.length
                      ? panel.explanations[hostDiagnostics.stage - 1]
                      : (hostDiagnostics.status || qsTr("Подготовка рантайма Android…"))
                textFormat: Text.PlainText
                wrapMode: Text.WrapAnywhere
                color: "#f2f5f7"
            }
            Label {
                width: parent.width
                visible: !panel.cameraTest
                text: hostDiagnostics.stage > 0
                      ? qsTr("Этап: %1 с · Всего: %2 с").arg((hostDiagnostics.stageElapsedMs / 1000).toFixed(1))
                                                         .arg((hostDiagnostics.elapsedMs / 1000).toFixed(1))
                      : qsTr("Прошло: %1 с").arg((hostDiagnostics.elapsedMs / 1000).toFixed(1))
                color: "#bac6cf"
                font.pixelSize: Theme.fontSizeSmall
            }
            Label {
                width: parent.width
                visible: panel.failed
                text: qsTr("Ошибка PenguDroid")
                color: Theme.errorColor
                font.pixelSize: Theme.fontSizeLarge
            }
            Label {
                width: parent.width
                visible: panel.failed
                text: hostDiagnostics.error
                textFormat: Text.PlainText
                wrapMode: Text.WrapAnywhere
                color: "#f2f5f7"
            }
            HostLogActions {
                width: parent.width
                visible: panel.failed
            }
            SectionHeader {
                visible: !panel.cameraTest && hostDiagnostics.startupDetails.length > 0
                text: qsTr("Ход запуска")
            }
            Label {
                width: parent.width
                visible: !panel.cameraTest && text.length > 0
                text: hostDiagnostics.startupDetails
                textFormat: Text.PlainText
                wrapMode: Text.WrapAnywhere
                font.pixelSize: Theme.fontSizeTiny
                color: "#bac6cf"
            }
            SectionHeader {
                visible: panel.failed && hostDiagnostics.errorDetails.length > 0
                text: qsTr("Последние сообщения журнала")
            }
            Label {
                width: parent.width
                visible: panel.failed && text.length > 0
                text: hostDiagnostics.errorDetails
                textFormat: Text.PlainText
                wrapMode: Text.WrapAnywhere
                font.pixelSize: Theme.fontSizeTiny
                color: "#bac6cf"
            }
        }
    }
}
