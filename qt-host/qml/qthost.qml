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

    // Full-screen content with the system status bar kept on top: the clock
    // and indicators stay visible while the Android surface still occupies
    // the whole display underneath. Android lays its own content out from
    // the guest's window insets, which the host publishes from the real
    // statusbar/cutout heights, so nothing else may reserve space for it.
    displayMode: ApplicationDisplayMode.FullPortrait
    statusbarForceVisible: true
}
