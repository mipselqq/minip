import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

ConfirmDialog {
    id: editor
    title: qsTr("Routing Profiles")
    primaryButton: builtin ? applyButton : saveButton
    confirmOnEnter: !draft.activeFocus || draft.readOnly
    property string routeId: ""
    property int requestId: 0
    property int inspectRequest: 0
    property int refreshRequest: 0
    property int refreshOperation: 0
    property bool deleting: false
    property int deleteOperation: 0
    property string inspectedText: ""
    property var rulesets: []
    property int hoveredLine: 0
    property int previewLine: 0
    property point previewAnchor
    readonly property var draftLines: draft.text.split("\n")
    readonly property var draftLinks: {
        const links = []
        let start = 0
        for (let index = 0; index < draftLines.length; ++index) {
            const text = draftLines[index]
            const end = start + text.length
            if (/^\s*srs:/.test(text)) links.push({line: index + 1, start: start, end: end})
            start = end + 1
        }
        return links
    }
    readonly property bool hasRulesets: draftLinks.length !== 0
    readonly property var previewEntry: rulesets.find(entry => entry.line === previewLine) || null
    property bool applyAfterSave: false
    property string feedback: ""
    property bool builtin: routeId === "direct_all" || routeId === "proxy_all"
    readonly property bool busy: requestId !== 0 || deleteOperation !== 0
    readonly property string saveRouteId: routeId === desktop.appliedPolicy ? "" : routeId
    readonly property string profileName: routeName.text.trim()
    readonly property bool duplicateName: profileName !== "" && choices.some(item =>
        item.id && item.id !== saveRouteId && item.name.trim().toLowerCase() === profileName.toLowerCase())
    readonly property bool canSave: backend.ready && !busy && (builtin || (profileName !== "" && !duplicateName))
    readonly property string guide: "Apply the requested edits to the current configuration below. Preserve unrelated rules and their order. Return the complete updated profile as plain text.\n"
           + "Start with \"default direct\" (host network) or \"default proxy\" (selected VPN server).\n"
           + "For exceptions, use [proxy] or [direct], then one rule per line.\n"
           + "Use keyword:TEXT for a case-insensitive hostname substring, domain:NAME for an exact match, suffix:NAME for a domain and its subdomains, or suffix:.NAME for subdomains only. Use regex:PATTERN for a Go regular expression.\n"
           + "ip: matches a destination IPv4 or IPv6 address or CIDR range without triggering DNS resolution.\n"
           + "srs:URL inserts portable destination rules from a binary sing-box ruleset at that line. Use its HTTP(S) URL.\n"
           + "Sections may repeat. The first matching rule wins. Unmatched destinations use the default.\n"
           + "Blank lines are allowed. A default alone is a complete profile.\n\n"
           + "Example:\ndefault direct\n[proxy]\nkeyword:youtube.com\nkeyword:googlevideo.com\nip:192.0.2.0/24\n"
    readonly property var choices: [{id: "", name: qsTr("New profile")}].concat(desktop.policies)

    function edit() {
        let index = choices.findIndex(item => item.id === desktop.appliedPolicy)
        choose(index < 0 ? 0 : index)
        open()
    }

    function choose(index) {
        const profile = choices[index]
        if (!profile) return
        closePreview()
        routeId = profile.id
        routeName.text = routeId ? profile.name : ""
        draft.text = profile.text !== undefined ? profile.text
                   : routeId === "direct_all" ? "default direct"
                   : routeId === "proxy_all" ? "default proxy" : "default direct\n"
        feedback = ""
        rulesets = []
    }

    function save(apply) {
        if (!canSave) return
        feedback = ""
        if (builtin) {
            backend.request("apply_routing", {route: routeId})
            close()
            return
        }
        applyAfterSave = apply
        requestId = backend.request("save_routing", {
            route: saveRouteId || null,
            name: profileName,
            text: draft.text
        })
    }

    function remove() {
        if (!backend.ready || busy || builtin || !routeId) return
        feedback = ""
        requestId = backend.request("remove_routing", {route: routeId})
        deleting = requestId !== 0
    }

    function removed() {
        choose(0)
        feedback = qsTr("Routing profile deleted")
    }

    function closePreview() {
        hoverDelay.stop()
        leaveDelay.stop()
        hoveredLine = 0
        preview.close()
    }

    function hoverRuleset(point) {
        if (!hasRulesets || previewHover.hovered) return
        const offset = draft.positionAt(point.x, point.y)
        const caret = draft.positionToRectangle(offset)
        const overText = point.y >= caret.y && point.y <= caret.y + caret.height
                         && Math.abs(point.x - caret.x) <= caret.height
        const link = overText ? draftLinks.find(entry => offset >= entry.start && offset <= entry.end) : null
        const target = link?.line || 0
        if (!target) {
            leaveRuleset()
            return
        }
        leaveDelay.stop()
        if (target === hoveredLine) return
        hoveredLine = target
        previewAnchor = draft.mapToItem(preview.parent, point.x, caret.y + caret.height)
        hoverDelay.restart()
    }

    function leaveRuleset() {
        hoveredLine = 0
        hoverDelay.stop()
        if (preview.visible && !previewHover.hovered && !leaveDelay.running) leaveDelay.start()
    }

    function inspect() {
        if (!visible || !preview.visible || !backend.ready || !hasRulesets) return
        inspectedText = draft.text
        inspectRequest = backend.request("inspect_rulesets", {route: routeId || null, text: inspectedText})
    }

    function refresh() {
        feedback = ""
        refreshRequest = backend.request("refresh_rulesets", {text: draft.text})
    }

    function embed(entry) {
        if (!entry || draft.readOnly || inspectedText !== draft.text || entry.rules === null) return
        const lines = draftLines
        const index = entry.line - 1
        const start = lines.slice(0, index).reduce((offset, text) => offset + text.length + 1, 0)
        const indentation = lines[index].match(/^\s*/)[0]
        draft.remove(start, start + lines[index].length)
        if (entry.rules.length)
            draft.insert(start, entry.rules.split("\n").map(line => indentation + line).join("\n"))
    }

    function acceptsReply(id) {
        return id !== 0 && (id === requestId || id === inspectRequest || id === refreshRequest)
    }

    function unavailable() {
        requestId = 0
        deleting = false
        deleteOperation = 0
        refreshRequest = 0
        refreshOperation = 0
        inspectRequest = 0
    }

    function observe(event) {
        if (deleteOperation && event.operation === deleteOperation) {
            if (!["completed", "failed", "cancelled"].includes(event.phase)) return
            deleteOperation = 0
            if (event.phase === "completed") removed()
            else feedback = event.phase === "cancelled" ? qsTr("Deletion cancelled")
                : desktop.explain(event.failure || {})
            return
        }
        if (event.operation !== refreshOperation) return
        if (!["completed", "failed", "cancelled"].includes(event.phase)) return
        refreshOperation = 0
        if (event.phase === "completed") {
            feedback = qsTr("Rulesets refreshed")
            inspectedText = ""
            inspect()
        } else {
            feedback = event.phase === "cancelled" ? qsTr("Ruleset refresh cancelled")
                : desktop.explain(event.failure || {})
        }
    }

    // Main routes this before the editor clears its request ID.
    function handleReply(id, ok, data, failure) {
        if (!acceptsReply(id)) return
        if (id === inspectRequest) {
            inspectRequest = 0
            if (inspectedText !== draft.text) return
            rulesets = ok ? data.rulesets : []
            if (!ok) feedback = desktop.explain(failure)
            return
        }
        if (id === refreshRequest) {
            refreshRequest = 0
            if (ok) refreshOperation = data.operation
            else feedback = desktop.explain(failure)
            return
        }
        requestId = 0
        if (deleting) {
            deleting = false
            if (!ok) feedback = desktop.explain(failure) || qsTr("The routing profile could not be deleted.")
            else if (data?.operation) {
                deleteOperation = data.operation
                feedback = qsTr("Switching to Proxy All…")
            } else removed()
            return
        }
        if (!ok) {
            feedback = desktop.explain(failure) || qsTr("The routing profile could not be saved.")
            if (failure.line > 0) {
                const lines = draft.text.split("\n")
                const line = Math.min(failure.line - 1, lines.length - 1)
                const start = lines.slice(0, line).reduce((offset, text) => offset + text.length + 1, 0)
                draft.forceActiveFocus()
                draft.select(start, start + lines[line].length)
            }
            return
        }
        routeId = data.route
        feedback = qsTr("Routing profile saved")
        if (applyAfterSave) {
            backend.request("apply_routing", {route: routeId})
            close()
        }
    }

    onClosed: {
        closePreview()
        deleteConfirmation.close()
        inspectRequest = 0
        rulesets = []
    }

    Timer {
        id: hoverDelay
        interval: 240
        onTriggered: {
            if (!editor.hoveredLine || previewHover.hovered) return
            editor.previewLine = editor.hoveredLine
            preview.open()
            if (!editor.rulesets.length || editor.inspectedText !== draft.text) editor.inspect()
        }
    }

    Timer {
        id: leaveDelay
        interval: 260
        onTriggered: preview.close()
    }

    Timer {
        id: inspectDelay
        interval: 180
        onTriggered: editor.inspect()
    }

    Connections {
        target: backend
        function onEventReceived(name, event) {
            if (name === "state_changed" && ["routing", "connection", "all"].includes(event.domain)
                && editor.visible) {
                editor.inspectedText = ""
                editor.inspectRequest = 0
                if (preview.visible) inspectDelay.restart()
            }
        }
    }

    contentItem: ColumnLayout {
        spacing: 7

        RowLayout {
            Label { text: qsTr("Profile") }
            ComboBox {
                objectName: "routingProfilePicker"
                Layout.fillWidth: true
                model: editor.choices
                textRole: "name"
                currentIndex: editor.choices.findIndex(item => item.id === editor.routeId)
                enabled: !editor.busy
                onActivated: editor.choose(currentIndex)
            }
            Button {
                text: qsTr("Copy Help")
                onClicked: {
                    backend.copy(editor.guide + "\nCurrent configuration:\n" + draft.text)
                    editor.feedback = qsTr("Help and current draft copied")
                }
            }
        }
        TextField {
            id: routeName
            objectName: "routingProfileName"
            Layout.fillWidth: true
            placeholderText: qsTr("Profile name")
            readOnly: editor.builtin || editor.busy
        }
        Label {
            Layout.fillWidth: true
            visible: !editor.builtin && editor.duplicateName
            text: editor.routeId && !editor.saveRouteId
                ? qsTr("Choose a different name to save a new profile.")
                : qsTr("A routing profile with this name already exists.")
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
        }
        Label {
            text: qsTr("In [proxy] or [direct], use one rule per line, such as keyword:youtube.com, suffix:youtube.com or srs:URL. Hover over a ruleset link to preview it.")
            textFormat: Text.PlainText
            Layout.fillWidth: true
            wrapMode: Text.Wrap
        }
        ScrollView {
            id: rulesScroll
            Layout.fillWidth: true
            Layout.fillHeight: true
            contentWidth: availableWidth
            TextArea {
                id: draft
                objectName: "routingRules"
                textFormat: TextEdit.PlainText
                font.family: "monospace"
                readOnly: editor.builtin || editor.busy
                wrapMode: TextEdit.WrapAnywhere
                Accessible.name: qsTr("Routing rules")
                onTextChanged: {
                    editor.closePreview()
                    editor.inspectRequest = 0
                    editor.rulesets = []
                }
                HoverHandler {
                    onPointChanged: if (hovered) editor.hoverRuleset(point.position)
                    onHoveredChanged: if (hovered) editor.hoverRuleset(point.position)
                                     else editor.leaveRuleset()
                }
            }
        }
        Connections {
            target: rulesScroll.contentItem
            function onContentYChanged() { editor.closePreview() }
        }
        RowLayout {
            visible: editor.hasRulesets || editor.refreshOperation !== 0
            Button {
                objectName: "refreshRulesets"
                text: editor.refreshOperation ? qsTr("Cancel Ruleset Refresh") : qsTr("Refresh Rulesets")
                enabled: backend.ready && !editor.refreshRequest && (editor.hasRulesets || editor.refreshOperation)
                onClicked: {
                    if (editor.refreshOperation) backend.request("cancel", {operation: editor.refreshOperation})
                    else editor.refresh()
                }
            }
            BusyIndicator {
                running: editor.refreshOperation !== 0
                visible: running
                Layout.preferredWidth: 22
                Layout.preferredHeight: 22
            }
        }
        Label {
            Layout.fillWidth: true
            text: editor.feedback
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
            visible: text.length > 0
        }
    }

    Popup {
        id: preview
        objectName: "routingRulesetPreview"
        parent: Overlay.overlay
        z: editor.z + 1
        margins: 8
        modal: false
        focus: false
        closePolicy: Popup.CloseOnPressOutside
        readonly property real expandedHeight: Math.min(315, parent ? parent.height - 16 : 315)
        width: Math.min(540, parent ? parent.width - 16 : 540)
        height: editor.previewEntry?.rules ? expandedHeight : Math.min(100, expandedHeight)
        x: Math.max(margins, Math.min(editor.previewAnchor.x + 8, (parent?.width ?? width) - width - margins))
        y: editor.previewAnchor.y + expandedHeight + 4 <= (parent?.height ?? height) - margins
           ? editor.previewAnchor.y + 4 : Math.max(margins, editor.previewAnchor.y - height - 24)
        onClosed: {
            editor.previewLine = 0
            editor.hoveredLine = 0
        }

        contentItem: ColumnLayout {
            HoverHandler {
                id: previewHover
                onHoveredChanged: {
                    if (hovered) {
                        hoverDelay.stop()
                        leaveDelay.stop()
                    } else {
                        editor.leaveRuleset()
                    }
                }
            }
            RowLayout {
                Layout.fillWidth: true
                Label {
                    Layout.fillWidth: true
                    text: editor.draftLines[editor.previewLine - 1]?.trim() || ""
                    elide: Text.ElideMiddle
                    textFormat: Text.PlainText
                }
                Button {
                    objectName: "embedRuleset"
                    text: qsTr("Embed")
                    enabled: !draft.readOnly && editor.previewEntry !== null
                             && editor.previewEntry.rules !== null && editor.inspectedText === draft.text
                    onClicked: editor.embed(editor.previewEntry)
                }
            }
            ScrollView {
                Layout.fillWidth: true
                Layout.fillHeight: true
                contentWidth: availableWidth
                clip: true
                TextArea {
                    objectName: "resolvedRules"
                    text: editor.previewEntry === null ? (editor.inspectRequest ? qsTr("Loading ruleset preview…")
                        : qsTr("Ruleset preview unavailable."))
                        : editor.previewEntry.rules === null ? qsTr("Use Refresh Rulesets to load this link.")
                        : editor.previewEntry.rules || qsTr("This ruleset contains no rules.")
                    readOnly: true
                    selectByMouse: true
                    font.family: "monospace"
                    textFormat: TextEdit.PlainText
                    wrapMode: TextEdit.WrapAnywhere
                }
            }
        }
    }

    ConfirmDialog {
        id: deleteConfirmation
        objectName: "deleteRoutingConfirmation"
        parent: Overlay.overlay
        anchors.centerIn: parent
        width: Math.min(470, (parent?.width ?? 500) - 30)
        modal: true
        title: qsTr("Delete Routing Profile?")
        primaryButton: confirmDeleteButton
        property string savedName: ""
        contentItem: Label {
            text: qsTr("Delete “%1”?").arg(deleteConfirmation.savedName)
                + (editor.routeId === desktop.appliedPolicy ? "\n\n" + qsTr("Routing will switch to Proxy All.") : "")
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
        }
        footer: DialogButtonBox {
            standardButtons: Dialog.Cancel
            onRejected: deleteConfirmation.close()
            Button {
                id: confirmDeleteButton
                objectName: "confirmDeleteRouting"
                text: qsTr("Delete")
                icon.name: "edit-delete"
                enabled: backend.ready && !editor.busy
                DialogButtonBox.buttonRole: DialogButtonBox.DestructiveRole
                onClicked: {
                    deleteConfirmation.close()
                    editor.remove()
                }
            }
        }
    }

    footer: DialogButtonBox {
        Button {
            objectName: "deleteRouting"
            text: editor.deleteOperation ? qsTr("Cancel Deletion") : qsTr("Delete…")
            icon.name: editor.deleteOperation ? "process-stop" : "edit-delete"
            visible: !editor.builtin && editor.routeId !== ""
            enabled: backend.ready && !editor.requestId
            DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
            onClicked: {
                if (editor.deleteOperation) {
                    backend.request("cancel", {operation: editor.deleteOperation})
                } else {
                    editor.closePreview()
                    deleteConfirmation.savedName = editor.choices.find(item => item.id === editor.routeId)?.name
                        || editor.profileName
                    deleteConfirmation.open()
                }
            }
        }
        Button {
            id: saveButton
            objectName: "saveRouting"
            text: editor.routeId && editor.routeId === desktop.appliedPolicy
                  ? qsTr("Save as New") : qsTr("Save")
            visible: !editor.builtin
            enabled: editor.canSave
            DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
            onClicked: editor.save(false)
        }
        Button {
            id: applyButton
            objectName: "saveApplyRouting"
            text: editor.builtin ? qsTr("Apply") : qsTr("Save and Apply")
            enabled: editor.canSave
            DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
            onClicked: editor.save(true)
        }
        Button {
            text: qsTr("Close")
            DialogButtonBox.buttonRole: DialogButtonBox.RejectRole
        }
        onRejected: editor.close()
    }
}
