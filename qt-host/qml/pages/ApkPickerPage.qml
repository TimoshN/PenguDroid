/*
 * System file picker configured for APK files.
 *
 * The FilePickerPage automatically pops back to HostPage after a selection.
 * selectionTarget is the persistent HostPage stored below it in pageStack.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Pickers 1.0

FilePickerPage {
    id: picker

    title: qsTr("Выбор APK")
    nameFilters: ["*.apk"]

    property var selectionTarget
    property string _selected: ""

    function handleSelection() {
        if (!selectedContentProperties)
            return
        var props = selectedContentProperties
        var path = props.filePath || ""
        if (path === "" && selectedContent)
            path = decodeURIComponent(selectedContent.toString().replace(/^file:\/\//, ""))
        if (path !== "" && path !== _selected) {
            _selected = path
            if (selectionTarget)
                selectionTarget.selectedFile = path
            console.log("Qt host selected APK:", path)
        }
    }

    onSelectedContentPropertiesChanged: handleSelection()
    onSelectedContentChanged: handleSelection()
}
