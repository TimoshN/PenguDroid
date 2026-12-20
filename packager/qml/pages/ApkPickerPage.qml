/*
 * System file picker configured for APK files.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Pickers 1.0
import Sailfish.Silica 1.0

FilePickerPage {
    allowedOrientations: Orientation.All
    title: qsTr("Выбор APK или XAPK")
    nameFilters: ["*.apk", "*.xapk", "*.APK", "*.XAPK"]

    // The picker pops back to the application page right after the selection;
    // the analysis runs in the worker process and the configure page is pushed
    // when it finishes.
    onSelectedContentPropertiesChanged: handleSelection()
    onSelectedContentChanged: handleSelection()

    property string _started: ""

    function handleSelection() {
        if (!selectedContentProperties)
            return
        var props = selectedContentProperties
        var path = props.filePath || ""
        if (path === "" && selectedContent)
            path = decodeURIComponent(selectedContent.toString().replace(/^file:\/\//, ""))
        console.log("Selected APK:", path)
        if (path !== "" && path !== _started) {
            _started = path
            packager.analyze(path)
        }
    }
}
