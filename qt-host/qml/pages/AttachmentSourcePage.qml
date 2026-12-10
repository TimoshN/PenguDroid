/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
import QtQuick 2.0
import Sailfish.Silica 1.0

Page {
    id: sourcePage
    property var selectionTarget

    Column {
        y: Theme.itemSizeExtraSmall
        width: parent.width
        spacing: Theme.paddingLarge

        PageHeader { title: qsTr("Выбор вложения") }

        Button {
            anchors.horizontalCenter: parent.horizontalCenter
            text: qsTr("Фотографии")
            onClicked: pageStack.replace(Qt.resolvedUrl("GuestImagePickerPage.qml"),
                                         { "selectionTarget": sourcePage.selectionTarget })
        }
        Button {
            anchors.horizontalCenter: parent.horizontalCenter
            text: qsTr("Файлы")
            onClicked: pageStack.replace(Qt.resolvedUrl("GuestFilePickerPage.qml"),
                                         { "selectionTarget": sourcePage.selectionTarget })
        }
    }
}
