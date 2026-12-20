/*
 * The host page: the guest frame full-screen plus status overlays.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Nemo.KeepAlive 1.2 as Power
import PenguDroid.QtHost 1.0

Page {
    id: hostPage
    objectName: "pengudroidGuestPage"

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
        // Silica's desktop taskbar overlays a FullPortrait page. Exclude it
        // from the guest viewport, independently of the IME and status bar.
        anchors.bottomMargin: SafeZoneRect.insets.bottom
        clip: true
        // Some Aurora tablets report pixelRatio 1 even at 1200 px across.
        readonly property real gestureUnit: Math.max(Theme.pixelRatio,
                                                     Math.min(width, height) / 720)
        backSwipeScale: hostPage.status === PageStatus.Active && !hostPage.pickPending
                        && !startupPanel.visible && !textMenuOverlay.visible ? gestureUnit : 0
        onFilePickRequested: hostPage.pickFileForGuest(action, mime)
    }

    // Visual feedback only. AndroidSurface owns the entire touch sequence.
    Rectangle {
        id: backIndicator
        readonly property real progress: Math.abs(androidSurface.backSwipe.x)
        readonly property bool leftEdge: androidSurface.backSwipe.x > 0
        readonly property real inset: (progress - 0.75) * width
        z: 5
        visible: progress > 0
        width: 2 * Math.round(29 * androidSurface.gestureUnit)
        height: width
        radius: width / 2
        x: leftEdge ? inset : androidSurface.width - width - inset
        y: Math.max(0, Math.min(androidSurface.height - height, androidSurface.backSwipe.y - radius))
        rotation: leftEdge ? 0 : 180
        color: progress >= 1 ? "#122135" : "#26313c"
        opacity: progress >= 1 ? 1 : 0.72 + 0.2 * progress
        border.width: Math.max(2, Math.round(width / 32))
        border.color: progress >= 1 ? "#ffffff" : "#8495a8"
        Repeater {
            model: 2
            delegate: Rectangle {
                width: backIndicator.width * 0.36
                height: backIndicator.width * 0.085
                radius: height / 2
                anchors.centerIn: parent
                anchors.verticalCenterOffset: (index === 0 ? -1 : 1) * width * 0.32
                rotation: index === 0 ? -45 : 45
                color: "white"
            }
        }
    }

    onVisibleChanged: androidSurface.sendWindowVisibility(visible)

    Power.DisplayBlanking {
        preventBlanking: hostLink.keepScreenOn && hostPage.visible && androidSurface.hasFrame
                         && hostPage.status === PageStatus.Active
                         && Qt.application.state === Qt.ApplicationActive
    }

    // Fallback only: the guest keeps its selection and focus. A standalone
    // overlay avoids moving the full-screen surface or closing the keyboard.
    Item {
        id: textMenuOverlay
        anchors.fill: androidSurface
        z: 10
        visible: androidSurface.textMenuActions !== 0

        MouseArea {
            anchors.fill: parent
            onClicked: androidSurface.dismissTextMenu()
        }

        Rectangle {
            id: textMenu
            property real margin: Theme.paddingMedium
            readonly property point anchor: androidSurface.textMenuAnchor
            // Aurora intercepts touches near the top edge of the fullscreen
            // guest. Keep the menu (not just its labels) out of that zone.
            readonly property real topLimit: Math.max(margin, Math.min(2 * Theme.itemSizeSmall,
                                                                       parent.height - height - margin))
            width: Math.min(Theme.itemSizeHuge * 1.65, parent.width - 2 * margin)
            height: menuItems.height + 2 * Theme.paddingSmall
            x: Math.max(margin, Math.min(parent.width - width - margin, anchor.x - width / 2))
            y: Math.max(topLimit, Math.min(parent.height - height - margin,
                                           anchor.y >= topLimit + height + margin
                                           ? anchor.y - height - margin : anchor.y + margin))
            radius: Theme.paddingSmall
            color: "#26313c"
            border.color: "#607181"

            Column {
                id: menuItems
                anchors { left: parent.left; right: parent.right; top: parent.top; topMargin: Theme.paddingSmall }
                Repeater {
                    model: [qsTr("Copy"), qsTr("Cut"), qsTr("Paste"), qsTr("Select all")]
                    delegate: BackgroundItem {
                        width: menuItems.width
                        visible: (androidSurface.textMenuActions & (1 << index)) !== 0
                        height: visible ? Theme.itemSizeSmall : 0
                        onClicked: androidSurface.invokeTextMenuAction(index + 1)

                        Label {
                            anchors { left: parent.left; leftMargin: Theme.horizontalPageMargin; verticalCenter: parent.verticalCenter }
                            color: "#f2f5f7"
                            font.pixelSize: Theme.fontSizeSmall
                            text: modelData
                        }
                    }
                }
            }
        }
    }

    HostStartupPanel {
        id: startupPanel
        anchors.fill: androidSurface
        z: 20
        opacity: !androidSurface.hasFrame || startupPanel.failed ? 1.0 : 0.0
        visible: opacity > 0.0

        Behavior on opacity {
            NumberAnimation {
                duration: 250
                easing.type: Easing.InOutQuad
            }
        }
    }

}
