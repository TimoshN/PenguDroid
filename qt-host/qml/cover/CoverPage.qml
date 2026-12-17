/*
 * Task-switcher cover.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0

CoverBackground {
    Label {
        id: label
        anchors.centerIn: parent
        text: hostDisplayName
        horizontalAlignment: Text.AlignHCenter
    }

    CoverActionList {
        CoverAction {
            iconSource: "image://theme/icon-cover-main-settings"
            onTriggered: hostDiagnostics.requestInfo()
        }
    }
}
