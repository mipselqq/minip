import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "MeasurementColors.js" as Colors

Item {
    id: view
    implicitHeight: logLayout.implicitHeight
    property alias model: log.model
    property bool core: false
    property string emptyText: ""
    property bool recordsAvailable: false
    property string notice: ""
    property bool follow: true
    property var anchorKey: 0
    property var selectionAnchor: 0
    property var selectionEnd: 0
    readonly property real firstSelected: Math.min(selectionAnchor, selectionEnd)
    readonly property real lastSelected: Math.max(selectionAnchor, selectionEnd)
    readonly property var severityOptions: {
        const common = [{key: "", label: qsTr("All")}, {key: "error", label: qsTr("Error")},
                        {key: "warn", label: qsTr("Warning")}, {key: "info", label: qsTr("Info")}]
        return core ? common.concat([{key: "debug", label: qsTr("Debug")},
                                     {key: "trace", label: qsTr("Trace")},
                                     {key: "unknown", label: qsTr("Unknown")}]) : common
    }
    readonly property real severityWidth: Math.ceil(Math.max(57, rowMetrics.advanceWidth(severityName("fatal")),
        ...severityOptions.slice(1).map(option => rowMetrics.advanceWidth(option.label))))

    function rememberScroll() {
        follow = log.atYEnd
        if (!follow) {
            const row = log.indexAt(1, log.contentY + 1)
            if (row >= 0) anchorKey = log.model.keyAt(row)
        }
    }

    function followLog() {
        if (log.visible && log.count && follow && !log.moving && !logScroll.pressed)
            log.positionViewAtEnd()
    }

    function restoreScroll() {
        if (!log.visible || !log.count) return
        if (follow) {
            log.positionViewAtEnd()
        } else {
            const row = log.model.indexOf(anchorKey)
            log.positionViewAtIndex(Math.max(0, row), ListView.Beginning)
        }
    }

    function selectEntry(key, modifiers) {
        if (!(modifiers & Qt.ShiftModifier) || !selectionAnchor)
            selectionAnchor = key
        selectionEnd = key
        log.forceActiveFocus(Qt.MouseFocusReason)
    }

    function clearSelection() {
        selectionAnchor = 0
        selectionEnd = 0
    }

    function messageText(entry) {
        return entry.repeats > 1 ? qsTr("%1  ×%2").arg(entry.message).arg(entry.repeats) : entry.message
    }

    function copySelection() {
        const lines = log.model.entriesBetween(firstSelected, lastSelected).map(entry => {
            const fields = [entry.timestamp, severityName(entry.severity)]
            if (core) fields.push(context(entry))
            fields.push(messageText(entry))
            return fields.join(" · ")
        })
        if (lines.length) backend.copy(lines.join("\n"))
    }

    function coreName(core) {
        switch (core) {
        case "xray": return "Xray"
        case "sing_box": return "sing-box"
        case "mihomo": return "Mihomo"
        default: return qsTr("Unknown core")
        }
    }

    function sourceName(source) {
        switch (source) {
        case "active": return qsTr("Profile")
        case "test": return qsTr("Speedtest")
        case "tun": return qsTr("TUN")
        default: return qsTr("Unknown source")
        }
    }

    function severityName(severity) {
        switch (severity) {
        case "trace": return qsTr("Trace")
        case "debug": return qsTr("Debug")
        case "info": return qsTr("Info")
        case "warn": return qsTr("Warning")
        case "error": return qsTr("Error")
        case "fatal": return qsTr("Fatal")
        default: return qsTr("Unknown")
        }
    }

    function severityColor(severity, foreground, background) {
        let color
        switch (severity) {
        case "trace": color = Qt.rgba(0.52, 0.63, 0.73, 1); break
        case "debug": color = Qt.rgba(0.65, 0.56, 0.87, 1); break
        case "info": color = Qt.rgba(0.22, 0.62, 0.82, 1); break
        case "warn": color = Qt.rgba(0.88, 0.63, 0.16, 1); break
        case "error": color = Qt.rgba(0.88, 0.33, 0.32, 1); break
        case "fatal": color = Qt.rgba(0.95, 0.32, 0.50, 1); break
        default: return foreground
        }
        const surface = Colors.luminance(background)
        const minimum = Math.max(4.5, Math.min(7, Colors.contrast(Colors.luminance(foreground), surface)))
        return Colors.readable(color, surface, foreground, minimum)
    }

    function context(entry) {
        let text = qsTr("%1 · %2 · %3").arg(coreName(entry.core))
                    .arg(sourceName(entry.source)).arg(entry.stream || "—")
        if (entry.session !== undefined && entry.session !== null)
            text += qsTr(" · Session %1").arg(entry.session)
        if (entry.operation !== undefined && entry.operation !== null && entry.operation !== entry.session)
            text += qsTr(" · Operation %1").arg(entry.operation)
        if (entry.instance)
            text += " · " + entry.instance.slice(0, 8)
        return text
    }

    FontMetrics { id: rowMetrics; font: logNotice.font }

    ColumnLayout {
        id: logLayout
        anchors.fill: parent
        spacing: 4

        Flow {
            id: levelPicker
            objectName: view.core ? "coreLogLevel" : "applicationLogLevel"
            Layout.fillWidth: true
            spacing: 4
            property int currentIndex: 1

            function moveFocus(offset) {
                currentIndex = (currentIndex + offset + levels.count) % levels.count
                levels.itemAt(currentIndex).forceActiveFocus(Qt.TabFocusReason)
            }

            onCurrentIndexChanged: {
                if (!view.model || !view.severityOptions[currentIndex]) return
                view.follow = true
                view.anchorKey = 0
                view.clearSelection()
                view.model.selectSeverity(view.severityOptions[currentIndex].key)
                Qt.callLater(view.followLog)
            }

            ButtonGroup { id: levelGroup }

            Repeater {
                id: levels
                model: view.severityOptions
                ToolButton {
                    required property int index
                    required property var modelData
                    text: modelData.label
                    checkable: true
                    checked: index === levelPicker.currentIndex
                    ButtonGroup.group: levelGroup
                    onClicked: levelPicker.currentIndex = index
                    focusPolicy: checked ? Qt.StrongFocus : Qt.ClickFocus
                    Accessible.role: Accessible.RadioButton
                    Keys.onLeftPressed: levelPicker.moveFocus(mirrored ? 1 : -1)
                    Keys.onRightPressed: levelPicker.moveFocus(mirrored ? -1 : 1)
                    ToolTip.visible: hovered && modelData.key === "error"
                    ToolTip.text: qsTr("Errors and fatal errors")
                }
            }
        }

        Label {
            id: logNotice
            Layout.fillWidth: true
            visible: text.length > 0
            text: view.notice
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
        }

        PixelListView {
            id: log
            objectName: view.core ? "coreLogRows" : "applicationLogRows"
            Layout.fillWidth: true
            Layout.fillHeight: true
            Layout.preferredHeight: 2 * Math.ceil(rowMetrics.height + 4)
            wheelMultiplier: 1.5
            clip: true
            reuseItems: true
            cacheBuffer: 80
            activeFocusOnTab: true
            Accessible.name: view.core ? qsTr("Core logs") : qsTr("Application logs")
            readonly property real scrollbarGutter: contentHeight > height ? logScroll.implicitWidth : 0
            ScrollBar.vertical: ScrollBar {
                id: logScroll
                policy: ScrollBar.AsNeeded
                onPressedChanged: {
                    if (pressed) view.follow = false
                    else view.rememberScroll()
                }
            }

            onMovementStarted: view.follow = false
            onMovementEnded: view.rememberScroll()
            onWheelScrolled: view.rememberScroll()
            onCountChanged: if (view.follow && visible) Qt.callLater(view.followLog)
            onVisibleChanged: if (visible) Qt.callLater(view.restoreScroll)

            Connections {
                target: log.model
                function onModelReset() {
                    view.clearSelection()
                    if (log.visible && log.count) Qt.callLater(view.restoreScroll)
                }
            }

            Shortcut {
                sequence: StandardKey.Copy
                enabled: log.activeFocus && view.selectionAnchor !== 0
                onActivated: view.copySelection()
            }
            Shortcut {
                sequence: StandardKey.SelectAll
                enabled: log.activeFocus && log.count > 0
                onActivated: {
                    view.selectionAnchor = log.model.keyAt(0)
                    view.selectionEnd = log.model.keyAt(log.count - 1)
                }
            }

            delegate: Rectangle {
                id: row
                required property int index
                required property var entry
                readonly property string source: view.core ? view.context(entry) : ""
                readonly property bool selected: entry.key >= view.firstSelected && entry.key <= view.lastSelected
                readonly property color stripe: index % 2 ? message.palette.alternateBase : message.palette.base
                readonly property color foreground: selected
                    ? Colors.selectionText(message.palette.text, color, message.palette.highlightedText)
                    : message.palette.text
                width: log.width
                height: line.implicitHeight + 4
                color: selected ? Colors.selectionSurface(stripe, message.palette.highlight) : stripe

                TapHandler {
                    id: rowSelection
                    acceptedButtons: Qt.LeftButton
                    onTapped: view.selectEntry(row.entry.key, rowSelection.point.modifiers)
                }

                RowLayout {
                    id: line
                    anchors.fill: parent
                    anchors.leftMargin: 5
                    anchors.rightMargin: 5 + log.scrollbarGutter
                    anchors.topMargin: 2
                    anchors.bottomMargin: 2
                    spacing: 7

                    Label {
                        Layout.alignment: Qt.AlignTop
                        text: (row.entry.timestamp || "").slice(11, 23)
                        textFormat: Text.PlainText
                        color: row.foreground
                        Accessible.name: row.entry.timestamp || ""
                    }
                    Label {
                        id: severity
                        objectName: "logSeverity"
                        Layout.preferredWidth: view.severityWidth
                        Layout.alignment: Qt.AlignTop
                        text: view.severityName(row.entry.severity)
                        textFormat: Text.PlainText
                        font.bold: row.entry.severity === "fatal"
                        color: view.severityColor(row.entry.severity, row.foreground, row.color)
                        Accessible.name: text
                    }
                    Label {
                        visible: view.core
                        Layout.preferredWidth: Math.min(235, row.width * 0.30)
                        Layout.alignment: Qt.AlignTop
                        text: row.source
                        textFormat: Text.PlainText
                        color: row.foreground
                        elide: Text.ElideRight
                        ToolTip.visible: metadata.hovered
                        ToolTip.delay: 400
                        ToolTip.text: [row.source, row.entry.instance || "", row.entry.profile || ""]
                                      .filter(part => part.length).join("\n")
                        HoverHandler { id: metadata }
                    }
                    Label {
                        id: message
                        objectName: "logMessage"
                        Layout.fillWidth: true
                        Layout.alignment: Qt.AlignTop
                        text: view.messageText(row.entry)
                        textFormat: Text.PlainText
                        color: row.foreground
                        wrapMode: Text.Wrap
                        font.family: "monospace"
                    }
                    ToolButton {
                        objectName: "copyLogDebugInfo"
                        visible: !!row.entry.debugInfo
                        Layout.alignment: Qt.AlignTop
                        text: qsTr("Copy debug info")
                        onClicked: backend.copy(row.entry.debugInfo)
                    }
                }
            }

            Label {
                anchors.centerIn: parent
                width: Math.max(0, log.width - 18)
                visible: !log.count
                text: levelPicker.currentIndex !== 0 && view.recordsAvailable
                    ? qsTr("No matching log entries.") : view.emptyText
                textFormat: Text.PlainText
                wrapMode: Text.Wrap
                horizontalAlignment: Text.AlignHCenter
            }
        }
    }
}
