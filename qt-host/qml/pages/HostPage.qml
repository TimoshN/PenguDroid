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
        onFilePickRequested: hostPage.pickFileForGuest(action, mime)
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

    // Silica loading placeholder. It is above the scene-graph surface from
    // the moment QML is constructed, while the daemon/ART are still starting,
    // and fades out only after the first guest frame reaches the item.
    Rectangle {
        id: loadingPlaceholder
        anchors.fill: androidSurface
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
                visible: !cameraProbe.offered && !cameraProbe.measuring
                running: loadingPlaceholder.visible && visible
                size: BusyIndicatorSize.Large
            }

            Column {
                width: parent.width
                spacing: Theme.paddingMedium
                visible: cameraProbe.offered || cameraProbe.measuring

                Label {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    wrapMode: Text.Wrap
                    color: "#f2f5f7"
                    text: cameraProbe.measuring
                          ? qsTr("Идёт тест фронтальной камеры. После теста приложение запустится автоматически.")
                          : qsTr("Проверить частоту кадров фронтальной камеры до запуска приложения? 10 секунд, без сохранения кадров и без микрофона.")
                }
                Button {
                    anchors.horizontalCenter: parent.horizontalCenter
                    visible: cameraProbe.offered
                    text: qsTr("Начать тест")
                    onClicked: cameraProbe.choose(true)
                }
                Button {
                    anchors.horizontalCenter: parent.horizontalCenter
                    text: cameraProbe.measuring ? qsTr("Остановить") : qsTr("Пропустить")
                    onClicked: cameraProbe.measuring ? cameraProbe.cancel() : cameraProbe.choose(false)
                }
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
                visible: !cameraProbe.offered && !cameraProbe.measuring
                text: loadingPlaceholder.milestone
                      ? loadingPlaceholder.milestone[3]
                      : (androidSurface.status || qsTr("Starting the Android runtime…"))
            }
        }
    }

}
