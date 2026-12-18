/*
 * Build result: where the RPM is, its size and digest, signature status, and
 * the hand-over to the system installer.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Aurora.Controls 1.0

Page {
    id: page
    allowedOrientations: Orientation.All

    // The result object produced by `--tool build`.
    property var result: ({})

    function install() {
        // The system handler for application/x-rpm shows the installation
        // dialog; unsigned packages cannot be installed.
        if (page.result.rpmUrl && page.result.signed)
            Qt.openUrlExternally(page.result.rpmUrl)
    }

    // Hand the finished package to the installer as soon as the page is up.
    Timer {
        interval: 700
        running: true
        onTriggered: page.install()
    }

    AppBar {
        id: appBar
        headerText: qsTr("Пакет собран")
        subHeaderText: page.result.nevra || ""
    }

    SilicaFlickable {
        anchors.fill: parent
        anchors.topMargin: appBar.height + SafeZoneRect.insets.top
        anchors.leftMargin: SafeZoneRect.insets.left
        anchors.rightMargin: SafeZoneRect.insets.right
        anchors.bottomMargin: SafeZoneRect.insets.bottom
        contentHeight: column.height + Theme.paddingLarge

        VerticalScrollDecorator {}

        Column {
            id: column
            width: parent.width
            spacing: Theme.paddingMedium

            Item {
                width: parent.width
                height: Theme.paddingMedium
            }

            DetailItem {
                label: qsTr("Файл")
                value: page.result.rpmPath || ""
                alignment: Qt.AlignLeft
                forceValueBelow: true
            }
            DetailItem {
                label: qsTr("Размер")
                value: packager.fileSizeText(page.result.rpmSize || 0)
            }
            DetailItem {
                label: qsTr("Файлов в пакете")
                value: (page.result.fileCount || 0).toString()
            }
            DetailItem {
                label: qsTr("Иконка")
                value: page.result.iconSource || ""
                alignment: Qt.AlignLeft
                forceValueBelow: true
            }
            DetailItem {
                label: qsTr("SHA-256")
                value: page.result.sha256 || ""
                alignment: Qt.AlignLeft
                forceValueBelow: true
            }
            SectionHeader {
                text: page.result.signed ? qsTr("Подпись") : qsTr("Без подписи")
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: page.result.signed
                text: (page.result.signature || page.result.signOutput || "")
                wrapMode: Text.WrapAnywhere
                font.pixelSize: Theme.fontSizeTiny
                color: Theme.secondaryColor
            }
            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: !page.result.signed
                text: qsTr("Пакет не подписан, поэтому установить его на устройство нельзя.")
                wrapMode: Text.Wrap
                color: Theme.errorColor
            }
            Repeater {
                model: page.result.warnings || []
                Label {
                    x: Theme.horizontalPageMargin
                    width: parent.width - 2 * x
                    text: qsTr("Внимание: ") + modelData
                    wrapMode: Text.Wrap
                    color: Theme.highlightColor
                    font.pixelSize: Theme.fontSizeSmall
                }
            }

            Item {
                width: parent.width
                height: Theme.paddingMedium
            }

            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Установить")
                icon.source: "image://theme/icon-m-file-rpm"
                preferredWidth: Theme.buttonWidthLarge
                enabled: page.result.signed === true && (page.result.rpmUrl || "") !== ""
                onClicked: page.install()
            }
            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Готово")
                onClicked: pageStack.pop(pageStack.firstPage())
            }
        }
    }
}
