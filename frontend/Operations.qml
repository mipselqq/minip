import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

Item {
    id: pane
    property bool foreground: true
    required property Item button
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
    signal previewReady(var data)
    signal problem(string text)

    function phaseText(phase) {
        switch (phase) {
        case "starting": return qsTr("Starting")
        case "starting_core": return qsTr("Starting VPN core")
        case "applying_modes": return qsTr("Applying connection modes")
        case "authorizing_tun": return qsTr("Requesting system authorization for TUN")
        case "verifying": return qsTr("Verifying connection over HTTPS")
        case "scanning": return qsTr("Scanning profiles")
        case "fetching": return qsTr("Fetching subscription")
        case "resolving_rulesets": return qsTr("Resolving routing rulesets")
        case "refreshing_rulesets": return qsTr("Refreshing routing rulesets")
        case "reading_archive": return qsTr("Reading application archive")
        case "writing_archive": return qsTr("Writing application archive")
        case "applying_routing": return qsTr("Applying routing policy")
        case "applying_profile": return qsTr("Switching server profile")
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
        case "remove_routing": return qsTr("Delete routing profile")
        case "apply_settings": return qsTr("Apply settings")
        case "refresh": return qsTr("Refresh subscription")
        case "refresh_rulesets": return qsTr("Refresh routing rulesets")
        case "add_subscription": return qsTr("Add subscription")
        case "remove_source": return qsTr("Remove subscription")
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
            // The connection's live health already reports verification results.
            // A durable operation message would outlive the session's next check.
            if (previous.phase === "verifying" || update.command === "verify")
                return
            if (update.phase === "failed") {
                problem(qsTr("%1 · %2").arg(update.label || phaseText(previous.phase))
                      .arg(desktop.explain(update.failure || {}) || qsTr("Operation failed")))
            } else if (update.phase === "completed") {
                if (update.data && update.data.token) previewReady(update.data)
            }
        } else {
            next[update.operation] = update
            running = next
        }
    }

    function acknowledged(command, data) {
        if (!data) return
        if (data.remaining) problem(data.remaining)
        const operations = data.operations || (data.operation ? [data.operation] : [])
        for (const id of operations) {
            if (!finished[id]) observe({operation: id, label: operationLabel(command), command: command})
        }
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
        cancelRequests = ({})
    }

    function toggleProgress() {
        if (progressPopup.visible) progressPopup.close()
        else progressPopup.open()
    }

    function closeProgress() {
        progressPopup.close()
    }

    ToolButton {
        id: cancelSize
        text: qsTr("Cancel")
        visible: false
    }

    Popup {
        id: progressPopup
        parent: pane.button
        width: pane.width
        x: parent.width - width
        y: -height - 4
        margins: 5
        focus: true

        contentItem: PixelListView {
            readonly property real rowHeight: cancelSize.implicitHeight
            readonly property real scrollbarGutter: contentHeight > height ? progressScroll.implicitWidth : 0
            wheelStep: rowHeight
            implicitHeight: Math.min(count, 3) * rowHeight
            clip: true
            objectName: "operationProgress"
            model: pane.foreground && progressPopup.visible ? pane.activeOperations : []
            ScrollBar.vertical: ScrollBar {
                id: progressScroll
                policy: ScrollBar.AsNeeded
            }

            delegate: RowLayout {
                required property var modelData
                width: ListView.view.width - ListView.view.scrollbarGutter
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
                    ToolTip.visible: truncated && phaseHover.hovered
                    ToolTip.text: text
                    HoverHandler { id: phaseHover }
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
    }

}
