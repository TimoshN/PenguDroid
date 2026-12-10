/*
 * Page stack helper: Silica refuses push()/replace() while a transition is
 * still running ("cannot push while transition is in progress"), e.g. when the
 * file picker pops back and the analysis has already finished. This timer
 * retries until the stack is idle.
 *
 * The stack is passed by the caller: `pageStack` is a context property of the
 * page, not a property of the Page object.
 *
 * Copyright (c) 2026 PenguDroid contributors, Apache-2.0.
 */
import QtQuick 2.0

Timer {
    id: timer

    property var stack
    property url target
    property var properties: ({})
    property bool replacing: false
    property int retries: 0

    function push(pageStack, url, props) {
        stack = pageStack
        target = url
        properties = props || ({})
        replacing = false
        retries = 0
        restart()
    }

    function replace(pageStack, url, props) {
        stack = pageStack
        target = url
        properties = props || ({})
        replacing = true
        retries = 0
        restart()
    }

    interval: 100
    onTriggered: {
        if (!stack)
            return
        if (stack.busy && retries < 50) {
            retries++
            restart()
            return
        }
        if (replacing)
            stack.replace(target, properties)
        else
            stack.push(target, properties)
    }
}
