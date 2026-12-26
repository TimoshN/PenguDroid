// SPDX-License-Identifier: Apache-2.0
import QtQuick 2.6
import ru.auroraos.WebView 1.0

// 5.2 extension, deliberately separate so 5.1 can still load the browser.
JavaScriptHandler {
    enabled: true
    function androidCall(data) {
        if (!parent || !parent.scripts || typeof data !== 'string') return '[null]'
        return webChannel.call(parent.viewId, data)
    }
}
