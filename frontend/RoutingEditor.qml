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
    property bool applyAfterSave: false
    property string feedback: ""
    property bool builtin: routeId === "direct_all" || routeId === "proxy_all"
    readonly property string guide: "Apply the requested edits to the current configuration below. Preserve unrelated rules and their order. Return the complete updated profile as plain text.\n"
           + "Start with \"default direct\" (host network) or \"default proxy\" (selected VPN server).\n"
           + "For exceptions, use [proxy] or [direct], then one keyword:TEXT or ip:ADDRESS/CIDR per line.\n"
           + "TEXT is a nonempty literal substring of the destination hostname, matched case-insensitively.\n"
           + "ip: matches a destination IPv4 or IPv6 address or CIDR range without triggering DNS resolution.\n"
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
        routeId = profile.id
        routeName.text = routeId ? profile.name : ""
        draft.text = profile.text !== undefined ? profile.text
                   : routeId === "direct_all" ? "default direct"
                   : routeId === "proxy_all" ? "default proxy" : "default direct\n"
        feedback = ""
    }

    function save(apply) {
        feedback = ""
        if (builtin) {
            backend.request("apply_routing", {route: routeId})
            close()
            return
        }
        applyAfterSave = apply
        requestId = backend.request("save_routing", {
            route: routeId && routeId !== desktop.appliedPolicy ? routeId : null,
            name: routeName.text.trim(),
            text: draft.text
        })
    }

    function acceptsReply(id) { return id !== 0 && id === requestId }

    // Main routes this before the editor clears its request ID.
    function handleReply(id, ok, data, failure) {
        if (!acceptsReply(id)) return
        requestId = 0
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

    contentItem: ColumnLayout {
        spacing: 7

        RowLayout {
            Label { text: qsTr("Profile") }
            ComboBox {
                Layout.fillWidth: true
                model: editor.choices
                textRole: "name"
                currentIndex: editor.choices.findIndex(item => item.id === editor.routeId)
                enabled: !editor.requestId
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
            Layout.fillWidth: true
            placeholderText: qsTr("Profile name")
            readOnly: editor.builtin || !!editor.requestId
        }
        Label {
            text: qsTr("Example: default direct, then [proxy], then keyword:youtube.com or ip:192.0.2.0/24 on separate lines.")
            textFormat: Text.PlainText
            Layout.fillWidth: true
            wrapMode: Text.Wrap
        }
        ScrollView {
            Layout.fillWidth: true
            Layout.fillHeight: true
            contentWidth: availableWidth
            TextArea {
                id: draft
                objectName: "routingRules"
                textFormat: TextEdit.PlainText
                font.family: "monospace"
                readOnly: editor.builtin || !!editor.requestId
                wrapMode: TextEdit.WrapAnywhere
                Accessible.name: qsTr("Routing rules")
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

    footer: DialogButtonBox {
        Button {
            id: saveButton
            text: editor.routeId && editor.routeId === desktop.appliedPolicy
                  ? qsTr("Save as New") : qsTr("Save")
            visible: !editor.builtin
            enabled: backend.ready && !editor.requestId && routeName.text.trim() !== ""
            DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
            onClicked: editor.save(false)
        }
        Button {
            id: applyButton
            text: editor.builtin ? qsTr("Apply") : qsTr("Save and Apply")
            enabled: backend.ready && !editor.requestId && routeName.text.trim() !== ""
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
