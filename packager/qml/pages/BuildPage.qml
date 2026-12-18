/*
 * Build progress: stage, progress bar and the worker's log.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Aurora.Controls 1.0

Page {
    id: page
    allowedOrientations: Orientation.All

    property bool showLog: false

    backNavigation: !packager.busy

    StackPusher {
        id: pusher
    }

    Connections {
        target: packager
        onBuildFinished: pusher.replace(pageStack, Qt.resolvedUrl("ResultPage.qml"), { result: packager.result })
        onFailed: pusher.replace(pageStack, Qt.resolvedUrl("ErrorPage.qml"), { message: packager.lastError })
    }

    AppBar {
        id: appBar
        headerText: qsTr("Сборка пакета")
        subHeaderText: packager.statusText
    }

    SilicaFlickable {
        anchors.fill: parent
        anchors.topMargin: appBar.height + SafeZoneRect.insets.top
        anchors.leftMargin: SafeZoneRect.insets.left
        anchors.rightMargin: SafeZoneRect.insets.right
        anchors.bottomMargin: SafeZoneRect.insets.bottom
        contentHeight: column.height + Theme.paddingLarge

        Column {
            id: column
            width: parent.width
            spacing: Theme.paddingLarge

            Item {
                width: parent.width
                height: Theme.paddingMedium
            }

            ProgressBar {
                id: bar
                width: parent.width
                minimumValue: 0
                maximumValue: 1
                indeterminate: packager.progress < 0
                value: packager.progress < 0 ? 0 : packager.progress
                label: packager.stage
            }

            BusyIndicator {
                visible: packager.busy && packager.progress < 0
                running: visible
                anchors.horizontalCenter: parent.horizontalCenter
                size: BusyIndicatorSize.Large
            }

            Button {
                visible: packager.busy
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Отменить")
                onClicked: packager.cancel()
            }

            TextSwitch {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                text: qsTr("Показать журнал")
                checked: page.showLog
                onCheckedChanged: page.showLog = checked
                automaticCheck: true
            }

            TextArea {
                visible: page.showLog
                width: parent.width
                height: Math.min(implicitHeight, page.height / 2)
                readOnly: true
                wrapMode: TextEdit.NoWrap
                text: packager.logText
                onTextChanged: cursorPosition = text.length
                font.pixelSize: Theme.fontSizeTiny
                font.family: "Monospace"
            }
        }
    }
}
