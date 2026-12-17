/*
 * Package and runtime details, opened from the task-switcher cover.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0

Page {
    objectName: "pengudroidInfoPage"
    allowedOrientations: Orientation.All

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
