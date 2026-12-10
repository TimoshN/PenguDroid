/*
 * System file picker for a guest's file-selection intent.
 *
 * Pushed above HostPage with the guest's MIME type as the name filter. The
 * Silica picker pops itself right after a selection and sets
 * `selectedContentProperties`; a dismissal is detected when the page becomes
 * inactive without one. Either way the outcome is reported exactly once to
 * the HostPage that asked — an empty path means cancelled.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Sailfish.Pickers 1.0

FilePickerPage {
    id: picker

    title: qsTr("Выбор файла")

    property var selectionTarget
    property bool _reported: false
    // A freshly pushed page is `Inactive` before it becomes `Active`; only
    // leaving an already-shown page counts as a cancellation.
    property bool _shown: false

    // The Silica picker only understands suffix globs. An empty or wildcard
    // MIME type accepts everything; a concrete type maps to its usual suffix.
    nameFilters: {
        var mime = selectionTarget && selectionTarget.pickMime ? selectionTarget.pickMime : ""
        var type = mime.split(";")[0].trim()
        if (type === "" || type === "*/*" || type.slice(-2) === "/*")
            return ["*"]
        var known = {
            "image/png": ["*.png"], "image/jpeg": ["*.jpg", "*.jpeg"],
            "image/gif": ["*.gif"], "image/webp": ["*.webp"],
            "audio/mpeg": ["*.mp3"], "audio/mp4": ["*.m4a"],
            "video/mp4": ["*.mp4"], "video/webm": ["*.webm"],
            "application/pdf": ["*.pdf"], "application/zip": ["*.zip"],
            "text/plain": ["*.txt"], "text/csv": ["*.csv"],
            "application/vnd.android.package-archive": ["*.apk"]
        }
        return known[type] || ["*"]
    }

    onSelectedContentPropertiesChanged: reportPath()

    // Leaving without a selection is a cancellation. The push transition
    // itself passes through `Inactive`, so wait until the page was shown.
    onStatusChanged: {
        if (status === PageStatus.Active)
            _shown = true
        else if (status === PageStatus.Inactive && _shown && !_reported)
            report("")
    }

    onSelectedContentChanged: reportPath()

    function reportPath() {
        if (!selectedContentProperties || _reported)
            return
        var props = selectedContentProperties
        var path = props.filePath || ""
        if (path === "" && selectedContent)
            path = decodeURIComponent(selectedContent.toString().replace(/^file:\/\//, ""))
        if (path !== "")
            report(path)
    }

    function report(path) {
        if (_reported)
            return
        _reported = true
        if (selectionTarget)
            selectionTarget.guestFilePicked(path)
        console.log("Guest file pick:", path === "" ? "cancelled" : path)
    }
}
