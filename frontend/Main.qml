import QtQuick
import QtQuick.Controls
import QtQuick.Dialogs as NativeDialogs
import QtQuick.Layouts

ApplicationWindow {
    id: window
    objectName: "mainWindow"
    visible: false
    property bool starting: true
    property bool showOnStartup: !startInTray
    title: "minip"
    width: 1200
    height: 720
    minimumWidth: 660
    minimumHeight: 420

    readonly property var intent: backend.connection.intent || ({})
    readonly property var pendingIntent: backend.connection.pending_intent || ({})
    readonly property var modes: pendingIntent.modes || intent.modes || ({})
    readonly property var active: backend.connection.active || ({})
    readonly property bool canConnect: backend.ready && !!backend.connection.can_connect
    readonly property bool canDisconnect: !!backend.connection.can_disconnect
    readonly property string enableModeHint: qsTr("Enable Proxy or TUN before connecting.")
    property var modeRequests: ({})
    readonly property var settings: acceptedSettings || backend.state.settings || ({})
    readonly property bool canScan: backend.ready && !!backend.capabilities.speedtest
    property var acceptedSettings: null
    property var pendingSettings: null
    readonly property string selectedProfile: profiles.currentId || intent.selected || ""
    property bool loadedUi: false
    property int uiSaveRequest: 0
    property int settingsRequest: 0
    property int shareRequest: 0
    property string menuProfile: ""
    property var menuProfiles: []
    property string menuGroup: ""
    property var menuSources: []
    property var importPreview: ({})
    property string problem: ""
    property string notice: ""
    property bool removingSource: false
    property int removalRequest: 0
    property bool undoPendingSnapshot: false
    readonly property alias operations: profiles.operations
    readonly property alias speedtest: profiles.speedtest
    readonly property bool foreground: visible && visibility !== Window.Minimized && visibility !== Window.Hidden
    readonly property bool canUseTableShortcut: desktop.focusWindow === window && !(Overlay.overlay && Overlay.overlay.visible) && !archive.visible
        && !advanced?.visible && !routingEditor?.visible && !sourcesLoader.item?.visible
        && (!activeFocusItem || activeFocusItem.cursorPosition === undefined || activeFocusItem.readOnly === true)

    function activate(profile) {
        if (!backend.ready || !profile) return
        if (!canConnect) {
            problem = enableModeHint
            return
        }
        problem = ""
        backend.request("connect", {profile: profile})
    }

    function disconnect() {
        if (backend.ready && canDisconnect)
            backend.request("disconnect")
    }

    function modeChecked(key) {
        return modeRequests[key] ? modeRequests[key].value : !!modes[key]
    }

    function setMode(key, enabled) {
        if (enabled && problem === enableModeHint) problem = ""
        const request = backend.request("set_modes", {[key]: enabled})
        if (request)
            modeRequests = Object.assign({}, modeRequests, {[key]: {id: request, value: enabled}})
    }

    function modeTip(key) {
        if (active.profile && modeChecked(key) !== !!(active.modes || {})[key])
            return modeChecked(key) ? qsTr("Enabling…") : qsTr("Disabling…")
        if (key === "tun" && Qt.platform.os === "windows")
            return qsTr("TUN changes routing for the entire PC. Windows requests administrator approval on first use.")
        return canConnect ? "" : enableModeHint
    }

    component ModeCheckBox: CheckBox {
        id: mode
        required property string modeKey
        enabled: backend.ready && !!window.intent.modes
        checked: window.modeChecked(modeKey)
        onToggled: {
            window.setMode(modeKey, checked)
            checked = Qt.binding(() => window.modeChecked(modeKey))
        }
        Accessible.description: window.modeTip(modeKey)
        ToolTip.visible: hovered && ToolTip.text !== ""
        ToolTip.delay: 450
        ToolTip.text: Accessible.description

        Binding {
            target: Qt.platform.os === "windows" && mode.indicator?.border ? mode.indicator : null
            property: "border.color"
            value: mode.visualFocus || mode.hovered ? mode.palette.highlight : mode.palette.placeholderText
        }
    }

    function applySettings(patch) {
        if (!backend.ready || settingsRequest) return 0
        pendingSettings = Object.assign({}, settings, patch)
        settingsRequest = backend.request("apply_settings", { settings: pendingSettings })
        return settingsRequest
    }

    function saveUi() {
        if (!loadedUi || !backend.ready) return
        const previous = backend.state.ui || {}
        const value = Object.assign({}, previous, {
            grouped: profileTable.grouped,
            sort_column: profileTable.sortColumn,
            sort_direction: profileTable.sortDirection,
            filters: profileTable.activeFilters
        })
        if (profiles.diagnosticsHeight > 0) value.diagnostics_height = profiles.diagnosticsHeight
        if (visibility === Window.Windowed || visibility === Window.Hidden || visibility === Window.Minimized) {
            value.width = width
            value.height = height
        }
        if (uiSaveRequest || value.width !== previous.width || value.height !== previous.height
                || value.grouped !== previous.grouped || value.diagnostics_height !== previous.diagnostics_height
                || value.sort_column !== (previous.sort_column ?? -1)
                || value.sort_direction !== (previous.sort_direction ?? 0)
                || profiles.columns.some((_, column) => value.filters[column] !== previous.filters?.[column])) {
            const request = backend.request("set_ui", {value: value})
            if (request) uiSaveRequest = request
        }
    }

    function closeApplication(restart) {
        rememberLayout.stop()
        saveUi()
        backend.shutdown(restart)
    }

    function currentGroup(id) {
        return (backend.state.groups || []).find(item => item.id === id)
    }

    function currentSource(id) {
        return (backend.state.sources || []).find(item => item.id === id)
    }

    function groupSources(groups) {
        const byGroup = Object.create(null)
        for (const id of groups) byGroup[id] = []
        for (const source of backend.state.sources || [])
            byGroup[source.group]?.push(source.id)
        const ids = []
        for (const id of groups)
            for (const source of byGroup[id]) ids.push(source)
        return ids
    }

    function confirmRemoval(ids, label) {
        const source = currentSource(ids[0])
        if (!backend.ready || removingSource || !source) return
        const group = currentGroup(source.group)
        if (!group) return
        removeDialog.transientParent = sourcesLoader.item?.visible ? sourcesLoader.item : window
        removeDialog.sourceIds = ids
        removeDialog.groupName = group.name
        removeDialog.sourceName = label || source.label || ""
        removeDialog.managed = group.managed_by === source.id
        removeDialog.open()
    }

    function showNotice(message) {
        backend.logNotice(message)
        notice = message
        noticeTimeout.restart()
    }

    function paste(group) {
        if (!backend.ready) return
        clipboardDialog.cancelPreview()
        const text = backend.clipboard()
        if (!text.trim()) return
        if (!group) {
            clipboardDialog.inspect(text)
            return
        }
        const item = currentGroup(group)
        if (!item || item.managed_by) {
            showNotice(qsTr("Select a manual group before pasting profiles or subscription URLs."))
            return
        }
        backend.request("paste", {group: group, text: text})
    }

    function copySubscriptionUrls() {
        shareRequest = backend.request("source_urls", {sources: menuSources})
    }

    function requestScan(withDeadlines, probeOnly) {
        problem = ""
        speedtest.start(menuProfiles, withDeadlines, probeOnly)
    }

    readonly property var advanced: settingsLoader.item
    readonly property var routingEditor: routingLoader.item

    function editSources(group) {
        sourcesLoader.active = true
        sourcesLoader.item.edit(group)
    }

    function editSettings() {
        settingsLoader.active = true
        advanced.edit()
    }

    function editRouting() {
        routingLoader.active = true
        routingEditor.edit()
    }

    onClosing: function(event) {
        event.accepted = false
        if (desktop.trayAvailable) {
            rememberLayout.stop()
            saveUi()
            hide()
        } else {
            closeApplication(false)
        }
    }
    onWidthChanged: if (loadedUi && foreground) rememberLayout.restart()
    onHeightChanged: if (loadedUi && foreground) rememberLayout.restart()
    onForegroundChanged: syncForeground()
    Component.onCompleted: {
        syncForeground()
        // The backend starts before QML is loaded, including possible launch failures.
        if (backend.error) {
            problem = backend.error
            finishStartup()
        } else if (backend.ready && backend.state.profiles) {
            restoreUi()
        }
    }

    function finishStartup() {
        if (!starting) return
        starting = false
        if (showOnStartup && !backend.stopping) show()
    }

    function restoreUi() {
        if (loadedUi || !backend.foreground) return
        const ui = backend.state.ui || {}
        if (ui.width >= minimumWidth && ui.width <= Screen.width)
            width = ui.width
        if (ui.height >= minimumHeight && ui.height <= Screen.height)
            height = ui.height
        profiles.diagnosticsHeight = ui.diagnostics_height > 0 ? ui.diagnostics_height : 0
        profiles.filters = profileTable.activeFilters
        profiles.restoreSelection(intent.selected)
        loadedUi = true
        finishStartup()
    }

    function syncForeground() {
        if (!foreground && rememberLayout?.running) {
            rememberLayout.stop()
            saveUi()
        }
        // The first table must be built before exposing the window.
        backend.setForeground(foreground || (starting && showOnStartup))
        if (foreground && importPreview.token && !confirmation.visible)
            confirmation.open()
    }

    Timer {
        id: rememberLayout
        interval: 450
        onTriggered: window.saveUi()
    }

    Timer {
        id: noticeTimeout
        interval: 4000
        onTriggered: window.notice = ""
    }

    Connections {
        target: profileTable
        function onLayoutRestored() { window.restoreUi() }
        function onGroupedChanged() { if (window.loadedUi && window.foreground) rememberLayout.restart() }
        function onSortChanged() { if (window.loadedUi && window.foreground) rememberLayout.restart() }
        function onFiltersChanged() { if (window.loadedUi && window.foreground) rememberLayout.restart() }
    }

    Connections {
        target: desktop
        function onShowWindow() {
            if (window.starting) {
                window.showOnStartup = true
                window.syncForeground()
                return
            }
            if (window.visibility === Window.Minimized) window.showNormal()
            else window.show()
            window.raise()
            window.requestActivate()
        }
        function onCloseApplication(restart) { window.closeApplication(restart) }
    }

    Connections {
        target: backend
        function onStateChanged() {
            window.acceptedSettings = null
            if (window.undoPendingSnapshot || (window.removingSource && !window.removalRequest)) {
                window.undoPendingSnapshot = false
                if (!window.removalRequest) window.removingSource = false
                profiles.discardRemovedProfiles()
            }
        }
        function onReadyChanged() { if (!backend.ready) speedtest.lost() }
        function onUnavailable(message) {
            window.problem = message
            window.uiSaveRequest = 0
            window.settingsRequest = 0
            window.pendingSettings = null
            window.modeRequests = ({})
            window.shareRequest = 0
            window.undoPendingSnapshot = false
            window.removalRequest = 0
            window.removingSource = false
            clipboardDialog.unavailable(message)
            routingEditor?.unavailable()
            operations.lost()
            window.finishStartup()
        }
        function onReply(id, command, ok, data, failure) {
            if (id === window.uiSaveRequest) window.uiSaveRequest = 0
            if (id === window.removalRequest) {
                window.removalRequest = 0
                if (!ok) window.removingSource = false
            }
            if (command === "undo" && ok) {
                if (data.undone) window.undoPendingSnapshot = true
                else window.showNotice(qsTr("Nothing to undo"))
                return
            }
            if (command === "set_modes") {
                for (const key of ["proxy", "tun"]) {
                    if (window.modeRequests[key]?.id === id) {
                        const next = Object.assign({}, window.modeRequests)
                        delete next[key]
                        window.modeRequests = next
                    }
                }
            }
            if (id === window.settingsRequest) {
                if (ok && !data?.operation) window.acceptedSettings = window.pendingSettings
                window.pendingSettings = null
                window.settingsRequest = 0
            }
            if (command === "session_traffic" || command === "subscribe_core_logs") return
            if (clipboardDialog.handleReply(id, command, ok, data, failure)) return
            operations.cancelReply(id, ok)
            speedtest.reply(id, ok, data)
            if (command === "profile_url" && ok) {
                backend.copy(data.url)
                window.showNotice(qsTr("Profile URL copied"))
                return
            }
            if (id === window.shareRequest) {
                window.shareRequest = 0
                if (ok) {
                    const entries = command === "source_urls"
                                  ? data.subscription_urls
                                  : data.profile_links || (data.manual_profiles || []).filter(item => typeof item === "string")
                    if (entries && entries.length) {
                        backend.copy(entries.join("\n"))
                        window.showNotice(command === "source_urls"
                            ? qsTr("Subscription URLs copied") : qsTr("Profile links copied"))
                    } else {
                        window.problem = command === "source_urls"
                            ? qsTr("This group has no subscription URLs.")
                            : qsTr("The backend did not supply shareable profile links for this group.")
                    }
                }
            }
            if (routingEditor?.acceptsReply(id)) {
                routingEditor.handleReply(id, ok, data, failure)
                if (ok && (command === "refresh_rulesets" || command === "remove_routing"))
                    operations.acknowledged(command, data)
                return
            }
            if (advanced?.acceptsReply(id)) {
                advanced.handleReply(id, ok, data, failure)
                return
            }
            if (!ok) {
                window.problem = desktop.explain(failure) || qsTr("The backend rejected the request.")
                if (command === "snapshot") window.finishStartup()
                if (!window.foreground && command === "apply_routing")
                    desktop.notify(qsTr("Routing policy could not be applied"), window.problem)
                return
            }
            if (command === "import")
                window.loadedUi = false
            if (command === "select" || command === "set_ui" || command === "snapshot") return
            if (command !== "speedtest") operations.acknowledged(command, data)
        }
        function onEventReceived(name, event) {
            if (name === "operation") {
                routingEditor?.observe(event)
                if (!speedtest.observe(event)) operations.observe(event)
            } else if (name === "scan_metrics") speedtest.update(event)
            else if (name === "diagnostic") window.problem = desktop.explain(event.failure || {})
            else if (name === "notification" && event.kind === "missing_profile_verification_failed") {
                const message = event.replacement
                    ? qsTr("%1 is missing from its subscription and failed verification. Switching to %2.")
                        .arg(event.name).arg(event.replacement.name)
                    : qsTr("%1 is missing from its subscription and failed verification.").arg(event.name)
                desktop.notify(qsTr("Subscription profile disappeared"), message)
            }
        }
    }

    Shortcut {
        sequence: "Ctrl+,"
        enabled: Qt.platform.os === "osx" && window.canUseTableShortcut && backend.ready && window.loadedUi
        onActivated: window.editSettings()
    }

    Shortcut {
        id: filterShortcut
        sequence: "Ctrl+F"
        autoRepeat: false
        enabled: window.canUseTableShortcut
        onActivated: profiles.showFilters()
    }

    Shortcut {
        sequences: [StandardKey.Paste]
        autoRepeat: false
        enabled: window.canUseTableShortcut && backend.ready && profiles.sidebarIds.length <= 1
        onActivated: window.paste(profiles.sidebarGroup)
    }

    Shortcut {
        sequence: "Esc"
        autoRepeat: false
        enabled: window.canUseTableShortcut && (profiles.filtersVisible || profiles.sidebarIds.length > 0)
        onActivated: profiles.escapeTable()
    }

    Shortcut {
        sequence: "Ctrl+S"
        context: Qt.WindowShortcut
        autoRepeat: false
        enabled: window.canUseTableShortcut && window.activeFocusItem?.cursorPosition === undefined
            && backend.ready && window.canDisconnect
        onActivated: window.disconnect()
    }

    component ToolbarAction: ToolButton {
        id: action
        required property string label
        required property string iconName
        property string counter: ""
        property int compactAt: 1
        property bool showLabel: true
        readonly property bool compact: toolbar.compactLevel >= compactAt
        readonly property int fullDisplay: showLabel ? AbstractButton.TextBesideIcon : AbstractButton.IconOnly
        readonly property int compactDisplay: counter ? AbstractButton.TextBesideIcon : AbstractButton.IconOnly

        function widthFor(level) {
            return level >= compactAt ? compactSize.implicitWidth : fullSize.implicitWidth
        }

        text: compact && counter ? counter : label
        icon.name: iconName
        icon.source: Qt.platform.os === "windows" ? "image://status/" + iconName : ""
        icon.color: Qt.platform.os === "windows" ? palette.buttonText : "transparent"
        display: compact ? compactDisplay : fullDisplay
        Accessible.name: label
        ToolTip.visible: hovered && compact
        ToolTip.text: label

        ToolButton {
            id: fullSize
            visible: false
            text: action.label
            display: action.fullDisplay
            font: action.font
            icon.name: action.icon.name
            icon.source: action.icon.source
        }
        ToolButton {
            id: compactSize
            visible: false
            text: action.counter || action.label
            display: action.compactDisplay
            font: action.font
            icon.name: action.icon.name
            icon.source: action.icon.source
        }
    }

    header: ToolBar {
        id: toolbar
        objectName: "mainToolbar"
        readonly property int compactLevel: {
            const items = toolbarRow.children.filter(item => item.visible)
            const margins = leftPadding + rightPadding + Math.max(0, items.length - 1) * toolbarRow.spacing
            for (let level = 0; level < 4; ++level) {
                const total = items.reduce((space, item) => space
                    + (item.widthFor ? item.widthFor(level) : item.implicitWidth), margins)
                if (total <= width) return level
            }
            return 4
        }

        contentItem: RowLayout {
            id: toolbarRow
            ToolbarAction {
                label: qsTr("Add")
                compactAt: 3
                iconName: "list-add"
                enabled: backend.ready
                onClicked: addMenu.open()
                Menu {
                    id: addMenu
                    y: parent.height
                    MenuItem { text: qsTr("Add Subscription…"); onTriggered: subscriptionDialog.edit("") }
                    MenuItem { text: qsTr("Import from Clipboard…"); onTriggered: window.paste("") }
                    MenuItem { text: qsTr("Create Manual Group…"); onTriggered: groupDialog.edit() }
                }
            }
            ToolbarAction {
                label: profileTable.grouped ? qsTr("Group View") : qsTr("List View")
                compactAt: 3
                iconName: profileTable.grouped ? "view-list-tree" : "view-list-details"
                onClicked: profileTable.grouped = !profileTable.grouped
            }
            ToolSeparator {}
            ModeCheckBox {
                objectName: "proxyMode"
                modeKey: "proxy"
                text: qsTr("Proxy")
            }
            ModeCheckBox {
                objectName: "tunMode"
                modeKey: "tun"
                text: qsTr("TUN")
            }
            ToolbarAction {
                objectName: "connectionButton"
                label: window.canDisconnect ? qsTr("Disconnect") : qsTr("Connect")
                compactAt: 4
                iconName: window.canDisconnect ? "network-disconnect" : "network-connect"
                enabled: backend.ready && (window.canDisconnect || (window.canConnect && !!window.selectedProfile))
                onClicked: {
                    if (window.canDisconnect)
                        window.disconnect()
                    else
                        window.activate(window.selectedProfile)
                }
            }
            ToolSeparator {}
            ToolbarAction {
                objectName: "diagnosticsButton"
                readonly property int running: window.operations.activeOperations.length + (speedtest.engaged ? 1 : 0)
                readonly property bool attention: window.problem !== "" || !!backend.connection.failure
                    || window.active.health?.state === "verification_failed"
                label: qsTr("Diagnostics")
                readonly property string runningStatus: running === 1 ? qsTr("1 operation running")
                    : running > 1 ? qsTr("%1 operations running").arg(running) : ""
                compactAt: 2
                iconName: attention ? "dialog-warning" : "network-workgroup"
                checkable: true
                checked: profiles.trafficOpen
                Accessible.description: attention ? qsTr("Connection or operation details need attention") : runningStatus
                onClicked: {
                    if (speedtest.engaged) {
                        speedtest.focusPage()
                        checked = Qt.binding(() => profiles.trafficOpen)
                        return
                    }
                    if (!profiles.trafficOpen && (running || attention))
                        profiles.trafficTab = 0
                    profiles.trafficOpen = !profiles.trafficOpen
                    checked = Qt.binding(() => profiles.trafficOpen)
                }
                ToolTip.visible: hovered
                ToolTip.text: [label, runningStatus, desktop.healthTip, desktop.explain(backend.connection.failure || {}),
                               window.problem, window.notice,
                               backend.connection.cleanup ? qsTr("Releasing previous sessions (%1)")
                                   .arg(backend.connection.cleanup) : ""]
                              .filter((text, index, list) => text && list.indexOf(text) === index).join("\n")
            }
            ToolbarAction {
                objectName: "verifyButton"
                label: qsTr("Verify now")
                compactAt: 2
                iconName: "view-refresh"
                enabled: backend.ready && !!window.active.profile && !window.active.checking
                onClicked: backend.request("verify")
            }
            Item { Layout.fillWidth: true }
            ToolbarAction {
                label: profiles.filterCount ? qsTr("Filters (%1)").arg(profiles.filterCount) : qsTr("Filters")
                counter: profiles.filterCount ? String(profiles.filterCount) : ""
                compactAt: 2
                showLabel: profiles.filterCount > 0
                iconName: "view-filter"
                checkable: true
                checked: profiles.filtersVisible
                onClicked: {
                    if (profiles.filtersVisible) profiles.hideFilters()
                    else profiles.showFilters()
                    checked = Qt.binding(() => profiles.filtersVisible)
                }
                ToolTip.visible: hovered
                ToolTip.text: profiles.filtersVisible
                    ? qsTr("Hide filters (Esc). Applied filters stay active.")
                    : qsTr("Show column filters (%1)").arg(filterShortcut.nativeText)
            }
            ToolButton {
                visible: profiles.filtersVisible && profiles.filterCount > 0
                text: qsTr("Clear Filters")
                icon.name: "edit-clear"
                icon.source: Qt.platform.os === "windows" ? "image://status/edit-clear" : ""
                icon.color: Qt.platform.os === "windows" ? palette.buttonText : "transparent"
                display: AbstractButton.IconOnly
                onClicked: profiles.clearFilters()
                ToolTip.visible: hovered
                ToolTip.text: text
            }
            ToolbarAction {
                label: qsTr("Routing")
                iconName: "network-vpn"
                enabled: backend.ready
                onClicked: routingMenu.open()
                Menu {
                    id: routingMenu
                    y: parent.height
                    Instantiator {
                        model: desktop.policies
                        delegate: MenuItem {
                            required property var modelData
                            text: modelData.name
                            checkable: true
                            checked: modelData.id === desktop.appliedPolicy
                            onTriggered: {
                                // Keep the mark on the applied policy while this request runs.
                                checked = Qt.binding(() => modelData.id === desktop.appliedPolicy)
                                backend.request("apply_routing", {route: modelData.id})
                            }
                        }
                        onObjectAdded: (index, item) => routingMenu.insertItem(index, item)
                        onObjectRemoved: (index, item) => routingMenu.removeItem(item)
                    }
                    MenuSeparator {}
                    MenuItem { text: qsTr("Edit Routing Profiles…"); onTriggered: window.editRouting() }
                }
            }
            ToolbarAction {
                label: qsTr("Quick Settings")
                iconName: "settings-configure"
                enabled: backend.ready
                onClicked: quickMenu.open()
                Menu {
                    id: quickMenu
                    y: parent.height
                    MenuItem {
                        text: qsTr("Autostart")
                        checkable: true
                        checked: !!window.settings.autostart
                        enabled: window.settingsRequest === 0
                        onTriggered: {
                            window.applySettings({autostart: checked})
                            checked = Qt.binding(() => !!window.settings.autostart)
                        }
                    }
                    MenuSeparator {}
                    MenuItem { text: qsTr("Advanced Settings…"); onTriggered: window.editSettings() }
                }
            }
            ToolButton {
                text: qsTr("Application")
                icon.name: "application-menu"
                icon.source: Qt.platform.os === "windows" ? "image://status/application-menu" : ""
                icon.color: Qt.platform.os === "windows" ? palette.buttonText : "transparent"
                display: AbstractButton.IconOnly
                onClicked: applicationMenu.open()
                ToolTip.visible: hovered
                ToolTip.text: text
                Menu {
                    id: applicationMenu
                    y: parent.height
                    MenuItem {
                        text: qsTr("Restart Application")
                        enabled: !backend.stopping
                        onTriggered: window.closeApplication(true)
                    }
                    MenuItem {
                        text: qsTr("Exit")
                        enabled: !backend.stopping
                        onTriggered: window.closeApplication(false)
                    }
                }
            }
        }
    }

    ProfileView {
        id: profiles
        objectName: "profiles"
        foreground: window.foreground
        onDiagnosticsHeightChanged: if (window.loadedUi && window.foreground) rememberLayout.restart()
        onAuthorizeTun: backend.request("authorize_tun")
        anchors.fill: parent
        onActivation: profile => window.activate(profile)
        onFocusedProfileChanged: function(profile) {
            if (backend.ready && !window.intent.requested)
                backend.request("select", {profile: profile})
        }
        onRowMenu: function(profile, ids) {
            window.menuProfile = profile
            window.menuProfiles = ids
            rowMenu.popup()
        }
        onGroupMenu: function(ids) {
            window.menuGroup = ids.length === 1 ? ids[0] : ""
            window.menuSources = window.groupSources(ids)
            if (ids.length > 1) multiGroupMenu.popup()
            else groupMenu.popup()
        }
        onRemoveGroupSubscriptions: function(ids) {
            if (window.canUseTableShortcut && (ids.length > 1 || window.currentGroup(ids[0])?.managed_by))
                window.confirmRemoval(window.groupSources(ids), "")
        }
    }

    function reportOperationProblem(text) {
        window.problem = text
        if (!window.foreground) desktop.notify(qsTr("minip"), text)
    }

    Connections {
        target: window.speedtest
        function onProblem(text) { window.reportOperationProblem(text) }
    }

    Connections {
        target: window.operations
        function onProblem(text) { window.reportOperationProblem(text) }
        function onPreviewReady(data) {
            window.importPreview = data
            if (window.foreground) confirmation.open()
        }
    }

    Menu {
        id: rowMenu
        objectName: "rowMenu"
        property bool hasProfileUrl: false
        onAboutToShow: hasProfileUrl = profileTable.profile(window.menuProfile).has_profile_url === true
        MenuItem {
            text: backend.ready && !window.canConnect ? qsTr("Connect (enable Proxy or TUN)") : qsTr("Connect")
            enabled: window.canConnect && !!window.menuProfile
            onTriggered: window.activate(window.menuProfile)
        }
        MenuItem {
            text: qsTr("Connection Test")
            enabled: window.canScan
            onTriggered: window.requestScan(false, true)
        }
        MenuItem {
            text: qsTr("Deadline Connection Test")
            enabled: window.canScan
            onTriggered: window.requestScan(true, true)
        }
        MenuItem {
            text: qsTr("Speedtest")
            enabled: window.canScan
            onTriggered: window.requestScan(false)
        }
        MenuItem {
            text: qsTr("Deadline Speedtest")
            enabled: window.canScan
            ToolTip.visible: highlighted
            ToolTip.text: qsTr("Skip candidates that exceed the scan’s shortened deadlines.")
            onTriggered: window.requestScan(true)
        }
        MenuSeparator { }
        MenuItem {
            objectName: "copyProfileUrl"
            text: qsTr("Copy profile URL")
            enabled: backend.ready && rowMenu.hasProfileUrl
            onTriggered: backend.request("profile_url", {profile: window.menuProfile})
        }
        MenuItem {
            objectName: "clearStats"
            text: qsTr("Clear Stats")
            enabled: backend.ready && window.menuProfiles.length > 0
            onTriggered: backend.request("clear_stats", {profiles: window.menuProfiles})
        }
    }

    Menu {
        id: multiGroupMenu
        readonly property bool available: backend.ready && window.menuSources.length > 0
        MenuItem {
            text: qsTr("Refresh")
            enabled: multiGroupMenu.available
            onTriggered: {
                for (const id of window.menuSources)
                    backend.request("refresh", {source: id})
            }
        }
        MenuItem {
            text: qsTr("Copy URLs")
            enabled: multiGroupMenu.available && !window.shareRequest
            onTriggered: window.copySubscriptionUrls()
        }
        MenuItem {
            text: qsTr("Remove")
            icon.name: "edit-delete"
            enabled: multiGroupMenu.available && !window.removingSource
            onTriggered: window.confirmRemoval(window.menuSources, "")
        }
    }

    Menu {
        id: groupMenu
        readonly property var group: window.currentGroup(window.menuGroup)
        MenuItem {
            text: qsTr("Refresh")
            visible: window.menuSources.length === 1
            enabled: backend.ready && visible
            onTriggered: backend.request("refresh", {source: window.menuSources[0]})
        }
        MenuItem {
            text: qsTr("Sources…")
            visible: window.menuSources.length > 0
            enabled: backend.ready && visible
            onTriggered: window.editSources(window.menuGroup)
        }
        MenuItem {
            text: window.menuSources.length === 1 ? qsTr("Copy URL") : qsTr("Copy URLs")
            visible: window.menuSources.length > 0
            enabled: backend.ready && visible && !window.shareRequest
            onTriggered: window.copySubscriptionUrls()
        }
        MenuItem {
            text: qsTr("Copy Profile Links")
            visible: groupMenu.group && !groupMenu.group.managed_by ? true : false
            enabled: backend.ready && visible && !window.shareRequest
            onTriggered: window.shareRequest = backend.request("share", {group: window.menuGroup})
        }
        MenuItem {
            text: qsTr("Add URL…")
            visible: groupMenu.group && !groupMenu.group.managed_by ? true : false
            enabled: backend.ready && visible
            onTriggered: subscriptionDialog.edit(window.menuGroup)
        }
        MenuItem {
            text: qsTr("Paste from Clipboard")
            visible: groupMenu.group && !groupMenu.group.managed_by ? true : false
            enabled: backend.ready && visible
            onTriggered: window.paste(window.menuGroup)
        }
        MenuItem {
            text: qsTr("Create Manual Group…")
            enabled: backend.ready
            onTriggered: groupDialog.edit()
        }
        MenuItem {
            text: qsTr("Remove…")
            icon.name: "edit-delete"
            visible: !!groupMenu.group?.managed_by
            enabled: backend.ready && !window.removingSource
            onTriggered: window.confirmRemoval(window.menuSources, "")
        }
    }

    ConfirmDialog {
        id: groupDialog
        transientParent: window
        width: 390
        title: qsTr("Create Manual Group")
        confirmOnEnter: backend.ready && groupName.text.trim() !== ""
        function edit() {
            clipboardDialog.cancelPreview()
            groupName.clear()
            open()
            groupName.forceActiveFocus()
        }
        TextField {
            id: groupName
            Layout.fillWidth: true
            placeholderText: qsTr("Group name")
        }
        onAccepted: {
            if (groupName.text.trim() && backend.request("create_group", {name: groupName.text.trim()}))
                profiles.focusSidebar()
        }
    }

    ConfirmDialog {
        id: subscriptionDialog
        transientParent: window
        property string group: ""
        width: 560
        title: qsTr("Add Subscription")
        confirmOnEnter: backend.ready && url.text.trim() !== ""
        function edit(id, initial) {
            clipboardDialog.cancelPreview()
            group = id
            url.text = initial || ""
            open()
            url.forceActiveFocus()
        }
        TextField {
            id: url
            Layout.fillWidth: true
            placeholderText: qsTr("Subscription URL")
            inputMethodHints: Qt.ImhUrlCharactersOnly
        }
        onAccepted: {
            if (url.text.trim()) {
                const payload = {url: url.text.trim()}
                if (group) payload.group = group
                if (backend.request("add_subscription", payload)) profiles.focusSidebar()
            }
        }
        onClosed: url.clear()
    }

    ConfirmDialog {
        id: clipboardDialog
        transientParent: window
        objectName: "clipboardImport"
        width: 460
        title: qsTr("Import from Clipboard")
        canClose: !request
        primaryButton: clipboardImportButton
        property int request: 0
        property string importedText: ""
        property int preview: 0
        property int subscriptions: 0
        property string detail: ""

        function cancelPreview() {
            if (!preview) return
            preview = 0
            importedText = ""
        }

        function inspect(text) {
            preview = backend.request("inspect_paste", {text: text})
            importedText = preview ? text : ""
        }

        function edit(text, count) {
            cancelPreview()
            importedText = text
            subscriptions = count
            detail = ""
            importGroupName.text = qsTr("Imported profiles")
            open()
            if (!count) importGroupName.forceActiveFocus()
        }

        function submit() {
            if (request) return
            const payload = {text: importedText}
            if (!subscriptions) payload.name = importGroupName.text.trim()
            request = backend.request("import_text", payload)
        }

        function handleReply(id, command, ok, data, failure) {
            if (command === "inspect_paste") {
                if (preview !== id) return true
                preview = 0
                const text = importedText
                importedText = ""
                if (!ok) window.problem = desktop.explain(failure)
                else if (data.subscriptions === 1) subscriptionDialog.edit("", text.trim())
                else edit(text, data.subscriptions)
                return true
            }
            if (!request || request !== id) return false
            request = 0
            if (ok) {
                operations.acknowledged(command, data)
                close()
                profiles.focusSidebar()
            } else {
                detail = desktop.explain(failure) || qsTr("Import failed")
            }
            return true
        }

        function unavailable(message) {
            preview = 0
            if (!visible) importedText = ""
            request = 0
            detail = message
        }

        onClosed: importedText = ""

        Label {
            Layout.fillWidth: true
            wrapMode: Text.Wrap
            text: clipboardDialog.subscriptions
                ? qsTr("Add %1 subscriptions as separate groups?").arg(clipboardDialog.subscriptions)
                : qsTr("Import the clipboard into a new manual group.")
        }
        TextField {
            id: importGroupName
            Layout.fillWidth: true
            visible: !clipboardDialog.subscriptions
            enabled: !clipboardDialog.request
            placeholderText: qsTr("Group name")
        }
        Label {
            Layout.fillWidth: true
            visible: text.length > 0
            text: clipboardDialog.detail
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
        }

        footer: DialogButtonBox {
            Button {
                id: clipboardImportButton
                text: qsTr("Import")
                enabled: backend.ready && !clipboardDialog.request
                         && (clipboardDialog.subscriptions > 0 || importGroupName.text.trim() !== "")
                DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
                onClicked: clipboardDialog.submit()
            }
            Button {
                text: qsTr("Cancel")
                enabled: !clipboardDialog.request
                DialogButtonBox.buttonRole: DialogButtonBox.RejectRole
            }
            onRejected: clipboardDialog.close()
        }
    }

    Loader {
        id: sourcesLoader
        active: false
        sourceComponent: SubscriptionSources {
            objectName: "subscriptionSources"
            transientParent: window
            managed: !!window.currentGroup(group)?.managed_by
            removingSource: window.removingSource
            onRemoveRequested: (id, label) => window.confirmRemoval([id], label)
            onClosing: if (removeDialog.visible) removeDialog.close()
        }
    }

    ConfirmDialog {
        id: removeDialog
        transientParent: window
        objectName: "removeSubscription"
        title: multiple ? qsTr("Remove Subscriptions?") : qsTr("Remove Subscription?")
        width: 510
        primaryButton: removeButton
        property var sourceIds: []
        readonly property bool multiple: sourceIds.length > 1
        readonly property string sourceId: sourceIds[0] || ""
        property string groupName: ""
        property string sourceName: ""
        property bool managed: false
        onClosed: sourceIds = []

        function submit() {
            if (!backend.ready || window.removingSource || !window.currentSource(sourceId)) return
            window.removalRequest = multiple
                ? backend.request("remove_sources", {sources: sourceIds})
                : backend.request("remove_source", {source: sourceId})
            if (window.removalRequest) {
                window.removingSource = true
                close()
                if (!sourcesLoader.item?.visible) profiles.focusSidebar()
            }
        }

        Label {
            Layout.fillWidth: true
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
            text: (removeDialog.multiple
                ? qsTr("Remove %1 subscriptions and their profiles? Manual groups and manually added profiles will be kept.")
                    .arg(removeDialog.sourceIds.length)
                : removeDialog.managed
                    ? qsTr("Remove “%1” and its profiles?").arg(removeDialog.groupName)
                    : qsTr("Remove “%1” and its profiles from “%2”? The manual group will be kept.")
                        .arg(removeDialog.sourceName).arg(removeDialog.groupName))
                + "\n\n" + qsTr("If an affected profile is active, it will disconnect.")
        }
        footer: DialogButtonBox {
            standardButtons: Dialog.Cancel
            onRejected: removeDialog.close()
            Button {
                id: removeButton
                text: qsTr("Remove")
                icon.name: "edit-delete"
                DialogButtonBox.buttonRole: DialogButtonBox.DestructiveRole
                enabled: backend.ready && !window.removingSource && !!window.currentSource(removeDialog.sourceId)
                onClicked: removeDialog.submit()
            }
        }
    }

    NativeDialogs.FileDialog {
        id: archive
        title: fileMode === NativeDialogs.FileDialog.SaveFile
             ? qsTr("Export Application State · Archive Contains Credentials")
             : qsTr("Preview Application State Archive")
        onAccepted: {
            const path = backend.localPath(selectedFile)
            if (path)
                backend.request(fileMode === NativeDialogs.FileDialog.SaveFile ? "export" : "preview_import", {path: path})
            else
                window.problem = qsTr("Choose an archive on the local filesystem.")
        }
    }

    ConfirmDialog {
        id: confirmation
        transientParent: window
        objectName: "confirmation"
        width: 510
        title: qsTr("Replace Application State?")
        primaryStandardButton: DialogButtonBox.Yes
        confirmOnEnter: backend.ready && !!window.importPreview.token
        Label {
            Layout.fillWidth: true
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
            text: qsTr("Archive schema %1, revision %2. It contains %3 groups, %4 subscriptions and %5 profiles. Import replaces all local application state, including connection intent.")
                  .arg(window.importPreview.schema).arg(window.importPreview.revision)
                  .arg(window.importPreview.groups).arg(window.importPreview.sources)
                  .arg(window.importPreview.profiles)
        }
        onAccepted: backend.request("import", {token: window.importPreview.token})
        onClosed: window.importPreview = ({})
    }

    Loader {
        id: routingLoader
        active: false
        sourceComponent: RoutingEditor {
            objectName: "routingEditor"
            transientParent: window
        }
    }

    Loader {
        id: settingsLoader
        active: false
        sourceComponent: AdvancedSettings {
            objectName: "advanced"
            transientParent: window
            currentSettings: window.settings
            onApply: update => { advanced.requestId = window.applySettings(update) }
            onOpenArchive: function(save) {
                advanced.close()
                archive.fileMode = save ? NativeDialogs.FileDialog.SaveFile : NativeDialogs.FileDialog.OpenFile
                archive.open()
            }
        }
    }
}
