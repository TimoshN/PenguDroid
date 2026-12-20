/*
 * Start page: choose an APK with the system file picker.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Sailfish.Pickers 1.0
import Aurora.Controls 1.0

Page {
    id: page
    allowedOrientations: Orientation.All

    // The file picker may still be popping back when the analysis finishes.
    StackPusher {
        id: pusher
    }

    // Both cold launch and OpenURI on a running instance land here. Wait
    // for the active job and Silica transitions before leaving the old form.
    Timer {
        interval: 100
        repeat: true
        running: packageOpen.pending && !packager.busy
        onTriggered: {
            if (pageStack.busy || !pageStack.currentPage || pusher.running)
                return
            if (pageStack.currentPage !== page) {
                pageStack.pop(page)
                return
            }
            if (page.status !== PageStatus.Active)
                return
            var path = packageOpen.takePath()
            if (!path || !packager.templateReady) {
                pusher.push(pageStack, Qt.resolvedUrl("ErrorPage.qml"), {
                    message: !path ? qsTr("Выберите доступный локальный файл APK или XAPK.")
                                   : qsTr("Файлы среды PenguDroid не найдены. Переустановите PenguDroid Packager.")
                })
                return
            }
            packager.analyze(path)
        }
    }

    Connections {
        target: packager
        onAnalysisReady: {
            if (packageOpen.pending)
                return
            if (packager.analysis && packager.analysis.ok === true) {
                pusher.push(pageStack, Qt.resolvedUrl("ConfigurePage.qml"), { analysis: packager.analysis })
            } else {
                pusher.push(pageStack, Qt.resolvedUrl("ErrorPage.qml"),
                            { message: (packager.analysis && packager.analysis.error) || qsTr("Не удалось прочитать APK") })
            }
        }
        onFailed: {
            if (!packageOpen.pending)
                pusher.push(pageStack, Qt.resolvedUrl("ErrorPage.qml"), { message: packager.lastError })
        }
    }

    AppBar {
        id: appBar
        headerText: qsTr("PenguDroid Packager")
        subHeaderText: qsTr("APK / XAPK → RPM для Aurora OS")
        AppBarSpacer {}
        AppBarButton {
            icon.source: "image://theme/icon-m-about"
            text: qsTr("О приложении")
            onClicked: pageStack.push(Qt.resolvedUrl("AboutPage.qml"))
        }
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
            spacing: Theme.paddingLarge

            Item {
                width: parent.width
                height: Theme.paddingLarge
            }

            Image {
                anchors.horizontalCenter: parent.horizontalCenter
                width: Theme.itemSizeExtraLarge * (page.isLandscape ? 1 : 2)
                height: width
                sourceSize.width: width
                sourceSize.height: height
                source: "../images/app-icon.png"
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                text: qsTr("Выберите APK или XAPK Android-приложения. PenguDroid Packager соберёт из него установочный пакет (RPM) для ОС Аврора со средой запуска Android-приложений и откроет его для установки.")
                wrapMode: Text.Wrap
                horizontalAlignment: Text.AlignHCenter
                color: Theme.secondaryColor
            }

            Button {
                anchors.horizontalCenter: parent.horizontalCenter
                text: qsTr("Выбрать APK или XAPK")
                icon.source: "image://theme/icon-m-file-apk"
                preferredWidth: Theme.buttonWidthLarge
                enabled: !packager.busy && packager.templateReady
                onClicked: pageStack.push(Qt.resolvedUrl("ApkPickerPage.qml"))
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: !packager.templateReady
                text: qsTr("Файлы среды PenguDroid не найдены — упаковка недоступна. Переустановите PenguDroid Packager.")
                wrapMode: Text.Wrap
                horizontalAlignment: Text.AlignHCenter
                color: Theme.errorColor
                font.pixelSize: Theme.fontSizeSmall
            }

            Label {
                x: Theme.horizontalPageMargin
                width: parent.width - 2 * x
                visible: packager.templateReady
                text: qsTr("Готовые пакеты сохраняются в «Документы/PenguDroid/<Android-пакет>/».")
                wrapMode: Text.Wrap
                horizontalAlignment: Text.AlignHCenter
                color: Theme.secondaryColor
                font.pixelSize: Theme.fontSizeSmall
            }

            BusyIndicator {
                visible: packager.busy
                running: visible
                anchors.horizontalCenter: parent.horizontalCenter
                size: BusyIndicatorSize.Large
            }

            Label {
                visible: packager.busy
                anchors.horizontalCenter: parent.horizontalCenter
                text: packager.statusText
                color: Theme.secondaryColor
                font.pixelSize: Theme.fontSizeSmall
            }
        }
    }
}
