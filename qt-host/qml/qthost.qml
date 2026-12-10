/*
 * PenguDroid Qt host entry point.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import "pages"

ApplicationWindow {
    id: window

    initialPage: Component { HostPage { } }
    cover: Qt.resolvedUrl("cover/CoverPage.qml")
    allowedOrientations: Orientation.All

    // Fill the whole display, status bar included. Android lays its own
    // content out from the guest's window insets, which the host publishes
    // from the real statusbar/cutout heights, so the Silica status bar must
    // not reserve space on top of that.
    displayMode: ApplicationDisplayMode.FillScreen
}
