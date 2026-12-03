import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "MeasurementColors.js" as Colors

ColumnLayout {
    id: page
    objectName: "speedtestPage"

    property bool foreground: false
    required property var formatBytes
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
    property bool withDeadlines: false
    property bool probeOnly: false
    readonly property var presented: foreground && visible && !pendingRequest ? status : null
    readonly property bool reportsProbes: typeof presented?.probe_started === "number"
    readonly property bool probing: presented?.phase === "probing"
    readonly property int skipped: presented?.fall_short_skipped ?? 0
    readonly property int settled: presented ? presented.confirmed + presented.failed + skipped : 0
    readonly property real minimumContentHeight: titleRow.implicitHeight
        + (engaged ? 4 * lineMetrics.height + 2 * spacing : 0)

    onOperationChanged: if (metricsView) metricsView.contentY = 0

    signal problem(string text)
    signal focusPage()

    function start(profiles, withDeadlines, probeOnly) {
        const request = backend.request("speedtest", {
            profiles: profiles, with_deadlines: withDeadlines, probe_only: !!probeOnly
        })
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
            withDeadlines = !!event.with_deadlines
            probeOnly = !!event.probe_only
            cancelRequest = 0
            operation = event.operation
            if (!pendingRequest) focusPage()
            return true
        }
        if (!["completed", "cancelled", "failed"].includes(event.phase))
            return false
        if (tracks(event)) {
            if (event.phase === "failed")
                problem(qsTr("%1 · %2").arg(modeText()).arg(desktop.explain(event.failure || {}) || qsTr("Operation failed")))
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

    function modeText() {
        if (probeOnly)
            return withDeadlines ? qsTr("Deadline Connection Test") : qsTr("Connection Test")
        return withDeadlines ? qsTr("Deadline Speedtest") : qsTr("Speedtest")
    }

    function phaseText() {
        if (cancelling) return qsTr("Cancelling speedtest…")
        if (pendingRequest || engaged && !presented) return qsTr("Preparing speedtest…")
        switch (presented?.phase) {
        case "probing": return qsTr("Probing profiles")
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
        return last === null || last === undefined || first === last
            ? duration(first) : qsTr("%1–%2").arg(duration(first)).arg(duration(last))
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
        id: section
        default property alias metrics: fields.data
        Layout.fillWidth: true
        Layout.alignment: Qt.AlignTop
        background: Rectangle {
            radius: 4
            color: "transparent"
            border.color: Colors.blend(section.palette.window, section.palette.windowText, 0.20)
        }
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

    DetailLabel {
        id: coverageSummary
        objectName: "speedtestCounts"
        Layout.fillWidth: true
        visible: !!page.presented
        text: {
            if (!page.presented) return ""
            if ((page.probing || page.probeOnly) && page.reportsProbes)
                return qsTr("%1 of %2 probes finished (%3 valid replies)")
                    .arg(page.presented.probe_finished).arg(page.total).arg(page.presented.probe_valid)
            const confirmed = page.presented.confirmed
            const failed = page.presented.failed
            if (page.skipped > 0) {
                return page.total > 0
                    ? qsTr("%1 of %2 profiles processed (%3 confirmed, %4 failed, %5 skipped)")
                        .arg(page.settled).arg(page.total).arg(confirmed).arg(failed).arg(page.skipped)
                    : qsTr("Profiles processed (%1 confirmed, %2 failed, %3 skipped)")
                        .arg(confirmed).arg(failed).arg(page.skipped)
            }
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
            readonly property int sectionCount: page.probeOnly || !page.reportsProbes ? 3 : 4
            readonly property real sectionWidth: (width - (columns - 1) * columnSpacing) / columns
            width: Math.max(0, metricsView.width - metricsScroll.implicitWidth - columnSpacing / 2)
            height: implicitHeight
            columnSpacing: 8
            rowSpacing: 6
            columns: Math.max(1, Math.min(sectionCount, Math.floor(
                (width + columnSpacing) / (minimumSectionWidth + columnSpacing))))

            Section {
                objectName: "speedtestRun"
                Layout.preferredWidth: sections.sectionWidth
                title: qsTr("Scan")
                Metric {
                    label: qsTr("Mode")
                    text: page.modeText()
                }
                Metric {
                    label: qsTr("Elapsed")
                    text: page.presented ? page.duration(Math.floor(page.elapsed / 1000) * 1000) : ""
                }
                Metric {
                    label: qsTr("Attempted")
                    text: page.presented ? String(page.presented.attempted) : ""
                }
            }

            Section {
                Layout.preferredWidth: sections.sectionWidth
                title: qsTr("Deadlines")
                Metric {
                    objectName: "speedtestLimits"
                    label: qsTr("GET headers")
                    text: page.presented ? page.headerLimits(page.presented) : ""
                    explanation: qsTr("Time allowed to receive the response headers.")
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
                visible: page.reportsProbes
                title: qsTr("Probes")
                Metric {
                    label: qsTr("In flight / limit")
                    visible: page.probing
                    text: page.reportsProbes ? qsTr("%1 / %2")
                        .arg(page.presented.probe_started - page.presented.probe_finished)
                        .arg(page.presented.probe_window) : ""
                }
                Metric {
                    label: qsTr("Peak in flight")
                    text: page.reportsProbes ? String(page.presented.probe_peak) : ""
                }
                Metric {
                    label: qsTr("Valid replies")
                    visible: !page.probing
                    text: page.reportsProbes ? String(page.presented.probe_valid) : ""
                }
            }

            Section {
                objectName: "speedtestDownloads"
                visible: !page.probeOnly
                Layout.preferredWidth: sections.sectionWidth
                title: qsTr("Downloads")
                Metric {
                    label: qsTr("Requests")
                    text: page.presented ? String(page.presented.download_requests) : ""
                }
                Metric {
                    label: qsTr("Payload")
                    text: page.presented ? page.formatBytes(page.presented.payload_bytes) : ""
                    explanation: page.reportsProbes ? qsTr("Includes probe bodies and partial responses.")
                        : qsTr("Includes partial responses.")
                }
            }
        }
    }

    Item {
        Layout.fillHeight: true
        visible: !metricsView.visible
    }
}
