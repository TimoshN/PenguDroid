/* Copyright (c) 2026 PenguDroid contributors, Apache-2.0. */
import QtQuick 2.0
import Sailfish.Pickers 1.0

ImagePickerPage {
    id: picker
    property var selectionTarget

    onSelectedContentPropertiesChanged: selectionTarget.reportPickerSelection(picker)
    onSelectedContentChanged: selectionTarget.reportPickerSelection(picker)
}
