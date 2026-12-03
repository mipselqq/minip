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
    readonly property int settled: presented ? presented.confirmed + presented.failed : 0
    readonly property real minimumContentHeight: titleRow.implicitHeight
        + (engaged ? coverageBar.implicitHeight + spacing : 0)
        + (presented ? coverageSummary.implicitHeight + 3 * lineMetrics.height + 2 * spacing : 0)

    onOperationChanged: if (metricsView) metricsView.contentY = 0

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

    component DetailLabel: Label {
        property string tip: text
        elide: Text.ElideRight
        textFormat: Text.PlainText
        ToolTip.visible: text !== "" && (truncated || tip !== text) && hover.hovered
        ToolTip.text: tip
        HoverHandler { id: hover }
    }

    component Metric: RowLayout {
        id: metric
        required property string label
        property alias text: valueLabel.text
        property string explanation: ""
        Layout.fillWidth: true
        spacing: 8

        DetailLabel {
            Layout.fillWidth: true
            text: metric.label
        }
        DetailLabel {
            id: valueLabel
            Layout.maximumWidth: metric.width * 0.62
            horizontalAlignment: Text.AlignRight
            tip: metric.explanation ? text + "\n" + metric.explanation : text
        }
    }

    component Section: GroupBox {
        default property alias metrics: fields.data
        Layout.fillWidth: true
        Layout.alignment: Qt.AlignTop
        contentItem: ColumnLayout {
            id: fields
            spacing: 2
        }
    }

    FontMetrics { id: lineMetrics; font: phaseLabel.font }
    spacing: 4

    RowLayout {
        id: titleRow
        Layout.fillWidth: true

        DetailLabel {
            id: phaseLabel
            objectName: "speedtestPhase"
            Layout.fillWidth: true
            font.bold: true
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

    ProgressBar {
        id: coverageBar
        Layout.fillWidth: true
        visible: page.engaged && page.foreground
        indeterminate: visible && (!page.presented || page.total <= 0)
        to: page.total || 1
        value: page.settled
        Accessible.name: qsTr("Profiles confirmed or failed")
    }

    DetailLabel {
        id: coverageSummary
        objectName: "speedtestCounts"
        Layout.fillWidth: true
        visible: !!page.presented
        text: {
            if (!page.presented) return ""
            const confirmed = page.presented.confirmed
            const failed = page.presented.failed
            return page.total > 0
                ? qsTr("%1 of %2 profiles completed (%3 confirmed, %4 failed)")
                    .arg(page.settled).arg(page.total).arg(confirmed).arg(failed)
                : qsTr("Profiles completed (%1 confirmed, %2 failed)").arg(confirmed).arg(failed)
        }
    }

    Flickable {
        id: metricsView
        Layout.fillWidth: true
        Layout.fillHeight: true
        visible: !!page.presented
        clip: true
        interactive: false
        boundsBehavior: Flickable.StopAtBounds
        contentWidth: width
        contentHeight: sections.implicitHeight

        function scrollBy(pixels) {
            contentY = Math.max(0, Math.min(contentY + pixels, contentHeight - height))
        }

        onContentHeightChanged: scrollBy(0)
        onHeightChanged: scrollBy(0)

        WheelHandler {
            target: null
            acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
            onWheel: event => {
                if (event.phase === Qt.ScrollMomentum) return
                const pixels = event.pixelDelta.x || event.pixelDelta.y ? event.pixelDelta.y
                    : event.angleDelta.y * Qt.styleHints.wheelScrollLines * lineMetrics.height / 120
                metricsView.scrollBy(-pixels)
            }
        }

        ScrollBar.vertical: ScrollBar {
            id: metricsScroll
            policy: ScrollBar.AsNeeded
            activeFocusOnTab: visible
            Accessible.name: qsTr("Speedtest details")
            Keys.onUpPressed: metricsView.scrollBy(-lineMetrics.height)
            Keys.onDownPressed: metricsView.scrollBy(lineMetrics.height)
        }

        GridLayout {
            id: sections
            readonly property real minimumSectionWidth: Math.max(200, 30 * lineMetrics.averageCharacterWidth)
            readonly property real sectionWidth: (width - (columns - 1) * columnSpacing) / columns
            width: Math.max(0, metricsView.width - metricsScroll.implicitWidth - columnSpacing / 2)
            height: implicitHeight
            columnSpacing: 8
            rowSpacing: 6
            columns: width >= 4 * minimumSectionWidth + 3 * columnSpacing ? 4
                : width >= 2 * minimumSectionWidth + columnSpacing ? 2 : 1

            Section {
                objectName: "speedtestRun"
                Layout.preferredWidth: sections.sectionWidth
                title: qsTr("Scan")
                Metric {
                    label: qsTr("Mode")
                    text: page.deep ? qsTr("Deep Scan") : qsTr("Fast Scan")
                }
                Metric {
                    label: qsTr("Starts with")
                    text: page.byConnectionTime ? qsTr("Connection Time") : qsTr("Download")
                }
                Metric {
                    label: qsTr("Elapsed")
                    text: page.presented ? page.duration(Math.floor(page.elapsed / 1000) * 1000) : ""
                }
                Metric {
                    label: qsTr("Attempted")
                    text: page.presented ? String(page.presented.attempted) : ""
                }
                Metric {
                    label: qsTr("Deferred")
                    text: page.presented ? String(page.presented.deferred_pending) : ""
                }
                Metric {
                    label: qsTr("Retries")
                    text: page.presented ? String(page.presented.retries) : ""
                }
            }

            Section {
                Layout.preferredWidth: sections.sectionWidth
                title: qsTr("Deadlines")
                Metric {
                    label: qsTr("Core readiness")
                    text: page.presented ? page.duration(page.presented.listener_readiness_ms) : ""
                }
                Metric {
                    label: qsTr("Listener check")
                    text: page.presented ? page.duration(page.presented.listener_check_ms) : ""
                }
                Metric {
                    objectName: "speedtestLimits"
                    label: qsTr("GET headers")
                    text: page.presented ? page.headerLimits(page.presented) : ""
                    explanation: qsTr("Limits for requests currently waiting for headers.")
                }
                Metric {
                    label: qsTr("Body")
                    text: page.presented ? page.duration(page.presented.body_ms) : ""
                    explanation: qsTr("The body deadline starts after the headers arrive.")
                }
            }

            Section {
                objectName: "speedtestProbes"
                Layout.preferredWidth: sections.sectionWidth
                title: qsTr("Connection probes")
                Metric {
                    label: qsTr("Active / limit")
                    text: page.presented ? qsTr("%1 / %2").arg(page.presented.connection_in_flight)
                        .arg(page.presented.connection_window) : ""
                }
                Metric {
                    label: qsTr("Started")
                    text: page.presented ? String(page.presented.connection_started) : ""
                }
                Metric {
                    label: qsTr("Succeeded")
                    text: page.presented ? String(page.presented.connection_succeeded) : ""
                }
                Metric {
                    label: qsTr("Timed out")
                    text: page.presented ? String(page.presented.connection_timeouts) : ""
                }
                Metric {
                    label: qsTr("Cancelled")
                    text: page.presented ? String(page.presented.connection_cancelled) : ""
                }
            }

            Section {
                objectName: "speedtestDownloads"
                Layout.preferredWidth: sections.sectionWidth
                title: qsTr("Downloads")
                Metric {
                    label: qsTr("Requests")
                    text: page.presented ? String(page.presented.download_requests) : ""
                }
                Metric {
                    label: qsTr("Payload")
                    text: page.presented ? page.bytes(page.presented.payload_bytes) : ""
                    explanation: qsTr("Includes connection probes and partial responses.")
                }
            }
        }
    }

    Item {
        Layout.fillHeight: true
        visible: !metricsView.visible
    }
}
