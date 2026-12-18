/*
 * Failure page.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Aurora.Controls 1.0

Page {
    id: page
    allowedOrientations: Orientation.All

    property string message

    AppBar {
        id: appBar
        headerText: qsTr("Ошибка")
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

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                text: page.message
                wrapMode: Text.Wrap
                color: Theme.errorColor
            }

            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("К началу")
                onClicked: pageStack.pop(pageStack.firstPage())
            }
        }
    }
}
