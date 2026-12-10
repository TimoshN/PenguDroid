/*
 * Cover: application name and the current packaging status.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0

CoverBackground {
    Label {
        id: title
        anchors.top: parent.top
        anchors.topMargin: Theme.paddingLarge
        anchors.left: parent.left
        anchors.leftMargin: Theme.paddingLarge
        width: parent.width - 2 * Theme.paddingLarge
        wrapMode: Text.Wrap
        text: qsTr("PenguDroid Packager")
        color: Theme.highlightColor
    }
    Label {
        anchors.top: title.bottom
        anchors.topMargin: Theme.paddingSmall
        anchors.left: title.left
        width: title.width
        wrapMode: Text.Wrap
        text: packager.busy ? packager.statusText : qsTr("APK → RPM для Aurora OS")
        font.pixelSize: Theme.fontSizeSmall
        color: Theme.secondaryColor
    }
}
