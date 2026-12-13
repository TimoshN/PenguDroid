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

    // The MIME type of the guest's pending file-selection intent.
    property string pickMime: ""
    property bool pickPending: false

    // The Android guest asked for a file (ACTION_OPEN_DOCUMENT & co). Open the
    // system picker above the live page; the result goes back to the guest.
    function pickFileForGuest(mime) {
        if (pickPending || pageStack.depth > 1)
            return
        pickPending = true
        // Automated test hook: answer the guest with a fixed file instead of
        // showing the picker, so the copy/RESULT_OK path is reproducible.
        var auto = hostLink.autoPickPath
        if (auto !== "") {
            console.log("Guest file pick (auto):", auto)
            hostPage.guestFilePicked(auto)
            return
        }
        hostPage.pickMime = mime
        // Opening the picker takes the Qt focus away from the Android item,
        // which hides the host keyboard by itself.
        var type = mime.split(";")[0].trim()
        var page = type === "image/*" ? "GuestImagePickerPage.qml"
                 : type === "" || type === "*/*" ? "AttachmentSourcePage.qml"
                 : "GuestFilePickerPage.qml"
        pageStack.push(Qt.resolvedUrl(page), { "selectionTarget": hostPage })
    }

    function reportPickerSelection(picker) {
        var props = picker.selectedContentProperties
        if (!props)
            return
        var path = props.filePath || ""
        var uri = String(props.url || picker.selectedContent || "")
        if (path === "" && uri.indexOf("file:///") === 0)
            path = decodeURIComponent(uri.substring(7))
        if (path !== "")
            guestFilePicked(path)
    }

    function guestFilePicked(path) {
        if (!pickPending)
            return
        pickPending = false
        androidSurface.sendFilePicked(path)
    }

    // Only returning to the app without a result cancels. The file picker
    // itself becomes inactive as soon as the user opens a folder page.
    onStatusChanged: {
        if (status === PageStatus.Active && pickPending)
            guestFilePicked("")
    }

    AndroidSurface {
        id: androidSurface
        objectName: "androidSurface"
        anchors.fill: parent
        clip: true
        onFilePickRequested: hostPage.pickFileForGuest(mime)
    }

    onVisibleChanged: androidSurface.sendWindowVisibility(visible)

    Rectangle {
        id: previewConsent
        property bool decided: false
        anchors.fill: parent
        z: 30
        color: "#10161d"
        visible: askCameraPreview && !decided

        Column {
            anchors.centerIn: parent
            width: parent.width - 2 * Theme.horizontalPageMargin
            spacing: Theme.paddingLarge
            Label {
                width: parent.width
                wrapMode: Text.Wrap
                color: "#f2f5f7"
                text: askCameraPhoto
                      ? qsTr("Allow %1 to use the physical camera for preview and photos until you leave the app?").arg(hostDisplayName)
                      : qsTr("Allow %1 to use the physical camera for preview until you leave the app?").arg(hostDisplayName)
            }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: askCameraPhoto ? qsTr("Allow preview and photos once") : qsTr("Allow preview once")
                onClicked: {
                    previewConsent.decided = true
                    hostLink.cameraPreviewDecision(true)
                }
            }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Continue without camera")
                onClicked: {
                    previewConsent.decided = true
                    hostLink.cameraPreviewDecision(false)
                }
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

}
