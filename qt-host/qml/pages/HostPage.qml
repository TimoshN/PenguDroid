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
    function pickFileForGuest(action, mime) {
        if (pickPending)
            return
        if (pageStack.depth > 1) {
            androidSurface.sendFilePicked("")
            return
        }
        pickPending = true
        if (action === "org.pengudroid.action.CAPTURE_PHOTO") {
            pageStack.push(Qt.resolvedUrl("GuestCameraPage.qml"), { "selectionTarget": hostPage })
            return
        }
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
        onFilePickRequested: hostPage.pickFileForGuest(action, mime)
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
        readonly property var milestone: /^(\d+)\/(\d+)\s+(.+)$/.exec(androidSurface.status)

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
                source: hostIconSource
                fillMode: Image.PreserveAspectFit
                smooth: true
                asynchronous: true
            }

            Column {
                width: parent.width
                spacing: Theme.paddingSmall

                Label {
                    anchors.horizontalCenter: parent.horizontalCenter
                    text: hostDisplayName
                    font.pixelSize: Theme.fontSizeLarge
                    color: "#f2f5f7"
                }

                Label {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: qsTr("PenguDroid %1").arg(hostVersion)
                    textFormat: Text.PlainText
                    font.pixelSize: Theme.fontSizeSmall
                    color: "#bac6cf"
                }
            }

            BusyIndicator {
                anchors.horizontalCenter: parent.horizontalCenter
                running: loadingPlaceholder.visible
                size: BusyIndicatorSize.Large
            }

            ProgressBar {
                width: parent.width
                visible: loadingPlaceholder.milestone !== null
                minimumValue: 0
                maximumValue: loadingPlaceholder.milestone ? Number(loadingPlaceholder.milestone[2]) : 1
                value: loadingPlaceholder.milestone ? Number(loadingPlaceholder.milestone[1]) : 0
                valueText: loadingPlaceholder.milestone ? qsTr("Stage %1 of %2").arg(value).arg(maximumValue) : ""
            }

            Label {
                width: parent.width
                horizontalAlignment: Text.AlignHCenter
                font.pixelSize: Theme.fontSizeSmall
                color: "#bac6cf"
                wrapMode: Text.Wrap
                text: loadingPlaceholder.milestone
                      ? loadingPlaceholder.milestone[3]
                      : (androidSurface.status || qsTr("Starting the Android runtime…"))
            }
        }
    }

}
