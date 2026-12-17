/*
 * The common log-export and close controls for Qt host diagnostic screens.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0

Column {
    spacing: Theme.paddingMedium

    Button {
        anchors.horizontalCenter: parent.horizontalCenter
        text: qsTr("Сохранить журнал")
        onClicked: hostDiagnostics.saveLogs()
    }
    Label {
        width: parent.width
        visible: text.length > 0
        text: hostDiagnostics.saveError || (hostDiagnostics.savedPath
              ? qsTr("Журнал сохранён: %1").arg(hostDiagnostics.savedPath) : "")
        textFormat: Text.PlainText
        wrapMode: Text.WrapAnywhere
        font.pixelSize: Theme.fontSizeSmall
        color: hostDiagnostics.saveError ? Theme.errorColor : Theme.secondaryColor
    }
    Button {
        anchors.horizontalCenter: parent.horizontalCenter
        text: qsTr("Закрыть приложение")
        onClicked: hostDiagnostics.closeApplication()
    }
}
