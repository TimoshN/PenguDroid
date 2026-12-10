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

    // Silica loading placeholder. It is above the scene-graph surface from
    // the moment QML is constructed, while the daemon/ART are still starting,
    // and fades out only after the first guest frame reaches the item.
    Rectangle {
        id: loadingPlaceholder
        anchors.fill: parent
        z: 20
        color: "#10161d"
        opacity: androidSurface.hasFrame ? 0.0 : 1.0
        visible: opacity > 0.0

        Behavior on opacity {
            NumberAnimation {
                duration: 250
                easing.type: Easing.InOutQuad
            }
        }

        Column {
            anchors.centerIn: parent
            spacing: Theme.paddingLarge
            width: parent.width - 2 * Theme.horizontalPageMargin

            Image {
                anchors.horizontalCenter: parent.horizontalCenter
                width: 128 * Theme.pixelRatio
                height: width
                sourceSize.width: width
                sourceSize.height: height
                source: "qrc:/qml/images/pengudroid.png"
                fillMode: Image.PreserveAspectFit
                smooth: true
                asynchronous: true
            }

            Label {
                anchors.horizontalCenter: parent.horizontalCenter
                text: "PenguDroid"
                font.pixelSize: Theme.fontSizeLarge
                color: "#f2f5f7"
            }

            BusyIndicator {
                anchors.horizontalCenter: parent.horizontalCenter
                running: loadingPlaceholder.visible
                size: BusyIndicatorSize.Large
            }

            Label {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                font.pixelSize: Theme.fontSizeSmall
                color: "#bac6cf"
                wrapMode: Text.Wrap
                text: androidSurface.status !== ""
                      ? androidSurface.status
                      : "Starting the Android runtime…"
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
