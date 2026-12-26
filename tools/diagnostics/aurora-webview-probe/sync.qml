import QtQuick 2.6
import ru.auroraos.WebView 1.0

// Only loaded if this WebView version exposes JavaScriptHandler.
JavaScriptHandler {
    enabled: true
    function probeSync(data) {
        return probe.addOne(Number(data))
    }
}
