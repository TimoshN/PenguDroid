import QtQuick 2.2
import Sailfish.Silica 1.0
import PenguDroid.QtHost 1.0

Page {
    id: page
    property var selectionTarget
    property bool review: false
    property bool front: false
    property string errorText: ""
    allowedOrientations: Orientation.Portrait

    function updateCamera() {
        if (review || status !== PageStatus.Active || Qt.application.state !== Qt.ApplicationActive) {
            if (!review)
                camera.stop()
            return
        }
        errorText = ""
        if (!camera.start(front))
            errorText = qsTr("Could not open the camera")
        else
            startupTimeout.restart()
    }

    onStatusChanged: updateCamera()
    Connections {
        target: Qt.application
        onStateChanged: page.updateCamera()
    }
    Timer {
        id: startupTimeout
        interval: 6000
        onTriggered: {
            if (page.status === PageStatus.Active && !page.review && !camera.ready) {
                page.errorText = qsTr("No picture from the camera")
                camera.stop()
            }
        }
    }

    Rectangle { anchors.fill: parent; color: "black" }
    GuestCamera {
        id: camera
        anchors.fill: parent
        anchors.bottomMargin: controls.height
        onPhotoFrozen: page.review = true
        onCameraError: {
            if (!page.review && page.status === PageStatus.Active) {
                startupTimeout.stop()
                page.errorText = qsTr("Camera disconnected")
                camera.stop()
            }
        }
    }
    Label {
        anchors.centerIn: camera
        width: Math.max(0, page.width - 2 * Theme.horizontalPageMargin)
        horizontalAlignment: Text.AlignHCenter
        wrapMode: Text.Wrap
        color: "white"
        text: page.errorText
        visible: text.length > 0
    }
    BusyIndicator {
        anchors.centerIn: camera
        size: BusyIndicatorSize.Large
        running: page.status === PageStatus.Active && !camera.ready && page.errorText === ""
    }
    Row {
        id: controls
        anchors.bottom: parent.bottom
        anchors.horizontalCenter: parent.horizontalCenter
        height: Theme.itemSizeExtraLarge
        spacing: Theme.paddingMedium
        Button {
            anchors.verticalCenter: parent.verticalCenter
            width: Math.min(Theme.buttonWidthSmall, (page.width - 2 * controls.spacing) / 3)
            text: qsTr("Cancel")
            onClicked: pageStack.pop()
        }
        Button {
            anchors.verticalCenter: parent.verticalCenter
            width: Math.min(Theme.buttonWidthSmall, (page.width - 2 * controls.spacing) / 3)
            text: page.review ? qsTr("Use photo") : qsTr("Take photo")
            enabled: camera.ready
            onClicked: {
                if (!page.review) {
                    page.review = camera.freeze()
                } else {
                    var path = camera.savePhoto()
                    if (path === "") {
                        page.errorText = qsTr("Could not save the photo")
                        return
                    }
                    page.selectionTarget.guestFilePicked(path)
                    pageStack.pop()
                }
            }
        }
        Button {
            anchors.verticalCenter: parent.verticalCenter
            width: Math.min(Theme.buttonWidthSmall, (page.width - 2 * controls.spacing) / 3)
            text: page.review ? qsTr("Retake") : qsTr("Switch")
            onClicked: {
                if (page.review)
                    page.review = false
                else
                    page.front = !page.front
                page.updateCamera()
            }
        }
    }
}
