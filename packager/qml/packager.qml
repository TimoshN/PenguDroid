/*
 * PenguDroid Packager entry point.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Nemo.KeepAlive 1.2 as Power
import "pages"

ApplicationWindow {
    id: window

    // Follow the worker across page transitions, including AOT and signing.
    Power.KeepAlive { enabled: packager.building }
    Power.DisplayBlanking { preventBlanking: packager.building }

    initialPage: Component { MainPage { } }
    cover: Qt.resolvedUrl("cover/CoverPage.qml")
    allowedOrientations: Orientation.All
}
