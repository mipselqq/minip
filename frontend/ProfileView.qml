import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import "MeasurementColors.js" as Colors

Item {
    id: view
    property var groups: backend.state.groups || []
    property bool foreground: true
    property alias trafficOpen: traffic.opened
    readonly property alias speedtest: traffic.speedtest
    property alias trafficTab: traffic.currentTab
    property alias operations: traffic.operations
    property int diagnosticsHeight: 0
    readonly property real maximumDiagnosticsHeight: Math.max(0, height - headerStrip.height
        - (filtersVisible ? filterStrip.height : 0) - diagnosticHandle.implicitHeight - 3 * rowHeight)
    readonly property real minimumDiagnosticsHeight: Math.min(maximumDiagnosticsHeight,
        Math.max(132, traffic.minimumContentHeight))
    signal authorizeTun()
    property var selectedGroups: Object.create(null)
    property string groupAnchor: ""
    readonly property var sidebarIds: Object.keys(selectedGroups)
    readonly property string sidebarGroup: sidebarIds.length === 1 ? sidebarIds[0] : ""
    property string focusedGroup: ""
    property string currentId: ""
    property string rangeAnchor: ""
    property var selected: Object.create(null)
    property bool groupSelectedAll: false
    property string scrollKey: ""
    property real scrollOffset: 0
    property bool filtersVisible: false
    property var filters: ({})
    readonly property var activeFilters: profileTable.activeFilters
    readonly property int filterCount: Object.keys(activeFilters).length
    readonly property int nameColumn: 3
    readonly property int cellPadding: 7
    readonly property int resizeHandleThickness: 12
    readonly property var columns: [qsTr("No."), qsTr("Type"), qsTr("Core"), qsTr("Name"),
                                    qsTr("Connection time"), qsTr("Rx speed"), qsTr("Site Rank"),
                                    qsTr("Rx traffic"), qsTr("Tx traffic")]
    readonly property var widths: [56, 88, 85, Qt.platform.os === "windows" ? 200 : 235, 145, 105, 86, 100, 100]
    readonly property int baseWidth: widths.reduce((total, width) => total + width, 0)
    readonly property int scrollbarGutter: table.contentHeight > table.height
                                             ? Math.ceil(tableScroll.implicitWidth) : 0
    readonly property int rowHeight: Qt.platform.os === "windows"
        ? Math.max(23, Math.ceil(tableMetrics.height + 7)) : Math.max(26, Math.ceil(tableMetrics.height + 8))

    signal rowMenu(string profile, var ids)
    signal groupMenu(var ids)
    signal removeGroupSubscriptions(var ids)
    signal activation(string profile)
    signal focusedProfileChanged(string profile)

    onGroupsChanged: {
        const remaining = selection(groups.map(group => group.id))
        if (sidebarIds.some(id => !remaining[id]))
            selectedGroups = selection(sidebarIds.filter(id => remaining[id]))
        if (!remaining[groupAnchor]) groupAnchor = ""
        if (!remaining[focusedGroup]) focusedGroup = ""
    }

    function clampDiagnosticsHeight(value) {
        return Math.max(minimumDiagnosticsHeight, Math.min(maximumDiagnosticsHeight, value))
    }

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

    function selection(ids) {
        const next = Object.create(null)
        for (const id of ids)
            next[id] = true
        return next
    }

    function choose(ids) { selected = selection(ids) }

    function discardRemovedProfiles() {
        const remaining = id => !!profileTable.profile(id).id
        choose(Object.keys(selected).filter(remaining))
        if (currentId && !remaining(currentId)) currentId = ""
        if (rangeAnchor && !remaining(rangeAnchor)) rangeAnchor = ""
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
        clearGroupSelection()
        groupSelectedAll = false
        hideFilters()
    }

    function clearGroupSelection() {
        selectedGroups = Object.create(null)
        groupAnchor = ""
    }

    function groupClicked(group, modifiers = Qt.NoModifier) {
        if ((modifiers & Qt.ShiftModifier) && groupAnchor) {
            const ids = groups.map(item => item.id)
            const start = ids.indexOf(groupAnchor)
            const end = ids.indexOf(group)
            selectedGroups = selection(ids.slice(Math.min(start, end), Math.max(start, end) + 1))
        } else {
            if (modifiers & Qt.ControlModifier)
                selectedGroups = selection(selectedGroups[group]
                    ? sidebarIds.filter(id => id !== group) : sidebarIds.concat([group]))
            else
                selectedGroups = selection([group])
            groupAnchor = group
        }

        if (!profileTable.grouped) return
        focusedGroup = group
        groupSelectedAll = false
        const row = profileTable.groupIndex(group)
        if (row >= 0)
            table.positionViewAtIndex(row, ListView.Beginning)
    }

    function groupTargets(group) {
        if (!selectedGroups[group]) {
            selectedGroups = selection([group])
            groupAnchor = group
        }
        return groups.filter(item => selectedGroups[item.id]).map(item => item.id)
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
            const target = sidebar.indexAt(p.x + sidebar.contentX, p.y + sidebar.contentY)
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

    function focusSidebar() { sidebar.forceActiveFocus() }

    function focusTable() { table.forceActiveFocus() }

    function restoreSelection(id) {
        const profile = id ? profileTable.profile(id) : null
        currentId = profile && profile.id ? id : ""
        focusedGroup = profile && profile.group ? profile.group : ""
        clearGroupSelection()
        rangeAnchor = currentId
        groupSelectedAll = false
        choose(currentId ? [currentId] : [])
    }

    component GroupPointer: MouseArea {
        id: pointer
        objectName: "groupDragArea"
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton
        preventStealing: true
        required property string group
        property Item focusTarget
        property point pressedAt
        property bool draggingGroup: false
        cursorShape: draggingGroup ? Qt.ClosedHandCursor : Qt.ArrowCursor
        onPressed: mouse => {
            pressedAt = Qt.point(mouse.x, mouse.y)
            draggingGroup = false
            if (focusTarget) {
                focusTarget.forceActiveFocus(Qt.MouseFocusReason)
                view.groupClicked(group, mouse.modifiers)
            }
        }
        onPositionChanged: mouse => {
            if (pressed && Math.abs(mouse.y - pressedAt.y) > 8)
                draggingGroup = true
        }
        onReleased: mouse => {
            draggingGroup = false
            if (Math.abs(mouse.y - pressedAt.y) > 8)
                view.dropGroup(group, pointer, Qt.point(mouse.x, mouse.y))
            else if (!focusTarget && containsMouse)
                view.groupClicked(group, mouse.modifiers)
        }
        onCanceled: draggingGroup = false
    }

    FontMetrics { id: tableMetrics; font: prototype.font }
    Label { id: prototype; visible: false }

    component ResizeGrip: Item {
        id: grip
        property bool vertical: false
        property bool engaged: false

        Rectangle {
            anchors.centerIn: parent
            width: grip.vertical ? 1 : parent.width
            height: grip.vertical ? parent.height : 1
            color: Colors.blend(prototype.palette.window, prototype.palette.windowText, 0.20)
        }
        Rectangle {
            anchors.centerIn: parent
            width: grip.vertical ? 3 : 30
            height: grip.vertical ? 30 : 3
            radius: 1.5
            color: Colors.blend(prototype.palette.window, prototype.palette.windowText, grip.engaged ? 0.45 : 0.28)
        }
    }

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
        id: panes
        anchors.fill: parent

        handle: ResizeGrip {
            objectName: "sidebarSplitter"
            implicitWidth: view.resizeHandleThickness
            implicitHeight: panes.height
            vertical: true
            engaged: SplitHandle.hovered || SplitHandle.pressed
        }

        PixelListView {
            id: sidebar
            readonly property int rowHeight: view.rowHeight
            readonly property int scrollbarGutter: contentHeight > height ? Math.ceil(sidebarScroll.implicitWidth) : 0
            wheelStep: rowHeight
            objectName: "sidebar"
            SplitView.preferredWidth: 200
            SplitView.minimumWidth: 105
            clip: true
            model: view.groups
            activeFocusOnTab: true
            Keys.onPressed: event => {
                if (event.matches(StandardKey.Undo)) {
                    event.accepted = true
                    if (!event.isAutoRepeat && backend.ready) backend.request("undo")
                } else if (event.matches(StandardKey.SelectAll)) {
                    event.accepted = true
                    if (!event.isAutoRepeat)
                        view.selectedGroups = view.selection(view.groups.map(group => group.id))
                }
            }
            Keys.onDeletePressed: event => {
                if (!event.isAutoRepeat && event.modifiers === Qt.NoModifier && view.sidebarIds.length)
                    view.removeGroupSubscriptions(view.sidebarIds)
            }
            reuseItems: true
            cacheBuffer: 80

            readonly property Rectangle surface: Rectangle {
                parent: sidebar
                anchors.fill: parent
                z: -1
                color: prototype.palette.base
            }

            ScrollBar.vertical: ScrollBar {
                id: sidebarScroll
                policy: ScrollBar.AsNeeded
            }
            delegate: ItemDelegate {
                id: groupItem
                required property int index
                required property var modelData
                objectName: "sidebarGroupItem"
                width: sidebar.width - sidebar.scrollbarGutter
                height: sidebar.rowHeight
                padding: 0
                text: modelData.name
                highlighted: !!view.selectedGroups[modelData.id]
                readonly property color stripe: index % 2 ? palette.alternateBase : palette.base
                readonly property color surface: highlighted ? Colors.selectionSurface(stripe, palette.highlight)
                    : hovered ? Colors.blend(stripe, palette.highlight, 0.10) : stripe
                onClicked: view.groupClicked(modelData.id)
                Keys.onMenuPressed: view.groupMenu(view.groupTargets(modelData.id))
                ToolTip.visible: hovered && groupLabel.truncated
                ToolTip.text: text
                Accessible.name: profileCount.visible
                    ? qsTr("%1, %n profile(s)", "", modelData.profile_count).arg(text) : text
                contentItem: RowLayout {
                    spacing: view.cellPadding
                    Label {
                        id: groupLabel
                        Layout.leftMargin: view.cellPadding
                        Layout.fillWidth: true
                        text: groupItem.text
                        textFormat: Text.PlainText
                        elide: Text.ElideRight
                        font.bold: groupItem.visualFocus
                        color: groupItem.highlighted
                            ? Colors.selectionText(palette.text, groupItem.surface, palette.highlightedText) : palette.text
                    }
                    Label {
                        id: profileCount
                        Layout.rightMargin: view.cellPadding
                        visible: groupItem.modelData.profile_count !== undefined
                        text: visible ? Number(groupItem.modelData.profile_count).toLocaleString(Qt.locale(), "f", 0) : ""
                        color: groupLabel.color
                    }
                }
                background: Rectangle { color: groupItem.surface }
                PressTapHandler {
                    acceptedButtons: Qt.RightButton
                    onActivated: {
                        groupItem.forceActiveFocus(Qt.MouseFocusReason)
                        view.groupMenu(view.groupTargets(groupItem.modelData.id))
                    }
                }
                GroupPointer { group: groupItem.modelData.id; focusTarget: groupItem }
            }

            PressTapHandler {
                acceptedButtons: Qt.LeftButton | Qt.RightButton
                onActivated: function(position) {
                    if (sidebar.indexAt(position.x, position.y + sidebar.contentY) >= 0) return
                    view.focusSidebar()
                    if (point.pressedButtons & Qt.RightButton) view.groupMenu([])
                    else view.clearGroupSelection()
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
                            readonly property bool alignRight: index === 0 || index >= 4
                            readonly property string filterRule: view.activeFilters[index] || ""
                            readonly property string filterDescription: filterRule
                                ? qsTr('Filtered by "%1" rule').arg(filterRule) : ""
                            readonly property color surface: down || hovered
                                ? Colors.blend(headerStrip.color, palette.highlight, down ? 0.22 : 0.12)
                                : headerStrip.color
                            width: view.cellWidth(index)
                            height: headers.height
                            padding: 0
                            hoverEnabled: true
                            activeFocusOnTab: true
                            text: modelData
                            Accessible.description: {
                                const order = !sorted ? qsTr("Original order")
                                    : profileTable.sortDirection === 1 ? qsTr("Ascending") : qsTr("Descending")
                                return filterDescription ? order + ". " + filterDescription : order
                            }
                            onClicked: profileTable.cycleSort(index)

                            background: Rectangle {
                                color: header.surface
                                border.color: header.palette.highlight
                                border.width: header.visualFocus ? 1 : 0
                            }
                            contentItem: Item {
                                Row {
                                    id: headerTitle
                                    readonly property int rightPadding: header.sorted ? 21 : view.cellPadding
                                    anchors.left: header.alignRight ? undefined : parent.left
                                    anchors.right: header.alignRight ? parent.right : undefined
                                    anchors.leftMargin: view.cellPadding
                                    anchors.rightMargin: rightPadding
                                    anchors.verticalCenter: parent.verticalCenter
                                    spacing: 3

                                    Label {
                                        width: Math.min(implicitWidth, Math.max(0,
                                            header.width - view.cellPadding - headerTitle.rightPadding
                                            - (filterIndicator.visible ? filterIndicator.width + headerTitle.spacing : 0)))
                                        text: header.text
                                        elide: Text.ElideRight
                                    }
                                    Label {
                                        id: filterIndicator
                                        objectName: "columnFilterIndicator" + header.index
                                        visible: header.filterRule !== ""
                                        text: "*"
                                        font.bold: true
                                        color: Colors.readable(Qt.color("#f15c36"),
                                            Colors.luminance(header.surface), header.palette.windowText, 4.5)
                                        Accessible.ignored: true
                                        HoverHandler {
                                            id: filterHover
                                            objectName: "columnFilterHover"
                                        }
                                        ToolTip {
                                            id: ruleTip
                                            objectName: "columnFilterTip"
                                            parent: filterIndicator
                                            visible: filterHover.hovered
                                            delay: 450
                                            width: Math.min(implicitWidth, headerStrip.width)
                                            text: header.filterDescription
                                            contentItem: Label {
                                                text: ruleTip.text
                                                textFormat: Text.PlainText
                                                font: ruleTip.font
                                                color: ruleTip.palette.toolTipText
                                                wrapMode: Text.Wrap
                                            }
                                        }
                                    }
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
                id: filterStrip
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

            PixelListView {
                id: table
                wheelStep: view.rowHeight
                wheelMultiplier: 3
                objectName: "table"
                Layout.fillWidth: true
                Layout.fillHeight: true
                clip: true
                focus: true
                activeFocusOnTab: true
                model: profileTable
                reuseItems: true
                cacheBuffer: 100
                flickableDirection: Flickable.AutoFlickIfNeeded
                contentWidth: Math.max(view.baseWidth + view.scrollbarGutter, width)
                currentIndex: -1
                keyNavigationEnabled: false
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
                    readonly property bool showsHealth: !groupHeader && desktop.healthProfile === profileId
                    readonly property string health: showsHealth ? desktop.marker : ""
                    readonly property bool hasTint: health === "checking" || health === "connected"
                                                    || health === "verification_failed"
                    readonly property bool keyboardFocus: !groupHeader && table.activeFocus
                                                           && view.currentId === profileId
                    readonly property color foreground: highlighted || hasTint
                        ? Colors.selectionText(palette.text, surface, palette.highlightedText)
                        : groupHeader ? palette.windowText : palette.text
                    readonly property color stripe: index % 2 ? palette.alternateBase : palette.base
                    readonly property color surface: hasTint ? Colors.healthSurface(stripe, health, highlighted)
                        : highlighted ? Colors.selectionSurface(stripe, palette.highlight)
                        : groupHeader ? palette.window
                        : hovered ? Colors.blend(stripe, palette.highlight, 0.10) : stripe
                    readonly property string healthDescription: showsHealth ? desktop.healthTip : ""
                    readonly property string missingDescription: missing ? qsTr("Missing from subscription") : ""
                    objectName: "profileRow"
                    width: table.contentWidth
                    height: view.rowHeight
                    highlighted: !groupHeader && !!view.selected[profileId]
                    padding: 0
                    hoverEnabled: true
                    focusPolicy: Qt.NoFocus
                    Accessible.name: groupHeader ? groupName : cells[3] || ""
                    Accessible.description: [healthDescription, missingDescription].filter(Boolean).join("\n")
                    HoverHandler { id: rowHover }
                    property bool pooled: false
                    ListView.onPooled: pooled = true
                    ListView.onReused: pooled = false
                    readonly property string tip: {
                        if (pooled || groupHeader || !rowHover.hovered) return ""
                        let x = rowHover.point.position.x
                        let detail = ""
                        for (let column = 0; column < view.columns.length; ++column) {
                            if (x < view.cellWidth(column)) {
                                switch (column) {
                                case 2: detail = coreReason; break
                                case 3: detail = missingDescription; break
                                case 4:
                                case 5: detail = measurementTip; break
                                case 6: detail = rankEstimate; break
                                }
                                break
                            }
                            x -= view.cellWidth(column)
                        }
                        return [healthDescription, detail].filter(Boolean).join("\n")
                    }
                    // Control the shared tooltip explicitly so its delay starts with the current text.
                    ToolTip.visible: false
                    ToolTip.delay: 450
                    onTipChanged: {
                        if (tip.trim().length) {
                            ToolTip.text = tip
                            ToolTip.show(tip)
                        } else {
                            ToolTip.hide()
                        }
                    }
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
                    PressTapHandler {
                        acceptedButtons: Qt.RightButton
                        onActivated: function() {
                            if (row.groupHeader) view.groupMenu(view.groupTargets(row.groupId))
                            else view.contextProfile(row.profileId, row.groupId)
                        }
                    }
                    GroupPointer {
                        enabled: row.groupHeader
                        group: row.groupId
                    }

                    background: Rectangle {
                        color: row.surface
                        Rectangle {
                            anchors.left: parent.left
                            anchors.leftMargin: 2
                            anchors.verticalCenter: parent.verticalCenter
                            width: 2
                            height: Math.round(parent.height / 2)
                            color: Colors.blend(row.surface, row.foreground, 0.65)
                            visible: row.keyboardFocus
                        }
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
                                    leftPadding: view.cellPadding
                                    rightPadding: view.cellPadding
                                    text: (row.cells[index] || "") + (index === 3 && row.missing
                                         ? " · " + qsTr("Missing") : "")
                                    textFormat: Text.PlainText
                                    color: (row.highlighted && !row.hasTint) || (index !== 4 && index !== 5) ? row.foreground
                                        : Colors.measurement(index === 4 ? row.headersValue : row.rateValue,
                                                             index === 4, row.foreground, row.surface)
                                    elide: Text.ElideRight
                                    verticalAlignment: Text.AlignVCenter
                                    horizontalAlignment: index === 0 || index >= 4 ? Text.AlignRight : Text.AlignLeft
                                }
                            }
                        }
                    }
                }

                Label {
                    objectName: "profileTableEmpty"
                    parent: table
                    anchors.centerIn: table
                    width: Math.min(implicitWidth, Math.max(0, table.width - 2 * view.cellPadding))
                    horizontalAlignment: Text.AlignHCenter
                    wrapMode: Text.Wrap
                    visible: table.count === 0
                    text: view.filterCount > 0 ? qsTr("No servers match the active filters.")
                                               : qsTr("No servers to display.")
                }
            }
            MouseArea {
                id: diagnosticHandle
                objectName: "diagnosticsSplitter"
                visible: traffic.visible
                implicitHeight: view.resizeHandleThickness
                Layout.fillWidth: true
                Layout.preferredHeight: implicitHeight
                hoverEnabled: true
                activeFocusOnTab: true
                cursorShape: Qt.SizeVerCursor
                Accessible.name: qsTr("Resize diagnostics")
                property real pressY
                property real startHeight
                Keys.onUpPressed: view.diagnosticsHeight = Math.round(
                    view.clampDiagnosticsHeight(traffic.height + view.rowHeight))
                Keys.onDownPressed: view.diagnosticsHeight = Math.round(
                    view.clampDiagnosticsHeight(traffic.height - view.rowHeight))
                onPressed: mouse => {
                    pressY = mapToItem(view, mouse.x, mouse.y).y
                    startHeight = traffic.height
                }
                onPositionChanged: mouse => {
                    if (pressed)
                        view.diagnosticsHeight = Math.round(view.clampDiagnosticsHeight(
                            startHeight + pressY - mapToItem(view, mouse.x, mouse.y).y))
                }
                ResizeGrip {
                    anchors.fill: parent
                    engaged: diagnosticHandle.containsMouse || diagnosticHandle.pressed || diagnosticHandle.activeFocus
                }
            }
            ConnectionDrawer {
                id: traffic
                Layout.fillWidth: true
                Layout.preferredHeight: view.clampDiagnosticsHeight(view.diagnosticsHeight
                    || Math.min(290, Math.max(148, view.height * 0.43)))
                activeWindow: view.foreground
                onAuthorizeTun: view.authorizeTun()
            }
        }
    }
}
