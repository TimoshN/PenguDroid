/*
 * System file picker for a guest's file-selection intent.
 *
 * HostPage reports the result when Silica selects a file, or cancels when
 * the stack returns to the guest with nothing selected.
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

    onSelectedContentPropertiesChanged: selectionTarget.reportPickerSelection(picker)
    onSelectedContentChanged: selectionTarget.reportPickerSelection(picker)
}
