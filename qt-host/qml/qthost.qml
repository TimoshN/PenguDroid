/*
 * PenguDroid Qt host entry point.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Nemo.KeepAlive 1.2 as Power
import "pages"

ApplicationWindow {
    id: window

    readonly property int guestStatusHeight: Theme.statusbarHeight
    readonly property bool tabletDisplay: Screen.sizeCategory >= Screen.Large
    readonly property bool rotatingGuest: tabletDisplay && hostOrientation === "All"
    initialPage: Component {
        HostPage {
            allowedOrientations: window.rotatingGuest ? Orientation.All
                                 : window.tabletDisplay && hostOrientation === "Landscape"
                                   ? Orientation.LandscapeMask : Orientation.Portrait
        }
    }
    cover: Qt.resolvedUrl("cover/CoverPage.qml")

    // Partial WakeLock is independent of window focus and never asks to
    // light up the display. The QML object releases it with the host.
    Power.KeepAlive { enabled: hostLink.partialWakeLock }

    Connections {
        target: hostLink
        onOpenWebUrlRequested: {
            if (!Qt.openUrlExternally(url))
                console.warn("Could not open the guest's web link in the system browser")
        }
    }
    allowedOrientations: Orientation.All

    // Full-screen content with the system status bar kept on top: the clock
    // and indicators stay visible while the Android surface still occupies
    // the whole display underneath. Android lays its own content out from
    // the guest's window insets, which the host publishes from the real
    // statusbar/cutout heights, so nothing else may reserve space for it.
    displayMode: ApplicationDisplayMode.FullPortrait
    statusbarForceVisible: true

    // The Android surface must keep the full display size when the keyboard
    // opens: the guest lays its own content out from its IME insets, so a
    // Silica-side resize would shrink the surface (2460 -> 1542 px), scale
    // every touch and re-layout the app twice. The keyboard overlays instead.
    _resizeContent: false
}
