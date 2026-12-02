import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

ColumnLayout {
    id: pane
    property bool foreground: true
    property var running: ({})
    property var pending: backend.connection.pending || 0
    readonly property var activeOperations: {
        const rows = Object.values(running)
        if (pending && !running[pending] && !finished[pending])
            rows.push({operation: pending, phase: "starting", label: qsTr("Connection change")})
        return rows
    }
    property var finished: ({})
    property var cancelRequests: ({})
    property string recent: ""
    property var rejections: []
    signal previewReady(var data)
    signal problem(string text)
    signal settled(var operation)

    onForegroundChanged: if (foreground && rejections.length) rejectionDialog.open()

    function phaseText(phase) {
        switch (phase) {
        case "starting": return qsTr("Starting")
        case "starting_core": return qsTr("Starting VPN core")
        case "applying_modes": return qsTr("Applying connection modes")
        case "authorizing_tun": return qsTr("Requesting system authorization for TUN")
        case "verifying": return qsTr("Verifying connection over HTTPS")
        case "scanning": return qsTr("Scanning profiles")
        case "fetching": return qsTr("Fetching subscription")
        case "reading_archive": return qsTr("Reading application archive")
        case "writing_archive": return qsTr("Writing application archive")
        case "applying_routing": return qsTr("Applying routing policy")
        case "setup": return qsTr("Preparing operation")
        case "testing": return qsTr("Testing profiles")
        case "confirming": return qsTr("Confirming measurements")
        case "cancelling": return qsTr("Cancelling")
        case "completed": return qsTr("Completed")
        case "cancelled": return qsTr("Cancelled")
        default: return phase ? phase.split("_").join(" ") : qsTr("Starting")
        }
    }

    function operationLabel(command) {
        switch (command) {
        case "connect": return qsTr("Connect")
        case "set_modes": return qsTr("Change connection modes")
        case "authorize_tun": return qsTr("Authorize TUN")
        case "verify": return qsTr("Verify connection")
        case "apply_routing": return qsTr("Change routing policy")
        case "refresh": return qsTr("Refresh subscription")
        case "add_subscription": return qsTr("Add subscription")
        case "paste": return qsTr("Paste")
        case "preview_import": return qsTr("Preview archive")
        case "export": return qsTr("Export application state")
        case "speedtest": return qsTr("Speedtest")
        default: return qsTr("Operation")
        }
    }

    function observe(event) {
        const previous = running[event.operation] || {}
        if (finished[event.operation]) return
        const update = Object.assign({}, previous, event)
        const next = Object.assign({}, running)
        if (["completed", "cancelled", "failed"].includes(update.phase)) {
            const done = Object.assign({}, finished)
            done[update.operation] = true
            const ids = Object.keys(done)
            if (ids.length > 128) delete done[ids[0]]
            finished = done
            delete next[update.operation]
            running = next
            const coverage = update.data && update.data.coverage
            if (coverage) {
                recent = qsTr("%1 of %2 profiles attempted · %3 confirmed%4")
                     .arg(coverage.attempted).arg(coverage.total).arg(coverage.confirmed)
                     .arg(coverage.stop ? " · " + phaseText(coverage.stop) : "")
            }
            // The connection's live health already reports verification results.
            // A durable operation message would outlive the session's next check.
            if (previous.phase === "verifying" || update.command === "verify") {
                settled(update)
                return
            }
            if (update.phase === "failed") {
                if (!coverage) recent = ""
                problem(qsTr("%1 · %2").arg(update.label || phaseText(previous.phase))
                      .arg(desktop.explain(update.failure || {}) || qsTr("Operation failed")))
            } else if (update.phase === "completed") {
                if (update.data && update.data.token) previewReady(update.data)
                reportRejections(update.data)
                if (!coverage)
                    recent = qsTr("%1 · Completed").arg(update.label || phaseText(previous.phase))
            } else {
                recent = qsTr("%1 · Cancelled").arg(update.label || phaseText(previous.phase))
            }
            settled(update)
        } else {
            next[update.operation] = update
            running = next
        }
    }

    function acknowledged(command, data) {
        if (!data) return
        reportRejections(data)
        if (data.remaining) problem(data.remaining)
        const operations = data.operations || (data.operation ? [data.operation] : [])
        for (const id of operations) {
            if (!finished[id]) observe({operation: id, label: operationLabel(command), command: command})
        }
    }

    function reportRejections(data) {
        if (!data || !data.rejected || data.rejected.length === 0) return
        rejections = rejections.concat(data.rejected)
        if (foreground) rejectionDialog.open()
    }

    function cancel(id) {
        const operation = running[id]
        if (operation && operation.cancelling) return
        const request = backend.request("cancel", {operation: id})
        if (request) {
            cancelRequests[request] = id
            observe({operation: id, cancelling: true})
        }
    }

    function cancelReply(request, ok) {
        const id = cancelRequests[request]
        if (!id) return
        delete cancelRequests[request]
        if (!ok && running[id]) observe({operation: id, cancelling: false})
    }

    function lost() {
        running = ({})
        recent = ""
        cancelRequests = ({})
    }

    spacing: 0

    Label {
        Layout.fillWidth: true
        text: pane.recent
        textFormat: Text.PlainText
        elide: Text.ElideRight
        visible: text.length > 0
    }

    ToolButton {
        id: cancelSize
        text: qsTr("Cancel")
        visible: false
    }

    PixelListView {
        readonly property real rowHeight: cancelSize.implicitHeight
        wheelStep: rowHeight
        Layout.fillWidth: true
        Layout.preferredHeight: Math.min(count * rowHeight, rowHeight * 3)
        visible: count > 0
        clip: true
        objectName: "operationProgress"
        model: pane.foreground && pane.visible ? pane.activeOperations : []
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

        delegate: RowLayout {
            required property var modelData
            width: ListView.view.width
            height: ListView.view.rowHeight
            Label {
                Layout.fillWidth: true
                elide: Text.ElideRight
                textFormat: Text.PlainText
                text: {
                    const state = modelData.cancelling ? "cancelling" : modelData.phase
                    return modelData.label
                         ? qsTr("%1 · %2").arg(modelData.label).arg(pane.phaseText(state))
                         : pane.phaseText(state)
                }
            }
            Label {
                visible: modelData.total > 0 && (modelData.completed !== undefined || modelData.reported !== undefined)
                text: modelData.completed !== undefined
                      ? qsTr("%1 / %2").arg(modelData.completed).arg(modelData.total)
                      : qsTr("%1 / %2 with results").arg(modelData.reported).arg(modelData.total)
            }
            ProgressBar {
                Layout.preferredWidth: 105
                indeterminate: !(modelData.total > 0 && (modelData.completed !== undefined || modelData.reported !== undefined))
                to: indeterminate ? 1 : modelData.total
                value: indeterminate ? 0 : (modelData.completed !== undefined ? modelData.completed : modelData.reported)
            }
            ToolButton {
                objectName: "cancelOperation"
                text: qsTr("Cancel")
                enabled: backend.ready && !modelData.cancelling
                onClicked: pane.cancel(modelData.operation)
            }
        }
    }

    Dialog {
        id: rejectionDialog
        objectName: "rejectionDialog"
        parent: Overlay.overlay
        anchors.centerIn: parent
        width: Math.min(parent.width - 30, 620)
        height: Math.min(parent.height - 30, 400)
        modal: true
        title: qsTr("These subs are incompatible with any core:")
        onClosed: pane.rejections = []
        readonly property string report: pane.rejections.map(item => qsTr("Entry %1: %2")
                                                    .arg(item.entry).arg(item.reason)).join("\n")
        contentItem: ScrollView {
            TextArea {
                readOnly: true
                textFormat: TextEdit.PlainText
                text: rejectionDialog.report
                wrapMode: TextEdit.Wrap
            }
        }
        footer: DialogButtonBox {
            Button {
                text: qsTr("Copy debug info")
                DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
                onClicked: backend.copy(rejectionDialog.title + "\n" + rejectionDialog.report)
            }
            Button {
                text: qsTr("Close")
                DialogButtonBox.buttonRole: DialogButtonBox.RejectRole
            }
            onRejected: rejectionDialog.close()
        }
    }
}
