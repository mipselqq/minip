import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

ColumnLayout {
    id: page
    objectName: "speedtestPage"

    property bool foreground: false
    readonly property bool engaged: operation > 0 || pendingRequest > 0
    readonly property bool cancelling: cancelOnAcceptance || cancelRequest > 0
    property int pendingRequest: 0
    property int cancelRequest: 0
    property bool cancelOnAcceptance: false
    property var operation: 0
    property var latestOperation: 0
    property var generation
    property int total: 0
    property var status: null
    property real elapsed: 0
    property bool deep: false
    property bool byConnectionTime: false
    readonly property var presented: foreground && visible && !pendingRequest ? status : null
    readonly property real minimumContentHeight: titleRow.implicitHeight + coverageRow.implicitHeight
        + lineMetrics.height * 4 + spacing * 5

    signal problem(string text)
    signal focusPage()

    function start(profiles, byConnectionTime) {
        const request = backend.request("speedtest", {profiles: profiles, by_connection_time: byConnectionTime})
        if (request) {
            cancelOnAcceptance = false
            pendingRequest = request
            focusPage()
        }
    }

    function cancel() {
        if (cancelling) return
        if (pendingRequest) {
            cancelOnAcceptance = true
        } else if (operation) {
            cancelRequest = backend.request("cancel", {operation: operation})
        }
    }

    function reply(id, ok, data) {
        if (id === pendingRequest) {
            const cancelNewRun = cancelOnAcceptance
            pendingRequest = 0
            cancelOnAcceptance = false
            if (ok && cancelNewRun && data?.operation === operation && operation > 0) cancel()
        }
        if (id === cancelRequest && !ok) cancelRequest = 0
    }

    function tracks(event) {
        return operation > 0 && event.operation === operation
            && (event.network_generation === undefined || event.network_generation === generation)
    }

    function observe(event) {
        if (event.phase === "scanning") {
            const currentNetwork = backend.connection.network?.generation
            if (event.operation <= latestOperation
                    || (currentNetwork !== undefined && event.network_generation !== currentNetwork))
                return true
            latestOperation = event.operation
            generation = event.network_generation
            total = event.total || 0
            status = null
            elapsed = 0
            deep = !!event.deep
            byConnectionTime = !!event.by_connection_time
            cancelRequest = 0
            operation = event.operation
            if (!pendingRequest) focusPage()
            return true
        }
        if (!["completed", "cancelled", "failed"].includes(event.phase))
            return false
        if (tracks(event)) {
            if (event.phase === "failed")
                problem(qsTr("Speedtest · %1").arg(desktop.explain(event.failure || {}) || qsTr("Operation failed")))
            clearRun()
            return true
        }
        return event.network_generation !== undefined || event.operation === latestOperation
    }

    function update(event) {
        if (tracks(event) && event.network_generation === generation && event.elapsed_ms >= elapsed) {
            status = event.metrics
            elapsed = event.elapsed_ms
        }
    }

    function clearRun() {
        operation = 0
        total = 0
        status = null
        cancelRequest = 0
    }

    function lost() {
        pendingRequest = 0
        cancelOnAcceptance = false
        clearRun()
        latestOperation = 0
    }

    function duration(ms) {
        return ms % 1000 ? qsTr("%1 ms").arg(ms) : qsTr("%1 s").arg(ms / 1000)
    }

    function bytes(value) {
        return qsTr("%1 B").arg(Number(value).toLocaleString(Qt.locale(), 'f', 0))
    }

    function phaseText() {
        if (cancelling) return qsTr("Cancelling speedtest…")
        if (pendingRequest || engaged && !presented) return qsTr("Preparing speedtest…")
        switch (presented?.phase) {
        case "connection_time": return qsTr("Measuring connection time")
        case "download": return qsTr("Measuring download speed")
        case "confirming": return qsTr("Rechecking finalists")
        case "finished": return qsTr("Publishing results…")
        case "failed": return qsTr("Finishing after an error…")
        default: return engaged ? qsTr("Preparing speedtest…") : qsTr("No speedtest is running.")
        }
    }

    function headerLimits(metrics) {
        const first = metrics.min_header_ms
        const last = metrics.max_header_ms
        if (first === null || first === undefined) return qsTr("—")
        return first === last ? duration(first) : qsTr("%1–%2").arg(duration(first)).arg(duration(last))
    }

    component Detail: Label {
        property string tip: text
        Layout.fillWidth: true
        Layout.preferredHeight: lineMetrics.height
        elide: Text.ElideRight
        textFormat: Text.PlainText
        ToolTip.visible: text !== "" && (truncated || tip !== text) && hover.hovered
        ToolTip.text: tip
        HoverHandler { id: hover }
    }

    FontMetrics { id: lineMetrics; font: phaseLabel.font }
    spacing: 4

    RowLayout {
        id: titleRow
        Layout.fillWidth: true

        Label {
            id: phaseLabel
            objectName: "speedtestPhase"
            Layout.fillWidth: true
            elide: Text.ElideRight
            text: page.phaseText()
        }
        ToolButton {
            objectName: "cancelSpeedtest"
            text: qsTr("Cancel")
            visible: page.engaged
            enabled: backend.ready && !page.cancelling
            onClicked: page.cancel()
        }
    }

    RowLayout {
        id: coverageRow
        Layout.fillWidth: true
        visible: page.engaged && page.foreground

        ProgressBar {
            Layout.fillWidth: true
            indeterminate: coverageRow.visible && (!page.presented || page.total <= 0)
            to: page.total || 1
            value: page.presented ? page.presented.confirmed + page.presented.failed : 0
            Accessible.name: qsTr("Profiles confirmed or failed")
        }
        Label {
            objectName: "speedtestCounts"
            Layout.maximumWidth: coverageRow.width * 0.8
            elide: Text.ElideRight
            visible: !!page.presented
            text: page.presented ? qsTr("%1 / %2 · %3 confirmed · %4 failed")
                .arg(page.presented.confirmed + page.presented.failed).arg(page.total)
                .arg(page.presented.confirmed).arg(page.presented.failed) : ""
        }
    }

    Detail {
        objectName: "speedtestRun"
        text: page.presented ? qsTr("%1 · %2 · %3 elapsed · %4 attempted · %5 deferred")
            .arg(page.deep ? qsTr("Deep Scan") : qsTr("Fast Scan"))
            .arg(page.byConnectionTime ? qsTr("Connection Time first") : qsTr("Download first"))
            .arg(page.duration(Math.floor(page.elapsed / 1000) * 1000))
            .arg(page.presented.attempted).arg(page.presented.deferred_pending) : ""
        tip: text + "\n" + qsTr("Scans run until the selection is complete or the run is interrupted. Individual requests have time limits.")
    }

    Detail {
        objectName: "speedtestLimits"
        text: page.presented ? qsTr("Core readiness %1 · GET headers %2 · Body %3")
            .arg(page.duration(page.presented.listener_readiness_ms))
            .arg(page.headerLimits(page.presented)).arg(page.duration(page.presented.body_ms)) : ""
        tip: page.presented ? qsTr("Listener checks are limited to %1 each after the core launches. Header limits reflect requests currently waiting for a response. The body limit starts after the headers arrive.")
            .arg(page.duration(page.presented.listener_check_ms)) : ""
    }

    Detail {
        objectName: "speedtestProbes"
        text: page.presented ? qsTr("Connection probes %1 / %2 active · %3 started · %4 succeeded · %5 timed out · %6 cancelled")
            .arg(page.presented.connection_in_flight).arg(page.presented.connection_window)
            .arg(page.presented.connection_started).arg(page.presented.connection_succeeded)
            .arg(page.presented.connection_timeouts).arg(page.presented.connection_cancelled) : ""
    }

    Detail {
        objectName: "speedtestDownloads"
        text: page.presented ? qsTr("%1 download requests · %2 retries · %3 payload")
            .arg(page.presented.download_requests).arg(page.presented.retries)
            .arg(page.bytes(page.presented.payload_bytes)) : ""
    }
    Item { Layout.fillHeight: true }
}
