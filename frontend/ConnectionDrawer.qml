import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

Pane {
    id: drawer
    objectName: "connectionDrawer"
    property bool activeWindow: false
    property bool opened: false
    visible: opened
    property alias speedtest: speedtestPage
    property int previousTab: 0
    property bool previouslyOpened: false
    property alias operations: operationsPane
    signal authorizeTun()
    readonly property var active: backend.connection.active || ({})
    readonly property var session: active.session
    readonly property bool supported: !!backend.capabilities.session_traffic
    readonly property bool watching: visible && activeWindow && tabs.currentIndex === 0
        && backend.ready && supported && !!session
    readonly property bool coreWatching: visible && activeWindow && tabs.currentIndex === 1
        && backend.ready && !!backend.capabilities.core_logs
    readonly property bool applicationWatching: visible && activeWindow && tabs.currentIndex === 2
    property alias currentTab: tabs.currentIndex
    onCoreWatchingChanged: backend.setCoreLogsEnabled(coreWatching)
    onApplicationWatchingChanged: backend.setApplicationLogVisible(applicationWatching)
    property int pendingRequest: 0
    property var sample: ({})
    property string problem: ""
    readonly property bool hasOperations: visible && activeWindow && operationsPane.activeOperations.length > 0
    property bool showOperationsButton: false
    readonly property bool wide: width >= 640
    readonly property real minimumContentHeight: topPadding + bottomPadding + drawerLayout.spacing
        + tabRow.implicitHeight + (currentTab === 0
            ? connectionPage.spacing + connectionActions.implicitHeight + connectionHeader.implicitHeight + 24
            : currentTab === 1 ? coreEntries.implicitHeight
            : currentTab === 2 ? applicationEntries.implicitHeight : speedtestPage.minimumContentHeight)

    onHasOperationsChanged: {
        if (hasOperations) {
            operationsDelay.start()
        } else {
            operationsDelay.stop()
            showOperationsButton = false
            operationsPane.closeProgress()
        }
    }

    Timer {
        id: operationsDelay
        interval: 180
        onTriggered: drawer.showOperationsButton = true
    }

    ListModel { id: connectionModel }

    function updateConnections(rows) {
        const incoming = new Map((rows || []).map(item => [String(item.id), item]))
        for (let index = connectionModel.count - 1; index >= 0; --index) {
            const previous = connectionModel.get(index)
            const item = incoming.get(previous.key)
            if (!item) {
                connectionModel.remove(index)
            } else {
                if (previous.destination !== (item.destination || "")
                        || previous.route !== (item.route || "")
                        || previous.transport !== (item.transport || "")
                        || previous.rx !== (item.rx ?? -1) || previous.tx !== (item.tx ?? -1))
                    connectionModel.set(index, connectionRoles(item))
                incoming.delete(previous.key)
            }
        }
        for (const item of incoming.values())
            connectionModel.append(connectionRoles(item))
    }

    function connectionRoles(item) {
        return {key: String(item.id), destination: item.destination || "", route: item.route || "",
                transport: item.transport || "", rx: item.rx ?? -1, tx: item.tx ?? -1}
    }

    function reload() {
        if (watching && !pendingRequest)
            pendingRequest = backend.request("session_traffic")
    }

    function reset() {
        sample = ({})
        connectionModel.clear()
        problem = ""
    }

    onSessionChanged: reset()
    onWatchingChanged: {
        reset()
        if (watching) {
            reload()
        } else {
            pendingRequest = 0
            if (backend.ready && supported)
                backend.request("session_traffic", {enabled: false})
        }
    }

    Timer {
        interval: 1000
        repeat: true
        running: drawer.watching
        onTriggered: drawer.reload()
    }

    Connections {
        target: backend
        function onReply(id, command, ok, data, failure) {
            if (id !== drawer.pendingRequest || command !== "session_traffic") return
            drawer.pendingRequest = 0
            if (!drawer.watching) return
            if (!ok) {
                drawer.reset()
                drawer.problem = desktop.explain(failure || {}) || qsTr("Connection details are unavailable.")
            } else if (data && data.session === drawer.session) {
                drawer.sample = data
                drawer.updateConnections(data.connections)
                drawer.problem = ""
            }
        }
        function onUnavailable() {
            drawer.pendingRequest = 0
            drawer.reset()
        }
    }

    function sized(value) {
        if (typeof value !== "number" || !isFinite(value) || value < 0) return "—"
        const units = [qsTr("B"), qsTr("KiB"), qsTr("MiB"), qsTr("GiB"), qsTr("TiB")]
        let unit = 0
        while (value >= 1024 && unit < units.length - 1) {
            value /= 1024
            unit++
        }
        return qsTr("%1 %2").arg(value.toLocaleString(Qt.locale(), 'f', unit ? 1 : 0)).arg(units[unit])
    }

    function peak(value) {
        return typeof value === "number" && isFinite(value) && value >= 0
            ? qsTr("%1 Mbps").arg(value.toLocaleString(Qt.locale(), 'f', 1)) : "—"
    }

    component Stats: GroupBox {
        id: stats
        property var counters: ({})
        property string address: counters.ip || ""
        property string localAddress: ""
        Layout.fillWidth: true

        Binding {
            target: Qt.platform.os !== "windows" && stats.background?.radius !== undefined ? stats.background : null
            property: "radius"
            value: 4
        }

        contentItem: GridLayout {
            columns: 2
            columnSpacing: 8
            rowSpacing: 2
            Label { text: qsTr("IP") }
            RowLayout {
                Layout.fillWidth: true
                Label {
                    Layout.fillWidth: true
                    text: stats.address || "—"
                    textFormat: Text.PlainText
                    elide: Text.ElideRight
                    ToolTip.visible: truncated && ipHover.hovered
                    ToolTip.text: text
                    HoverHandler { id: ipHover }
                }
                ToolButton {
                    text: qsTr("Copy IP")
                    icon.name: "edit-copy"
                    icon.source: Qt.platform.os === "windows" ? "image://status/edit-copy" : ""
                    icon.color: Qt.platform.os === "windows" ? palette.buttonText : "transparent"
                    display: AbstractButton.IconOnly
                    visible: !!stats.address
                    onClicked: backend.copy(stats.address)
                    ToolTip.visible: hovered
                    ToolTip.text: text
                }
            }
            Label {
                text: qsTr("Local IP")
                visible: stats.localAddress !== ""
            }
            Label {
                objectName: "listenerAddress"
                Layout.fillWidth: true
                visible: stats.localAddress !== ""
                text: stats.localAddress
                textFormat: Text.PlainText
                elide: Text.ElideRight
                ToolTip.visible: truncated && localAddressHover.hovered
                ToolTip.text: text
                HoverHandler { id: localAddressHover }
            }
            Label { text: qsTr("Peak Rx") }
            Label { text: drawer.peak(stats.counters.peak_rx_mbps) }
            Label { text: qsTr("Received") }
            Label { text: drawer.sized(stats.counters.rx) }
            Label { text: qsTr("Sent") }
            Label { text: drawer.sized(stats.counters.tx) }
        }
    }

    padding: 5
    background: Rectangle { color: drawer.palette.window }

    ColumnLayout {
        id: drawerLayout
        anchors.fill: parent
        spacing: 4
        RowLayout {
            id: tabRow
            Layout.fillWidth: true
            TabBar {
                id: tabs
                objectName: "diagnosticsTabs"
                Layout.preferredWidth: Math.min(440, parent.width - closeTab.implicitWidth
                                              - operationsButton.implicitWidth - 3 * parent.spacing)
                clip: true
                TabButton { text: qsTr("Connections") }
                TabButton { text: qsTr("Core") }
                TabButton { text: qsTr("Application") }
                TabButton { id: speedtestTab; text: qsTr("Speedtest") }
            }
            Item { Layout.fillWidth: true }
            Item {
                Layout.preferredWidth: operationsButton.implicitWidth
                Layout.preferredHeight: closeTab.implicitHeight

                ToolButton {
                    id: operationsButton
                    objectName: "diagnosticOperationsButton"
                    anchors.centerIn: parent
                    visible: drawer.showOperationsButton
                    text: qsTr("Active operations")
                    icon.name: "view-list-details"
                    icon.source: Qt.platform.os === "windows" ? "image://status/view-list-details" : ""
                    icon.color: Qt.platform.os === "windows" ? palette.buttonText : "transparent"
                    display: AbstractButton.IconOnly
                    ToolTip.visible: hovered
                    ToolTip.text: text
                    onClicked: operationsPane.toggleProgress()
                }
            }
            ToolButton {
                id: closeTab
                text: qsTr("Close panel")
                icon.name: "window-close"
                icon.source: Qt.platform.os === "windows" ? "image://status/window-close" : ""
                icon.color: Qt.platform.os === "windows" ? palette.buttonText : "transparent"
                display: AbstractButton.IconOnly
                enabled: !speedtestPage.engaged
                onClicked: drawer.opened = false
                ToolTip.visible: hovered
                ToolTip.text: text
            }
        }

        StackLayout {
            Layout.fillWidth: true
            Layout.fillHeight: true
            currentIndex: tabs.currentIndex

            ColumnLayout {
                id: connectionPage
                spacing: 4

                RowLayout {
                    id: connectionActions
                    Layout.fillWidth: true
                    visible: backend.connection.failure?.cause === "authorization_required"
                    Item { Layout.fillWidth: true }
                    ToolButton {
                        objectName: "authorizeTun"
                        text: qsTr("Authorize TUN…")
                        visible: backend.connection.failure?.cause === "authorization_required"
                        onClicked: drawer.authorizeTun()
                    }
                }

                RowLayout {
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    spacing: 8

                    ColumnLayout {
                        id: connectionList
                        Layout.fillWidth: true
                        Layout.fillHeight: true
                        spacing: 0
                        readonly property real columnPadding: connectionHeader.spacing
                        readonly property real scrollbarGutter: connections.contentHeight > connections.height
                                                                ? connectionScroll.implicitWidth : 0

                        RowLayout {
                            id: connectionHeader
                            Layout.fillWidth: true
                            Layout.leftMargin: connectionList.columnPadding
                            Layout.rightMargin: connectionList.columnPadding + connectionList.scrollbarGutter
                            Label { text: qsTr("Destination"); Layout.fillWidth: true; elide: Text.ElideRight }
                            Label {
                                id: routeColumn
                                text: qsTr("Route")
                                Layout.preferredWidth: drawer.wide ? 64 : implicitWidth + 2 * connectionHeader.spacing
                            }
                            Label { text: qsTr("Protocol"); visible: drawer.wide; Layout.preferredWidth: 65 }
                            Label { text: qsTr("Received"); Layout.preferredWidth: 68; horizontalAlignment: Text.AlignRight }
                            Label { text: qsTr("Sent"); Layout.preferredWidth: 68; horizontalAlignment: Text.AlignRight }
                        }

                        PixelListView {
                            id: connections
                            objectName: "connectionRows"
                            Layout.fillWidth: true
                            Layout.fillHeight: true
                            clip: true
                            reuseItems: true
                            model: connectionModel
                            ScrollBar.vertical: ScrollBar {
                                id: connectionScroll
                                policy: ScrollBar.AsNeeded
                            }

                            delegate: Rectangle {
                                id: entry
                                required property int index
                                required property string destination
                                required property string route
                                required property string transport
                                required property real rx
                                required property real tx
                                width: connections.width
                                height: Math.max(24, row.implicitHeight + 4)
                                color: index % 2 ? drawer.palette.alternateBase : drawer.palette.base
                                RowLayout {
                                    id: row
                                    anchors.fill: parent
                                    anchors.leftMargin: connectionList.columnPadding
                                    anchors.rightMargin: connectionList.columnPadding + connectionList.scrollbarGutter
                                    Label {
                                        Layout.fillWidth: true
                                        text: entry.destination || "—"
                                        textFormat: Text.PlainText
                                        elide: Text.ElideRight
                                        ToolTip.visible: destinationHover.hovered && truncated
                                        ToolTip.text: text
                                        HoverHandler { id: destinationHover }
                                    }
                                    Label {
                                        Layout.preferredWidth: routeColumn.Layout.preferredWidth
                                        elide: Text.ElideRight
                                        text: entry.route === "proxy" ? qsTr("Proxy")
                                            : entry.route === "direct" ? qsTr("Direct") : "—"
                                    }
                                    Label {
                                        Layout.preferredWidth: 65
                                        visible: drawer.wide
                                        text: entry.transport ? entry.transport.toUpperCase() : "—"
                                        textFormat: Text.PlainText
                                    }
                                    Label {
                                        Layout.preferredWidth: 68
                                        text: drawer.sized(entry.rx)
                                        horizontalAlignment: Text.AlignRight
                                    }
                                    Label {
                                        Layout.preferredWidth: 68
                                        text: drawer.sized(entry.tx)
                                        horizontalAlignment: Text.AlignRight
                                    }
                                }
                            }

                            Label {
                                visible: !connections.count
                                anchors.centerIn: parent
                                width: Math.max(0, parent.width - 16)
                                wrapMode: Text.Wrap
                                horizontalAlignment: Text.AlignHCenter
                                textFormat: Text.PlainText
                                text: !drawer.session ? qsTr("No active session.")
                                    : drawer.problem ? drawer.problem
                                    : !drawer.supported ? qsTr("This backend does not report individual connections.")
                                    : drawer.sample.session === undefined ? qsTr("Waiting for connection details…")
                                    : !drawer.sample.connections ? qsTr("The connection list is unavailable for this session.")
                                    : drawer.sample.scope === "relay_tcp_since_enabled"
                                        ? qsTr("No TCP connections observed while this tab is visible.")
                                        : qsTr("No open connections.")
                            }
                        }
                    }

                    ScrollView {
                        Layout.preferredWidth: Math.min(215, drawer.availableWidth * 0.38)
                        Layout.fillHeight: true
                        clip: true
                        contentWidth: availableWidth
                        ScrollBar.horizontal.policy: ScrollBar.AlwaysOff

                        ColumnLayout {
                            width: parent.width
                            Stats {
                                objectName: "proxySessionStats"
                                title: qsTr("Proxy")
                                counters: drawer.sample.proxy || ({})
                                address: counters.ip || drawer.active.health?.result?.ip || ""
                                localAddress: backend.ready ? backend.proxy : ""
                                ToolTip.visible: proxyStatsHover.hovered
                                    && drawer.sample.scope === "relay_tcp_since_enabled"
                                ToolTip.text: qsTr("Traffic totals cover TCP connections opened while this tab is visible.")
                                HoverHandler { id: proxyStatsHover }
                            }
                            Stats {
                                title: qsTr("Host")
                                counters: drawer.sample.host || ({})
                            }
                        }
                    }
                }
            }

            LogView {
                id: coreEntries
                model: backend.coreLog.filtered
                recordsAvailable: backend.coreLog.hasEntries
                core: true
                notice: {
                    if (backend.coreLogProblem) return backend.coreLogProblem
                    const notices = []
                    if (backend.coreMissed || backend.coreDropped)
                        notices.push(qsTr("%1 missed in replay · %2 dropped by the backend")
                            .arg(backend.coreMissed).arg(backend.coreDropped))
                    if (backend.coreLog.evicted)
                        notices.push(qsTr("%1 older entries removed").arg(backend.coreLog.evicted))
                    return notices.join(" · ")
                }
                emptyText: !backend.ready ? qsTr("The VPN backend is unavailable.")
                    : !backend.capabilities.core_logs ? qsTr("This backend does not provide core logs.")
                    : backend.coreLogProblem ? "" : qsTr("No core log entries.")
            }

            LogView {
                id: applicationEntries
                model: backend.applicationLog.filtered
                recordsAvailable: backend.applicationLog.hasEntries
                notice: backend.applicationLog.evicted
                    ? qsTr("%1 older entries removed").arg(backend.applicationLog.evicted) : ""
                emptyText: qsTr("No application activity.")
            }

            SpeedtestPage {
                id: speedtestPage
                foreground: drawer.activeWindow
                formatBytes: drawer.sized
                onFocusPage: tabs.currentIndex = speedtestTab.TabBar.index
                onEngagedChanged: {
                    if (engaged) {
                        drawer.previousTab = tabs.currentIndex
                        drawer.previouslyOpened = drawer.opened
                        focusPage()
                        drawer.opened = true
                    } else {
                        tabs.currentIndex = drawer.previousTab
                        drawer.opened = drawer.previouslyOpened
                    }
                }
            }
        }
    }

    Operations {
        id: operationsPane
        objectName: "operations"
        foreground: drawer.activeWindow
        button: operationsButton
        width: Math.min(460, drawer.availableWidth)
    }
}
