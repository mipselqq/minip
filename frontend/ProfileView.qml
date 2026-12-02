import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

Item {
    id: view
    property var groups: backend.state.groups || []
    property string sidebarGroup: ""
    property string focusedGroup: ""
    property string currentId: ""
    property string rangeAnchor: ""
    property var selected: Object.create(null)
    property bool groupSelectedAll: false
    property string scrollKey: ""
    property real scrollOffset: 0
    readonly property var columns: [qsTr("No."), qsTr("Type"), qsTr("Core"), qsTr("Name"),
                                    qsTr("Rx speed"), qsTr("Connection time"), qsTr("Site Rank"),
                                    qsTr("Rx traffic"), qsTr("Tx traffic")]
    readonly property var widths: [56, 88, 85, 235, 105, 145, 86, 100, 100]
    readonly property int baseWidth: widths.reduce((total, width) => total + width, 0)
    readonly property int rowHeight: Math.max(26, Math.ceil(tableMetrics.height + 8))

    signal rowMenu(string profile, var ids)
    signal groupMenu(string group)
    signal activation(string profile)
    signal focusedProfileChanged(string profile)
    signal pasteRequested(string group)

    function cellWidth(column) {
        return widths[column] + (column === 3 ? Math.max(0, table.width - baseWidth) : 0)
    }

    function choose(ids) {
        const next = Object.create(null)
        for (const id of ids)
            next[id] = true
        selected = next
    }

    function focusProfile(id, group) {
        if (id !== currentId) {
            currentId = id
            focusedProfileChanged(id)
        }
        focusedGroup = group
    }

    function clickProfile(id, group, modifiers) {
        groupSelectedAll = false
        if (modifiers & Qt.ShiftModifier) {
            choose(rangeAnchor ? profileTable.range(rangeAnchor, id) : [id])
        } else if (modifiers & Qt.ControlModifier) {
            const ids = Object.keys(selected)
            choose(selected[id] ? ids.filter(other => other !== id) : ids.concat([id]))
            rangeAnchor = id
        } else {
            choose([id])
            rangeAnchor = id
        }
        focusProfile(id, group)
        table.forceActiveFocus()
    }

    function contextProfile(id, group) {
        groupSelectedAll = false
        if (!selected[id]) {
            choose([id])
            rangeAnchor = id
        }
        focusProfile(id, group)
        table.forceActiveFocus()
        rowMenu(id, Object.keys(selected))
    }

    function selectAll() {
        if (!profileTable.grouped || groupSelectedAll) {
            choose(profileTable.matching())
            return
        }
        let group = focusedGroup || sidebarGroup
        if (!group || profileTable.groupIndex(group) < 0)
            group = profileTable.groupAt(firstVisibleRow())
        if (!group) return
        choose(profileTable.matching(group))
        groupSelectedAll = true
    }

    function groupClicked(group) {
        sidebarGroup = group
        if (!profileTable.grouped) return
        focusedGroup = group
        groupSelectedAll = false
        const row = profileTable.groupIndex(group)
        if (row >= 0)
            table.positionViewAtIndex(row, ListView.Beginning)
    }

    function reorder(group, target) {
        if (!backend.ready || !group || !target || group === target) return
        const ids = groups.map(item => item.id)
        const from = ids.indexOf(group)
        const to = ids.indexOf(target)
        if (from < 0 || to < 0) return
        ids.splice(from, 1)
        ids.splice(to, 0, group)
        backend.request("reorder_groups", { groups: ids })
    }

    function dropGroup(group, item, point) {
        const p = item.mapToItem(sidebar, point.x, point.y)
        if (p.x >= 0 && p.x < sidebar.width && p.y >= 0 && p.y < sidebar.height) {
            const target = Math.floor((p.y + sidebar.contentY - sidebar.originY) / rowHeight)
            if (groups[target]) reorder(group, groups[target].id)
        } else if (profileTable.grouped) {
            const t = item.mapToItem(table, point.x, point.y)
            if (t.x >= 0 && t.x < table.width && t.y >= 0 && t.y < table.height) {
                const row = Math.floor((t.y + table.contentY - table.originY) / rowHeight)
                reorder(group, profileTable.groupAt(row))
            }
        }
    }

    function firstVisibleRow() {
        return Math.max(0, Math.floor((table.contentY - table.originY) / rowHeight))
    }

    function focusTable() { table.forceActiveFocus() }

    function restoreSelection(id) {
        const profile = id ? profileTable.profile(id) : null
        currentId = profile && profile.id ? id : ""
        focusedGroup = profile && profile.group ? profile.group : ""
        sidebarGroup = focusedGroup
        rangeAnchor = currentId
        groupSelectedAll = false
        choose(currentId ? [currentId] : [])
    }

    FontMetrics { id: tableMetrics; font: prototype.font }
    Label { id: prototype; visible: false }

    Connections {
        target: profileTable
        function onOrderAboutToChange() {
            view.scrollKey = profileTable.keyAt(view.firstVisibleRow())
            view.scrollOffset = (table.contentY - table.originY) % view.rowHeight
        }
        function onOrderChanged() {
            let row = profileTable.indexOf(view.scrollKey)
            if (row < 0 && view.scrollKey.startsWith("group:"))
                row = profileTable.indexOf(view.currentId)
            if (row < 0) return
            table.forceLayout()
            const bottom = Math.max(0, table.contentHeight - table.height)
            table.contentY = table.originY + Math.min(bottom, row * view.rowHeight + view.scrollOffset)
        }
    }

    SplitView {
        anchors.fill: parent

        ListView {
            id: sidebar
            objectName: "sidebar"
            SplitView.preferredWidth: 178
            SplitView.minimumWidth: 105
            clip: true
            model: view.groups
            reuseItems: true
            cacheBuffer: 80
            boundsBehavior: Flickable.StopAtBounds

            ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
            Keys.onPressed: function(event) {
                if (event.matches(StandardKey.Paste)) {
                    event.accepted = true
                    view.pasteRequested(view.sidebarGroup)
                }
            }

            delegate: ItemDelegate {
                id: groupItem
                required property var modelData
                width: sidebar.width
                height: view.rowHeight
                text: modelData.name
                highlighted: view.sidebarGroup === modelData.id
                icon.name: modelData.managed_by ? "folder-download" : "folder"
                onClicked: view.groupClicked(modelData.id)
                Keys.onMenuPressed: view.groupMenu(modelData.id)
                ToolTip.visible: hovered && groupLabel.truncated
                ToolTip.text: text
                contentItem: Label {
                    id: groupLabel
                    text: groupItem.text
                    textFormat: Text.PlainText
                    elide: Text.ElideRight
                    verticalAlignment: Text.AlignVCenter
                    color: groupItem.highlighted ? palette.highlightedText : palette.text
                }
                TapHandler {
                    acceptedButtons: Qt.RightButton
                    onTapped: view.groupMenu(groupItem.modelData.id)
                }
                DragHandler {
                    target: null
                    acceptedDevices: PointerDevice.Mouse
                    onActiveChanged: if (!active && Math.abs(translation.y) > 5)
                                         view.dropGroup(groupItem.modelData.id, groupItem, centroid.position)
                }
            }

            TapHandler {
                acceptedButtons: Qt.RightButton
                onTapped: function(point) {
                    if (sidebar.indexAt(point.position.x, point.position.y + sidebar.contentY) < 0)
                        view.groupMenu("")
                }
            }

            Label {
                anchors.fill: parent
                anchors.margins: 10
                visible: sidebar.count === 0
                text: qsTr("No groups")
                wrapMode: Text.Wrap
            }
        }

        ColumnLayout {
            SplitView.fillWidth: true
            SplitView.minimumWidth: 280
            spacing: 0

            Item {
                Layout.fillWidth: true
                implicitHeight: headers.implicitHeight
                clip: true

                Row {
                    id: headers
                    x: -table.contentX
                    Repeater {
                        model: view.columns
                        Column {
                            id: header
                            required property string modelData
                            required property int index
                            width: view.cellWidth(index)
                            Button {
                                width: parent.width
                                leftPadding: 5
                                rightPadding: 5
                                text: header.modelData + (profileTable.sortColumn === header.index
                                      ? (profileTable.sortDirection === 1 ? " ↑" : " ↓") : "")
                                onClicked: profileTable.cycleSort(header.index)
                            }
                            TextField {
                                width: parent.width
                                leftPadding: 5
                                placeholderText: qsTr("Filter")
                                Accessible.name: qsTr("Filter %1").arg(header.modelData)
                                onTextEdited: profileTable.filter(header.index, text)
                            }
                        }
                    }
                }
            }

            ListView {
                id: table
                objectName: "table"
                Layout.fillWidth: true
                Layout.fillHeight: true
                clip: true
                focus: true
                activeFocusOnTab: true
                model: profileTable
                reuseItems: true
                cacheBuffer: 100
                boundsBehavior: Flickable.StopAtBounds
                flickableDirection: Flickable.AutoFlickIfNeeded
                contentWidth: Math.max(view.baseWidth, width)

                ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
                ScrollBar.horizontal: ScrollBar { policy: ScrollBar.AsNeeded }

                Keys.onPressed: function(event) {
                    if (event.matches(StandardKey.Paste)) {
                        event.accepted = true
                        view.pasteRequested(profileTable.grouped ? view.focusedGroup || view.sidebarGroup
                                                               : view.sidebarGroup || view.focusedGroup)
                    } else if (event.matches(StandardKey.SelectAll)) {
                        event.accepted = true
                        if (!event.isAutoRepeat) view.selectAll()
                    } else if (event.key === Qt.Key_Up || event.key === Qt.Key_Down) {
                        event.accepted = true
                        const direction = event.key === Qt.Key_Up ? -1 : 1
                        const row = profileTable.nextProfile(profileTable.indexOf(view.currentId), direction)
                        if (row >= 0) {
                            view.clickProfile(profileTable.profileAt(row), profileTable.groupAt(row), event.modifiers)
                            table.positionViewAtIndex(row, ListView.Contain)
                        }
                    } else if (event.key === Qt.Key_Return || event.key === Qt.Key_Enter) {
                        event.accepted = true
                        if (view.currentId) view.activation(view.currentId)
                    } else if (event.key === Qt.Key_Menu && view.currentId) {
                        event.accepted = true
                        view.contextProfile(view.currentId, view.focusedGroup)
                    }
                }
                Keys.onReleased: function(event) {
                    if (event.key === Qt.Key_Control) view.groupSelectedAll = false
                }
                onActiveFocusChanged: if (!activeFocus) view.groupSelectedAll = false

                delegate: ItemDelegate {
                    id: row
                    required property bool groupHeader
                    required property string profileId
                    required property string groupId
                    required property string groupName
                    required property var cells
                    required property string coreReason
                    required property string rankEstimate
                    required property string measurementTip
                    required property bool missing
                    readonly property bool activeProfile: !groupHeader && !!backend.connection.active
                                                          && backend.connection.active.profile === profileId
                    readonly property color foreground: highlighted ? palette.highlightedText : palette.text
                    width: table.contentWidth
                    height: view.rowHeight
                    highlighted: !groupHeader && !!view.selected[profileId]
                    padding: 0
                    hoverEnabled: true
                    focusPolicy: Qt.NoFocus
                    Accessible.name: groupHeader ? groupName : cells[3] || ""
                    Accessible.description: activeProfile ? desktop.healthTip : missing ? qsTr("Missing from subscription") : ""
                    // Pointer handlers keep the modifiers available for range and toggle selection.
                    TapHandler {
                        id: selectionTap
                        acceptedButtons: Qt.LeftButton
                        onTapped: function() {
                            if (row.groupHeader) view.groupClicked(row.groupId)
                            else view.clickProfile(row.profileId, row.groupId, selectionTap.point.modifiers)
                        }
                        onDoubleTapped: if (!row.groupHeader) view.activation(row.profileId)
                    }
                    TapHandler {
                        acceptedButtons: Qt.RightButton
                        onTapped: function() {
                            if (row.groupHeader) view.groupMenu(row.groupId)
                            else view.contextProfile(row.profileId, row.groupId)
                        }
                    }
                    DragHandler {
                        enabled: row.groupHeader
                        acceptedDevices: PointerDevice.Mouse
                        target: null
                        onActiveChanged: if (!active && Math.abs(translation.y) > 5)
                                             view.dropGroup(row.groupId, row, centroid.position)
                    }

                    contentItem: Item {
                        Rectangle {
                            anchors.fill: parent
                            visible: row.groupHeader
                            color: row.palette.alternateBase
                        }
                        Label {
                            visible: row.groupHeader
                            anchors.fill: parent
                            leftPadding: 7
                            verticalAlignment: Text.AlignVCenter
                            font.bold: true
                            color: row.foreground
                            text: row.groupName
                            textFormat: Text.PlainText
                            elide: Text.ElideRight
                        }
                        Row {
                            anchors.fill: parent
                            visible: !row.groupHeader
                            Repeater {
                                model: row.groupHeader ? 0 : view.columns.length
                                Item {
                                    id: cell
                                    required property int index
                                    width: view.cellWidth(index)
                                    height: row.height
                                    readonly property string tip: index === 2 ? row.coreReason
                                        : index === 4 || index === 5 ? row.measurementTip
                                        : index === 6 ? row.rankEstimate
                                        : index === 3 ? (row.activeProfile ? desktop.healthTip : "")
                                                       + (row.missing ? "\n" + qsTr("Missing from subscription") : "")
                                        : ""
                                    RowLayout {
                                        anchors.fill: parent
                                        anchors.leftMargin: 5
                                        anchors.rightMargin: 5
                                        spacing: 4
                                        Image {
                                            visible: cell.index === 3 && row.activeProfile && desktop.marker !== ""
                                            source: visible ? "image://status/" + desktop.marker : ""
                                            Layout.preferredWidth: 16
                                            Layout.preferredHeight: 16
                                        }
                                        Label {
                                            Layout.fillWidth: true
                                            text: row.cells[cell.index] || ""
                                            textFormat: Text.PlainText
                                            color: row.foreground
                                            elide: Text.ElideRight
                                            horizontalAlignment: cell.index === 0 || cell.index >= 4 ? Text.AlignRight : Text.AlignLeft
                                        }
                                        Label {
                                            visible: cell.index === 3 && row.missing
                                            text: qsTr("Missing")
                                            color: row.foreground
                                            font.italic: true
                                        }
                                    }
                                    HoverHandler { id: hover }
                                    ToolTip.visible: hover.hovered && tip.length > 0
                                    ToolTip.delay: 450
                                    ToolTip.text: tip.trim()
                                }
                            }
                        }
                        Rectangle {
                            anchors.fill: parent
                            color: "transparent"
                            border.color: row.highlighted ? row.palette.highlightedText : row.palette.highlight
                            visible: !row.groupHeader && table.activeFocus && view.currentId === row.profileId
                        }
                    }
                }

                Label {
                    anchors.centerIn: parent
                    visible: table.count === 0
                    text: qsTr("No matching profiles")
                }
            }
        }
    }
}
