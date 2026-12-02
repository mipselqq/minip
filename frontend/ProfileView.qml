import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "MeasurementColors.js" as Colors

Item {
    id: view
    property var groups: backend.state.groups || []
    property bool foreground: true
    property alias trafficOpen: traffic.visible
    property string sidebarGroup: ""
    property string focusedGroup: ""
    property string currentId: ""
    property string rangeAnchor: ""
    property var selected: Object.create(null)
    property bool groupSelectedAll: false
    property string scrollKey: ""
    property real scrollOffset: 0
    property bool filtersVisible: false
    property var filters: ({})
    readonly property int filterCount: Object.values(filters).filter(value => value.trim() !== "").length
    readonly property int nameColumn: 3
    readonly property int cellPadding: 7
    readonly property int markerSize: 16
    readonly property int markerGap: 5
    readonly property var columns: [qsTr("No."), qsTr("Type"), qsTr("Core"), qsTr("Name"),
                                    qsTr("Rx speed"), qsTr("Connection time"), qsTr("Site Rank"),
                                    qsTr("Rx traffic"), qsTr("Tx traffic")]
    readonly property var widths: [56, 88, 85, 235, 105, 145, 86, 100, 100]
    readonly property int baseWidth: widths.reduce((total, width) => total + width, 0)
    readonly property int scrollbarGutter: table.contentHeight > table.height
                                             ? Math.ceil(tableScroll.implicitWidth) : 0
    readonly property int rowHeight: Math.max(26, Math.ceil(tableMetrics.height + 8))

    signal rowMenu(string profile, var ids)
    signal groupMenu(string group)
    signal activation(string profile)
    signal focusedProfileChanged(string profile)

    function cellWidth(column) {
        return widths[column] + (column === 3 ? Math.max(0, table.width - scrollbarGutter - baseWidth) : 0)
    }

    function editFilter(column, text) {
        const next = Object.assign({}, filters)
        next[column] = text
        filters = next
        profileTable.filter(column, text)
    }

    function clearFilters() {
        filters = ({})
        profileTable.clearFilters()
    }

    function showFilters() {
        filtersVisible = true
        const editor = filterFields.itemAt(nameColumn)
        if (!editor) return
        const left = editor.x
        const right = left + editor.width
        if (left < table.contentX)
            table.contentX = left
        else if (right > table.contentX + table.width - scrollbarGutter)
            table.contentX = right - table.width + scrollbarGutter
        editor.forceActiveFocus(Qt.ShortcutFocusReason)
    }

    function hideFilters() {
        filtersVisible = false
        focusTable()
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

    function escapeTable() {
        sidebarGroup = ""
        groupSelectedAll = false
        hideFilters()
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
        sidebarGroup = ""
        rangeAnchor = currentId
        groupSelectedAll = false
        choose(currentId ? [currentId] : [])
    }

    component GroupPointer: MouseArea {
        id: pointer
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton
        preventStealing: true
        required property string group
        property point pressedAt
        onPressed: mouse => { pressedAt = Qt.point(mouse.x, mouse.y) }
        onReleased: mouse => {
            if (Math.abs(mouse.y - pressedAt.y) > 8)
                view.dropGroup(group, pointer, Qt.point(mouse.x, mouse.y))
            else if (containsMouse)
                view.groupClicked(group)
        }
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
            table.positionViewAtIndex(row, ListView.Beginning)
            const bottom = Math.max(0, table.contentHeight - table.height)
            table.contentY = Math.min(table.originY + bottom, table.contentY + view.scrollOffset)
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
            delegate: ItemDelegate {
                id: groupItem
                required property var modelData
                width: sidebar.width
                height: view.rowHeight
                text: modelData.name
                highlighted: view.sidebarGroup === modelData.id
                readonly property color selection: Colors.selectionSurface(palette.base, palette.highlight)
                icon.name: modelData.managed_by ? "folder-download" : "folder"
                onClicked: view.groupClicked(modelData.id)
                Keys.onMenuPressed: view.groupMenu(modelData.id)
                ToolTip.visible: hovered && groupLabel.truncated
                ToolTip.text: text
                background: Rectangle {
                    color: groupItem.highlighted ? groupItem.selection : groupItem.hovered
                        ? Colors.blend(groupItem.palette.window, groupItem.palette.highlight, 0.10)
                        : "transparent"
                    border.color: groupItem.palette.highlight
                    border.width: groupItem.visualFocus ? 1 : 0
                }
                contentItem: Label {
                    id: groupLabel
                    text: groupItem.text
                    textFormat: Text.PlainText
                    elide: Text.ElideRight
                    verticalAlignment: Text.AlignVCenter
                    color: groupItem.highlighted
                        ? Colors.selectionText(palette.text, groupItem.selection, palette.highlightedText)
                        : palette.text
                }
                TapHandler {
                    acceptedButtons: Qt.RightButton
                    onTapped: view.groupMenu(groupItem.modelData.id)
                }
                GroupPointer { group: groupItem.modelData.id }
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

            Rectangle {
                id: headerStrip
                objectName: "headerStrip"
                Layout.fillWidth: true
                implicitHeight: view.rowHeight + 4
                color: prototype.palette.window
                clip: true

                Row {
                    id: headers
                    x: -table.contentX
                    height: parent.height
                    Repeater {
                        model: view.columns
                        AbstractButton {
                            id: header
                            required property string modelData
                            required property int index
                            readonly property bool sorted: profileTable.sortColumn === index
                            width: view.cellWidth(index)
                            height: headers.height
                            padding: 0
                            hoverEnabled: true
                            activeFocusOnTab: true
                            text: modelData
                            Accessible.description: !sorted ? qsTr("Original order")
                                : profileTable.sortDirection === 1 ? qsTr("Ascending") : qsTr("Descending")
                            onClicked: profileTable.cycleSort(index)

                            background: Rectangle {
                                color: header.down || header.hovered
                                    ? Colors.blend(headerStrip.color, header.palette.highlight, header.down ? 0.22 : 0.12)
                                    : "transparent"
                                border.color: header.palette.highlight
                                border.width: header.visualFocus ? 1 : 0
                            }
                            contentItem: Item {
                                Label {
                                    anchors.fill: parent
                                    leftPadding: view.cellPadding
                                    rightPadding: header.sorted ? 21 : view.cellPadding
                                    text: header.text
                                    elide: Text.ElideRight
                                    verticalAlignment: Text.AlignVCenter
                                    horizontalAlignment: header.index === 0 || header.index >= 4 ? Text.AlignRight : Text.AlignLeft
                                }
                                Label {
                                    visible: header.sorted
                                    anchors.right: parent.right
                                    anchors.rightMargin: view.cellPadding
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: profileTable.sortDirection === 1 ? "▴" : "▾"
                                    Accessible.ignored: true
                                }
                                Rectangle {
                                    width: 1
                                    height: parent.height - 8
                                    anchors.right: parent.right
                                    anchors.verticalCenter: parent.verticalCenter
                                    color: Colors.blend(headerStrip.color, header.palette.windowText, 0.15)
                                }
                            }
                        }
                    }
                }
                Rectangle {
                    anchors.bottom: parent.bottom
                    width: parent.width
                    height: 1
                    color: Colors.blend(headerStrip.color, prototype.palette.windowText, 0.20)
                }
            }

            Rectangle {
                objectName: "filterStrip"
                Layout.fillWidth: true
                visible: view.filtersVisible
                implicitHeight: filterRow.implicitHeight + 4
                color: prototype.palette.window
                clip: true

                Row {
                    id: filterRow
                    x: -table.contentX
                    anchors.verticalCenter: parent.verticalCenter
                    Repeater {
                        id: filterFields
                        model: view.columns
                        TextField {
                            required property string modelData
                            required property int index
                            objectName: "columnFilter" + index
                            width: view.cellWidth(index)
                            leftPadding: view.cellPadding
                            placeholderText: qsTr("Filter")
                            Accessible.name: qsTr("Filter %1").arg(modelData)
                            text: view.filters[index] || ""
                            onTextEdited: view.editFilter(index, text)
                            Keys.onEscapePressed: view.escapeTable()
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
                contentWidth: Math.max(view.baseWidth + view.scrollbarGutter, width)
                currentIndex: -1
                keyNavigationEnabled: false
                maximumFlickVelocity: 0

                function scrollPixels(event) {
                    if (event.phase === Qt.ScrollMomentum) return
                    const precise = !!(event.pixelDelta.x || event.pixelDelta.y)
                    const units = precise ? event.pixelDelta : event.angleDelta
                    const scale = precise ? 1 : Qt.styleHints.wheelScrollLines * view.rowHeight / 120
                    let dx = units.x
                    let dy = units.y
                    if (event.modifiers & Qt.ShiftModifier && !dx) {
                        dx = dy
                        dy = 0
                    }
                    contentX = Math.max(originX, Math.min(originX + Math.max(0, contentWidth - width),
                                                           contentX - dx * scale))
                    contentY = Math.max(originY, Math.min(originY + Math.max(0, contentHeight - height),
                                                           contentY - dy * scale))
                }

                WheelHandler {
                    target: null
                    acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
                    onWheel: event => table.scrollPixels(event)
                }
                WheelHandler {
                    target: null
                    orientation: Qt.Horizontal
                    acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
                    onWheel: event => table.scrollPixels(event)
                }

                ScrollBar.vertical: ScrollBar {
                    id: tableScroll
                    policy: ScrollBar.AsNeeded
                }
                ScrollBar.horizontal: ScrollBar { policy: ScrollBar.AsNeeded }

                Keys.onPressed: function(event) {
                    if (event.matches(StandardKey.SelectAll)) {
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
                    required property int index
                    required property bool groupHeader
                    required property string profileId
                    required property string groupId
                    required property string groupName
                    required property var cells
                    required property string coreReason
                    required property string rankEstimate
                    required property string measurementTip
                    required property bool missing
                    required property var rateValue
                    required property var headersValue
                    readonly property bool activeProfile: !groupHeader && !!backend.connection.active
                                                          && backend.connection.active.profile === profileId
                    readonly property bool showMarker: activeProfile && desktop.marker !== ""
                    readonly property color foreground: highlighted
                        ? Colors.selectionText(palette.text, surface, palette.highlightedText)
                        : groupHeader ? palette.windowText : palette.text
                    readonly property color stripe: index % 2 ? palette.alternateBase : palette.base
                    readonly property color surface: highlighted ? Colors.selectionSurface(stripe, palette.highlight)
                        : groupHeader ? palette.window
                        : hovered ? Colors.blend(stripe, palette.highlight, 0.10) : stripe
                    width: table.contentWidth
                    height: view.rowHeight
                    highlighted: !groupHeader && !!view.selected[profileId]
                    padding: 0
                    hoverEnabled: true
                    focusPolicy: Qt.NoFocus
                    Accessible.name: groupHeader ? groupName : cells[3] || ""
                    Accessible.description: activeProfile ? desktop.healthTip : missing ? qsTr("Missing from subscription") : ""
                    HoverHandler { id: rowHover }
                    readonly property string tip: {
                        if (groupHeader || !rowHover.hovered) return ""
                        let x = rowHover.point.position.x
                        for (let column = 0; column < view.columns.length; ++column) {
                            if (x < view.cellWidth(column)) {
                                switch (column) {
                                case 2: return coreReason
                                case 3: return ((activeProfile ? desktop.healthTip : "")
                                               + (missing ? "\n" + qsTr("Missing from subscription") : "")).trim()
                                case 4:
                                case 5: return measurementTip
                                case 6: return rankEstimate
                                default: return ""
                                }
                            }
                            x -= view.cellWidth(column)
                        }
                        return ""
                    }
                    ToolTip.visible: tip.length > 0
                    ToolTip.delay: 450
                    ToolTip.text: tip
                    // Pointer handlers keep the modifiers available for range and toggle selection.
                    TapHandler {
                        id: selectionTap
                        enabled: !row.groupHeader
                        acceptedButtons: Qt.LeftButton
                        onTapped: function() {
                            view.clickProfile(row.profileId, row.groupId, selectionTap.point.modifiers)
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
                    GroupPointer {
                        enabled: row.groupHeader
                        group: row.groupId
                    }

                    background: Rectangle {
                        color: row.surface
                    }
                    contentItem: Item {
                        Label {
                            visible: row.groupHeader
                            anchors.fill: parent
                            leftPadding: view.cellPadding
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
                                Label {
                                    required property int index
                                    width: view.cellWidth(index)
                                    height: row.height
                                    leftPadding: view.cellPadding + (index === view.nameColumn && row.showMarker
                                                                   ? view.markerSize + view.markerGap : 0)
                                    rightPadding: view.cellPadding
                                    text: (row.cells[index] || "") + (index === 3 && row.missing
                                         ? " · " + qsTr("Missing") : "")
                                    textFormat: Text.PlainText
                                    color: row.highlighted || (index !== 4 && index !== 5) ? row.foreground
                                        : Colors.measurement(index === 4 ? row.rateValue : row.headersValue,
                                                             index === 5, row.foreground, row.surface)
                                    elide: Text.ElideRight
                                    verticalAlignment: Text.AlignVCenter
                                    horizontalAlignment: index === 0 || index >= 4 ? Text.AlignRight : Text.AlignLeft
                                }
                            }
                        }
                        Image {
                            x: view.cellWidth(0) + view.cellWidth(1) + view.cellWidth(2) + view.cellPadding
                            // The font's visible glyphs sit slightly below the row midpoint.
                            y: Math.round((parent.height - height) / 2) + 1
                            width: view.markerSize
                            height: view.markerSize
                            visible: row.showMarker
                            source: visible ? "image://status/" + desktop.marker : ""
                        }
                        Rectangle {
                            anchors.fill: parent
                            color: "transparent"
                            border.color: row.palette.highlight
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
            ConnectionDrawer {
                id: traffic
                visible: false
                Layout.fillWidth: true
                Layout.preferredHeight: Math.min(290, Math.max(148, view.height * 0.43))
                activeWindow: view.foreground
            }
        }
    }
}
