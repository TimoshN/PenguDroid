/*
 * The host page: the guest frame full-screen plus status overlays.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import PenguDroid.QtHost 1.0

Page {
    id: hostPage

    AndroidSurface {
        id: androidSurface
        objectName: "androidSurface"
        anchors.fill: parent
    }

    onVisibleChanged: androidSurface.sendWindowVisibility(visible)

    // Loading / error overlay: the daemon's status text replaces the guest
    // content until the first frame arrives.
    Rectangle {
        anchors.fill: parent
        color: "black"
        visible: !androidSurface.hasFrame

        Column {
            anchors.centerIn: parent
            spacing: Theme.paddingLarge
            width: parent.width - 2 * Theme.paddingLarge

            BusyIndicator {
                anchors.horizontalCenter: parent.horizontalCenter
                running: parent.visible
                size: BusyIndicatorSize.Large
            }

            Label {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                font.pixelSize: Theme.fontSizeSmall
                color: Theme.secondaryColor
                wrapMode: Text.Wrap
                text: androidSurface.status !== ""
                      ? androidSurface.status
                      : "WAITING FOR THE ANDROID RUNTIME"
            }
        }
    }

    // A small on-screen Back button: Android apps expect a Back key, and no
    // hardware key maps to one on most Aurora devices.
    MouseArea {
        id: backButton
        width: Theme.itemSizeSmall
        height: Theme.itemSizeSmall
        anchors {
            bottom: parent.bottom
            left: parent.left
        }
        visible: androidSurface.hasFrame
        Rectangle {
            anchors.fill: parent
            radius: Theme.paddingSmall
            color: backButton.pressed
                   ? Theme.highlightBackgroundColor
                   : Theme.rgba(Theme.highlightDimmerColor, 0.3)
        }
        Image {
            anchors.centerIn: parent
            source: "image://theme/icon-m-back"
        }
        onClicked: androidSurface.requestClose()
        z: 10
    }
}
