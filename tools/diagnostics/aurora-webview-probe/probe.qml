import QtQuick 2.6
import ru.auroraos.WebView 1.0

Rectangle {
    id: scene
    width: 540
    height: 960
    color: "#222222"

    signal checkFrame()
    property string testUrl: ""
    property var handler: null
    // Only the inline local test page may call the arithmetic handler.
    WebView {
        id: web
        width: parent.width
        height: parent.height / 2
        property bool checked: false
        property bool replied: false
        onLoadFinished: {
            probe.note("loadFinished=" + httpStatusCode)
            if (!scene.testUrl) evaluate.restart()
        }
        onLoadError: probe.note("loadError=" + errorCode)
        onRecvAsyncMessage: {
            var payload = arguments[1]
            probe.note("recv " + name + " " + typeof payload + " " + JSON.stringify(payload))
            if (name !== "probe.request" || replied || typeof payload !== "string") return
            var request = JSON.parse(payload)
            if (request.value !== 41 || request.id !== 7) return
            replied = true
            var reply = JSON.stringify({value: request.value + 1, id: request.id})
            web.sendAsyncMessage("probe.answer", reply)
            // Control: invoke a known function with typed JSON, not arbitrary source.
            web.runJavaScript("window.acceptAnswer(" + reply + ")",
                              function(v) {probe.note("reply " + v)},
                              function(e) {probe.note("reply error " + e)})
        }
        TouchInput { id: touch }
        JavaScriptString {
            enabled: true
            injectionPoint: "ON_MAIN_FRAME_DOCUMENT_AVAILABLE"
            javascript: "window.injectedByQt = 37;"
            onSentForExecution: probe.note("injection sent")
        }
    }
    ShaderEffectSource {
        id: mirror
        objectName: "mirror"
        width: web.width
        height: web.height
        y: web.height
        textureSize: Qt.size(256, 256)
        sourceItem: web
        live: true
        MouseArea {
            anchors.fill: parent
            onPressed: {
                probe.note("press " + mouse.x + "," + mouse.y)
                touch.touchPressed(1, mouse.x * web.width / width, mouse.y * web.height / height)
            }
            onReleased: {
                probe.note("release " + mouse.x + "," + mouse.y)
                touch.touchReleased(1, mouse.x * web.width / width, mouse.y * web.height / height)
            }
            onCanceled: touch.touchCanceled(1, 0, 0)
        }
    }
    Connections {
        // Older engines may not have a global manager before the first page.
        target: scene.testUrl ? CookieManager : null
        onUrlCookiesAvailable: {
            var http = false
            var js = false
            for (var i = 0; i < cookies.length; i++) {
                if (cookies[i].name === "pd_http") http = true
                if (cookies[i].name === "pd_js") js = true
            }
            probe.note("cookie manager count=" + cookies.length + " httpOnly=" + http + " js=" + js)
        }
        onCookiesDeleted: probe.note("deleted=" + count)
    }
    Timer {
        interval: 800
        running: true
        onTriggered: {
            var syncType = Qt.createComponent("sync.qml")
            if (syncType.status === Component.Ready) scene.handler = syncType.createObject(web)
            probe.note("sync extension=" + !!scene.handler)
            web.addMessageListener("probe.touch")
            web.addMessageListener("probe.request")
            web.addMessageListener("probe.ack")
            web.addMessageListener("probe.object")
            web.addMessageListener("probe.native")
            web.addMessageListener("probe.page")
            web.loadHtml("<!doctype html><meta name='viewport' content='width=device-width'>" +
                         "<body style='background:#2156ad;color:white'>Pengu Web Probe" +
                         "<button style='position:fixed;inset:30%;background:transparent;border:0' id='tap'></button>" +
                         "<script>window.pageNumber=40;window.received=false;" +
                         "document.addEventListener('touchstart',function(e){sendAsyncMessage('probe.touch','start '+e.target.id)});" +
                         "document.getElementById('tap').onclick=function(e){document.body.style.background='#ecad13';" +
                         "sendAsyncMessage('probe.touch',JSON.stringify({trusted:e.isTrusted,x:e.clientX,y:e.clientY}));};" +
                         "window.recvAsyncMessage=function(n,d){sendAsyncMessage('probe.native',JSON.stringify([n,d]));};" +
                         "window.acceptAnswer=function(d){if(d.id!==7||d.value!==42)return 'bad';" +
                         "window.received=d;document.body.style.background='#14b86a';" +
                         "Promise.resolve().then(function(){sendAsyncMessage('probe.ack',JSON.stringify(d));});return 'ok';};" +
                         "setTimeout(function(){sendAsyncMessage('probe.page','inline');},250);" +
                         "</script></body>")
            fallback.start()
        }
    }
    Timer {
        id: evaluate
        interval: 300
        onTriggered: {
            if (web.checked) return
            web.runJavaScript("JSON.stringify({number:window.pageNumber+2,injected:window.injectedByQt," +
                              "send:typeof sendAsyncMessage,listen:typeof addMessageListener," +
                              "native:typeof executeNative,wasm:typeof WebAssembly,rtc:typeof RTCPeerConnection," +
                              "ws:typeof WebSocket,secure:isSecureContext,ua:navigator.userAgent})",
                              function(value) {
                                  probe.note("eval " + JSON.stringify(value))
                                  if (JSON.parse(value).number === 42) web.checked = true
                              }, function(e) { probe.note("eval error " + e) })
        }
    }
    Timer {
        id: fallback
        interval: 2200
        onTriggered: evaluate.restart()
    }
    Timer {
        id: releaseTap
        interval: 80
        onTriggered: probe.tap(mirror, false)
    }
    Timer {
        id: steps
        interval: 1000
        repeat: true
        running: true
        property int tick: 0
        onTriggered: {
            tick++
            if (tick === 3 || tick === 7 || tick === 11) {
                scene.checkFrame()
                probe.sample(scene)
                mirror.scheduleUpdate()
            }
            if (tick === 5 && scene.handler) {
                web.runJavaScript("JSON.stringify({sync:executeNative('probeSync','41')})",
                                  function(v) {probe.note("sync result " + v)},
                                  function(e) {probe.note("sync error " + e)})
            }
            if (tick === 8) {
                probe.tap(mirror, true)
                releaseTap.start()
            }
            if (tick === 12) {
                if (scene.handler) scene.handler.destroy()
                scene.testUrl = probe.cookieOrigin()
                if (scene.testUrl) web.url = scene.testUrl
            }
            if (!scene.testUrl) {
                if (tick >= 12) stop()
            } else if (tick === 15 || tick === 16 || tick === 19) {
                // Some versions emit no callback for an empty list. Verify
                // deletion independently with a second same-origin request.
                if (tick === 19)
                    web.runJavaScript("fetch(location.pathname+'/check');'recheck'",
                                      function(v) {probe.note("fetch " + v)},
                                      function(e) {probe.note("fetch error " + e)})
                probe.note("query includeHttpOnly=" + (tick !== 15) + " ok=" +
                           CookieManager.retrieveUrlCookies(scene.testUrl, tick !== 15))
                web.runJavaScript("JSON.stringify({js:document.cookie.includes('pd_js=client'),http:document.cookie.includes('pd_http=server')})",
                                  function(v) {probe.note("document cookie " + v)},
                                  function(e) {probe.note("cookie error " + e)})
            } else if (tick === 21) {
                // Independent web-platform control, after the native recheck.
                web.runJavaScript("fetch(location.pathname+'/expire').then(function(){" +
                                  "return fetch(location.pathname+'/after-expiry')});'expiry requested'",
                                  function(v) {probe.note(v)}, function(e) {probe.note("expiry error " + e)})
            } else if (tick === 17 || tick === 18) {
                probe.note("delete ok=" + CookieManager.deleteCookies(scene.testUrl, tick === 17 ? "pd_js" : "pd_http"))
            }
            if (tick === 4 || (tick === 8 && !web.replied)) {
                web.runJavaScript("document.body.style.background='#b042ac';" +
                                  "setTimeout(function(){var obj={value:window.pageNumber+1,id:7};" +
                                  "sendAsyncMessage('probe.object',obj);" +
                                  "sendAsyncMessage('probe.request',JSON.stringify(obj))},150);'scheduled'",
                                  function(v) {probe.note("schedule " + v)}, function(e) {probe.note("schedule error " + e)})
            }
            if (tick === 6 || tick === 10) {
                web.runJavaScript("JSON.stringify({received:window.received, color:document.body.style.backgroundColor})",
                                  function(v) {probe.note("state " + v)}, function(e) {probe.note("state error " + e)})
            }
        }
    }
}
