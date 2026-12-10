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

    property string selectedFile: ""
    // The MIME type of the guest's pending file-selection intent.
    property string pickMime: ""

    // The Android guest asked for a file (ACTION_OPEN_DOCUMENT & co). Open the
    // system picker above the live page; the result goes back to the guest.
    function pickFileForGuest(mime) {
        if (pageStack.depth > 1)
            return
        // Automated test hook: answer the guest with a fixed file instead of
        // showing the picker, so the copy/RESULT_OK path is reproducible.
        var auto = hostLink.autoPickPath
        if (auto !== "") {
            console.log("Guest file pick (auto):", auto)
            hostPage.guestFilePicked(auto)
            return
        }
        hostPage.pickMime = mime
        pageStack.push(Qt.resolvedUrl("GuestFilePickerPage.qml"),
                      { "selectionTarget": hostPage })
    }

    // Called by GuestFilePickerPage exactly once, also on cancellation.
    function guestFilePicked(path) {
        androidSurface.sendFilePicked(path)
    }

    AndroidSurface {
        id: androidSurface
        objectName: "androidSurface"
        anchors.fill: parent
        onFilePickRequested: hostPage.pickFileForGuest(mime)
    }

    onVisibleChanged: androidSurface.sendWindowVisibility(visible)

    // Navigation probe: push the system file picker above the live Android
    // page. The picker pops back on selection or cancellation; HostPage's
    // visibility handler pauses/resumes the guest across that transition.
    Rectangle {
        id: navigationBar
        anchors {
            top: parent.top
            left: parent.left
            right: parent.right
        }
        z: 15
        visible: androidSurface.hasFrame
        height: navigationContent.height + 2 * Theme.paddingSmall
        color: Theme.rgba(Theme.highlightDimmerColor, 0.88)

        Column {
            id: navigationContent
            x: Theme.horizontalPageMargin
            y: Theme.paddingSmall
            width: parent.width - 2 * x
            spacing: Theme.paddingSmall

            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                width: Math.min(parent.width, Theme.buttonWidthLarge)
                text: qsTr("Выбрать APK")
                icon.source: "image://theme/icon-m-file-apk"
                onClicked: pageStack.push(
                               Qt.resolvedUrl("ApkPickerPage.qml"),
                               { "selectionTarget": hostPage })
            }

            Label {
                width: parent.width
                visible: hostPage.selectedFile !== ""
                text: hostPage.selectedFile
                horizontalAlignment: Text.AlignHCenter
                font.pixelSize: Theme.fontSizeSmall
                color: Theme.secondaryColor
                elide: Text.ElideMiddle
            }
        }
    }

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
