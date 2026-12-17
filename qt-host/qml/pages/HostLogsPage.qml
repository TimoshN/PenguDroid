/*
 * On-demand log preview for the current Android session.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0

Page {
    objectName: "pengudroidLogsPage"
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
                title: qsTr("Журналы запуска")
                description: qsTr("Последние сообщения текущего сеанса")
            }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Обновить")
                onClicked: preview.text = hostDiagnostics.logPreview()
            }
            Label {
                id: preview
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                textFormat: Text.PlainText
                wrapMode: Text.WrapAnywhere
                font.family: "monospace"
                font.pixelSize: Theme.fontSizeTiny
                visible: text.length > 0
                Component.onCompleted: text = hostDiagnostics.logPreview()
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: !preview.visible
                text: qsTr("В текущем сеансе пока нет записей.")
                wrapMode: Text.Wrap
                color: Theme.secondaryColor
            }
        }
    }
}
