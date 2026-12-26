// SPDX-License-Identifier: Apache-2.0
import QtQuick 2.6
import ru.auroraos.WebView 1.0

// Render offscreen. Android owns the actual View, including clipping, order,
// transforms and input routing. Never put a browser overlay above a dialog.
Item {
    id: root
    property var pages: ({})
    property var cookieQuery: null
    property var cookieQueue: []
    property bool cookiesActive: false

    function reply(id, op, value, request) {
        webChannel.send(JSON.stringify({id:id, op:op, value:value, request:request}))
    }
    function nextCookieQuery() {
        if (cookieQuery || !cookieQueue.length) return
        cookiesActive = true
        cookieQuery = cookieQueue.shift()
        var q = cookieQuery
        cookieTimeout.restart()
        if (q.op === 'cookies') CookieManager.retrieveUrlCookies(q.url, true)
        else if (q.op === 'hasCookies') CookieManager.retrieveAllCookies()
        else if (q.op === 'clearCookies') CookieManager.deleteCookies('', '')
    }
    function finishCookie(op, value) {
        if (!cookieQuery || cookieQuery.op !== op) return
        cookieTimeout.stop()
        reply(0, 'cookie', value, cookieQuery.request)
        cookieQuery = null
        nextCookieQuery()
    }
    Timer {
        id: cookieTimeout
        interval: 400
        onTriggered: if (root.cookieQuery) root.finishCookie(root.cookieQuery.op, '')
    }
    Connections {
        // 5.1 needs late initialization of this singleton.
        target: root.cookiesActive ? CookieManager : null
        onUrlCookiesAvailable: {
            var pairs = []
            for (var i = 0; i < cookies.length; i++) pairs.push(cookies[i].name + '=' + cookies[i].value)
            root.finishCookie('cookies', pairs.join('; '))
        }
        onAllCookiesAvailable: root.finishCookie('hasCookies', String(cookies.length > 0))
        onCookiesDeleted: root.finishCookie('clearCookies', String(count > 0))
    }
    Connections {
        target: webChannel
        onCommand: {
            var msg = JSON.parse(json)
            if (msg.id === 0) {
                if (root.cookieQueue.length < 16) {
                    root.cookieQueue.push(msg)
                    root.nextCookieQuery()
                }
                return
            }
            if (!(msg.id > 0)) return
            var page = root.pages[msg.id]
            if (msg.op === 'create' && !page) {
                if (Object.keys(root.pages).length >= 4) {
                    root.reply(msg.id, 'error', 'Aurora WebView limit reached')
                    return
                }
                page = browser.createObject(root, {viewId:msg.id})
                if (page) root.pages[msg.id] = page
            } else if (page && msg.op === 'destroy') {
                delete root.pages[msg.id]
                webChannel.forget(msg.id)
                page.destroy()
            } else if (page) page.command(msg)
        }
    }
    Component {
        id: browser
        WebView {
            id: web
            property int viewId
            property bool attached: false
            property int unchanged: 0
            property var handler: null
            property bool loaded: false
            property bool scripts: false
            property bool images: true
            width: 1
            height: 1
            property int evaluations: 0
            property int requested: 0
            property int presented: 0
            onPresentedChanged: root.reply(viewId, 'present', null, presented)
            // The first browser in a newly launched helper is asynchronous.
            // In Aurora 5.1 setUrl() can be lost until the browser has an ID.
            property bool ready: false
            property var pending: []
            property int pendingChars: 0
            Component.onCompleted: if (webTrace) root.reply(viewId, 'trace')
            Timer {
                property int attempts: 0
                interval: 50
                running: !web.ready
                repeat: true
                onTriggered: {
                    if (web.id < 0) {
                        if (++attempts < 200) return
                        stop()
                        web.pending = []
                        root.reply(web.viewId, 'error', 'Aurora browser initialization timed out')
                        return
                    }
                    web.ready = true
                    web.addMessageListener('pengudroid.call')
                    var queue = web.pending
                    web.pending = []
                    web.pendingChars = 0
                    for (var i = 0; i < queue.length; ++i) web.command(queue[i])
                }
            }
            onRecvAsyncMessage: {
                if (scripts && name === 'pengudroid.call' && typeof arguments[1] === 'string'
                        && arguments[1].length <= 65536) root.reply(viewId, 'interface', arguments[1])
            }
            // Diagnostics must not include URLs, page text or JS payloads.
            onLoadStart: {
                console.log("aurora-webview: start id=" + viewId)
                root.reply(viewId, 'start')
            }
            onUrlChanged: root.reply(viewId, 'url', url)
            onTitleChanged: root.reply(viewId, 'title', title)
            onLoadingProgressChanged: root.reply(viewId, 'progress', Math.round(progress * 100))
            onLoadError: {
                console.log("aurora-webview: error id=" + viewId + " code=" + errorCode)
                root.reply(viewId, 'error', 'Aurora load error ' + errorCode)
            }
            onLoadFinished: {
                console.log("aurora-webview: finish id=" + viewId + " status=" + httpStatusCode)
                if (webTrace && web.scripts) diagnostics.restart()
                webChannel.send(JSON.stringify({id:viewId,op:'finish',
                    back: typeof web.canGoBack === 'function' && web.canGoBack(),
                    forward: typeof web.canGoForward === 'function' && web.canGoForward()}))
            }
            Timer {
                id: diagnostics
                interval: 2500
                onTriggered: {
                    if (!web.scripts) return
                    // Structure only. Do not fetch any text or document addresses.
                    web.runJavaScript("JSON.stringify([document.readyState==='complete'," +
                                      "!!document.body && document.body.childElementCount>0," +
                                      "document.scripts.length>0,window.innerWidth>1,window.innerHeight>1])",
                        function(v) {
                            if (/^\[(true|false)(,(true|false)){4}\]$/.test(v))
                                console.log("aurora-webview: dom id=" + web.viewId + " flags=" + v)
                        }, function() { console.log("aurora-webview: dom error id=" + web.viewId) })
                }
            }
            TouchInput { id: touch; enabled: true }
            KeyboardInput { enabled: true }
            LoadRequestExtension {
                enabled: true
                nativeSchemeHandling: false
                function beforeUrlLoad(url, userGesture, isRedirect) {
                    return /^(https?|data|about|blob)$/.test(url.scheme)
                }
            }
            JavaScriptString {
                id: bridge
                enabled: web.scripts
                injectionPoint: 'ON_MAIN_FRAME_DOCUMENT_AVAILABLE'
            }
            Timer {
                interval: web.unchanged < 5 ? 100 : 500
                running: ((web.loaded && web.attached) || web.requested !== web.presented)
                         && web.width > 1 && web.height > 1
                repeat: true
                onTriggered: webChannel.capture(web.viewId, web)
            }
            function bindings(msg) {
                // The page can call only the names explicitly exported by the
                // guest. Recheck annotations, arguments and generation in ART.
                if (!msg.bindings.length) return ''
                if (!handler) {
                    var component = Qt.createComponent("AuroraSync.qml")
                    if (component.status === Component.Ready) handler = component.createObject(web)
                }
                var list = msg.bindings.filter(function(m) { return !m[2] || !!web.handler })
                return '(function(methods,g){var api=Object.create(null);methods.forEach(function(m){' +
                    'var o=api[m[0]]||(api[m[0]]=Object.create(null));o[m[1]]=function(){' +
                    'var call=JSON.stringify([g,m[0],m[1],Array.prototype.slice.call(arguments)]);' +
                    'if(m[2])return JSON.parse(executeNative("androidCall",call))[0];' +
                    'sendAsyncMessage("pengudroid.call",call)' +
                    '}});Object.keys(api).forEach(function(k){Object.defineProperty(window,k,{value:api[k],configurable:true})})})(' +
                    JSON.stringify(list) + ',' + msg.generation + ');'
            }
            function command(m) {
                if (!ready && m.op !== 'size' && m.op !== 'visible') {
                    pendingChars += JSON.stringify(m).length
                    if (pending.length >= 128 || pendingChars > 8388608) {
                        root.reply(viewId, 'error', 'Aurora browser startup queue full')
                        return
                    }
                    pending.push(m)
                    return
                }
                unchanged = 0
                switch (m.op) {
                case 'settings':
                    scripts = m.js
                    images = m.images
                    if (m.ua) userAgent = m.ua
                    break
                case 'size':
                    width = Math.max(1, Math.min(4096, m.width))
                    height = Math.max(1, Math.min(4096, m.height))
                    dpr = Math.max(0.5, Math.min(6, m.density))
                    break
                case 'visible': attached = m.value; break
                case 'fence': requested = m.request; break
                case 'load':
                    // PreferenceManager is global to the application, not per
                    // view. Never enable scripting in another scriptless page.
                    for (var key in root.pages) {
                        var other = root.pages[key]
                        if (other !== web && other.loaded && other.scripts !== scripts) {
                            root.reply(viewId, 'error', 'Conflicting WebView JavaScript policies')
                            return
                        }
                    }
                    PreferenceManager.javascriptEnabled = scripts
                    PreferenceManager.imageLoadingEnabled = images
                    if (webTrace) console.log("aurora-webview: load id=" + viewId + " js=" + scripts + " bindings=" + m.bindings.length)
                    bridge.javascript = bindings(m)
                    loaded = true
                    if (typeof m.html === 'string') {
                        var base = /^https?:\/\//i.test(m.url) ? '<base href="' + m.url.replace(/&/g, '&amp;').replace(/"/g, '&quot;') + '">' : ''
                        web.loadHtml(base + m.html)
                    } else if (/^https?:\/\//i.test(m.url) || m.url === 'about:blank') web.url = m.url
                    else root.reply(viewId, 'error', 'Unsupported scheme')
                    break
                case 'eval':
                    if (!scripts) { root.reply(viewId, 'result', 'null', m.request); break }
                    // Use the browser's script API for statements as well as
                    // expressions. A page may disallow dynamic eval entirely.
                    var logResult = webTrace && ++evaluations <= 12
                    web.runJavaScript(m.script,
                        function(v) {
                            if (logResult) console.log("aurora-webview: evaluation id=" + web.viewId + " ok=true callback=" + m.result)
                            if (m.result) root.reply(web.viewId, 'result', JSON.stringify(v) || 'null', m.request)
                        }, function() {
                            if (logResult) console.log("aurora-webview: evaluation id=" + web.viewId + " ok=false callback=" + m.result)
                            if (m.result) root.reply(web.viewId, 'result', 'null', m.request)
                        })
                    break
                case 'reload': web.reload(); break
                case 'stopLoading': web.stopLoad(); break
                case 'goBack': if (typeof web.goBack === 'function') web.goBack(); break
                case 'goForward': if (typeof web.goForward === 'function') web.goForward(); break
                case 'touch':
                    var p = m.pointer + 1
                    if (m.action === 0 || m.action === 5) touch.touchPressed(p, m.x, m.y)
                    else if (m.action === 1 || m.action === 6) touch.touchReleased(p, m.x, m.y)
                    else if (m.action === 2) touch.touchMoved(p, m.x, m.y)
                    else if (m.action === 3) touch.touchCanceled(p, m.x, m.y)
                    break
                }
            }
        }
    }
}
