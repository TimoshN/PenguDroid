/*
 * PenguDroid Qt host entry point.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0
import Sailfish.Silica 1.0
import Nemo.Configuration 1.0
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

    Connections {
        target: hostDiagnostics
        onInfoRequested: {
            var current = window.pageStack.currentPage
            if (current && current.objectName === "pengudroidLaunchSettingsPage")
                return
            if (current && current.objectName === "pengudroidLogsPage")
                window.pageStack.pop()
            else if (!current || current.objectName !== "pengudroidInfoPage")
                window.pageStack.push(Qt.resolvedUrl("pages/HostInfoPage.qml"))
        }
    }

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

    // FullPortrait does not follow the Display settings switch automatically.
    // Only the active guest page honors the Android status bar request. Host
    // pages (settings, pickers, crash UI) keep the user's Aurora preference.
    ConfigurationValue {
        id: statusbarAsInset
        key: "/desktop/sailfish/silica/statusbar/statusbarAsInset"
        defaultValue: true
    }
    ConfigurationValue {
        id: statusbarVisible
        key: "/desktop/sailfish/silica/statusbar/visible"
        defaultValue: true
    }
    displayMode: ApplicationDisplayMode.FullPortrait
    readonly property bool guestHidesStatusBar: hostLink.guestStatusBarHidden
        && Qt.application.state === Qt.ApplicationActive
        && !!pageStack.currentPage && pageStack.currentPage.objectName === "pengudroidGuestPage"
        && hostDiagnostics.error.length === 0
    statusbarForceVisible: statusbarAsInset.value && statusbarVisible.value && !guestHidesStatusBar

    // The Android surface must keep the full display size when the keyboard
    // opens: the guest lays its own content out from its IME insets, so a
    // Silica-side resize would shrink the surface (2460 -> 1542 px), scale
    // every touch and re-layout the app twice. The keyboard overlays instead.
    _resizeContent: false
}
