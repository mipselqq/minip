import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

DialogWindow {
    id: dialog
    width: 780
    height: 660
    title: qsTr("Advanced Settings")
    primaryButton: applyButton

    property var currentSettings: ({})
    property int contextRequest: 0
    property var context: null
    readonly property string happAgent: context?.happ_user_agent || ""
    property var draft: ({})
    property int requestId: 0
    property string error: ""
    readonly property var identity: draft.identity || ({})
    signal apply(var patch)
    signal openArchive(bool save)

    function edit() {
        context = null
        contextRequest = backend.request("settings_context")
        draft = Object.assign({}, currentSettings)
        error = ""
        requestId = 0
        tabs.currentIndex = 0
        open()
    }

    function update(key, value) {
        const patch = {}
        patch[key] = value
        draft = Object.assign({}, draft, patch)
    }

    function updateIdentity(key, value) {
        const patch = {}
        patch[key] = value
        update("identity", Object.assign({}, identity, patch))
    }

    function updateProbe(index, value) {
        const probes = (draft.probes || []).slice()
        if (value) probes[index] = Object.assign({}, probes[index], value)
        else probes.splice(index, 1)
        update("probes", probes)
    }

    component RestoreButton: Button {
        required property var keys
        enabled: !!dialog.context && keys.every(key => dialog.context.defaults[key] !== undefined)
        onClicked: {
            if (!enabled) return
            const patch = {}
            for (const key of keys)
                patch[key] = dialog.context.defaults[key]
            dialog.draft = Object.assign({}, dialog.draft, patch)
        }
    }

    function acceptsReply(id) { return id !== 0 && (id === requestId || id === contextRequest) }

    function handleReply(id, ok, data, failure) {
        if (!acceptsReply(id)) return
        if (id === contextRequest) {
            contextRequest = 0
            if (ok) context = data
            else error = desktop.explain(failure) || qsTr("Could not load default settings.")
            return
        }
        requestId = 0
        if (ok) close()
        else error = desktop.explain(failure) || qsTr("Settings could not be applied.")
    }

    component ChoiceBox: ComboBox {
        textRole: "name"
        valueRole: "value"
        property string value: ""
        currentIndex: model ? model.findIndex(option => option.value === value) : -1
        onActivated: valueEdited(currentValue)
        signal valueEdited(string value)
    }

    component IntervalBox: SpinBox {
        from: 60
        to: 31536000
        stepSize: 60
        editable: true
        Layout.fillWidth: true
    }

    component MultiplierBox: SpinBox {
        id: multiplier
        from: 10
        to: 1000
        editable: true
        Layout.fillWidth: true
        validator: DoubleValidator {
            bottom: 1
            top: 100
            decimals: 1
            notation: DoubleValidator.StandardNotation
            locale: multiplier.locale.name
        }
        textFromValue: (value, locale) => (value / 10).toLocaleString(locale, "f", 1)
        valueFromText: (text, locale) => Math.round(Number.fromLocaleString(locale, text) * 10)
    }

    component FormDivider: ToolSeparator {
        orientation: Qt.Horizontal
        Layout.fillWidth: true
        verticalPadding: 0
    }

    ColumnLayout {
        anchors.fill: parent
        anchors.margins: 12
        spacing: 8

        TabBar {
            id: tabs
            objectName: "settingsTabs"
            Layout.fillWidth: true
            TabButton { text: qsTr("General") }
            TabButton { text: qsTr("Verification") }
            TabButton { text: qsTr("Subscription Identity") }
            TabButton { text: qsTr("Application State") }
        }

        StackLayout {
            Layout.fillWidth: true
            Layout.fillHeight: true
            currentIndex: tabs.currentIndex
            enabled: dialog.requestId === 0

            ScrollView {
                id: generalPage
                contentWidth: availableWidth
                ColumnLayout {
                    width: generalPage.availableWidth
                    GridLayout {
                        columns: 2
                        rowSpacing: 8
                        columnSpacing: 8
                        Layout.fillWidth: false
                        Layout.alignment: Qt.AlignLeft
                        Layout.maximumWidth: generalPage.availableWidth
                        CheckBox {
                            Layout.columnSpan: 2
                            text: qsTr("Autostart")
                            checked: !!dialog.draft.autostart
                            onToggled: dialog.update("autostart", checked)
                        }
                        Label { text: qsTr("Preferred core"); wrapMode: Text.Wrap }
                        ChoiceBox {
                            id: preferredCore
                            objectName: "preferredCore"
                            Layout.fillWidth: true
                            value: dialog.draft.preferred_core || ""
                            model: backend.catalog.cores || []
                            Accessible.name: qsTr("Preferred core")
                            onValueEdited: value => dialog.update("preferred_core", value)

                            delegate: MenuItem {
                                id: coreOption
                                required property int index
                                required property var modelData
                                objectName: "coreOption_" + modelData.value
                                width: preferredCore.popup.availableWidth
                                text: modelData.name
                                font: preferredCore.font
                                highlighted: index === preferredCore.highlightedIndex
                                hoverEnabled: true
                                Accessible.description: modelData.description

                                ToolTip {
                                    id: coreTip
                                    objectName: "coreOptionTip"
                                    parent: coreOption
                                    closePolicy: Popup.NoAutoClose
                                    visible: coreOption.hovered && preferredCore.popup.opened
                                    delay: 400
                                    readonly property int gap: 6
                                    readonly property int maximumWidth: 250
                                    property real widthLimit: maximumWidth
                                    x: coreOption.width + gap
                                    y: (coreOption.height - height) / 2
                                    width: Math.min(implicitWidth, widthLimit)
                                    onAboutToShow: {
                                        const root = dialog.contentItem
                                        if (root) {
                                            const start = coreOption.mapToItem(root, coreOption.width + gap, 0)
                                            widthLimit = Math.min(maximumWidth, Math.max(1, root.width - start.x - rightMargin))
                                        }
                                    }
                                    text: coreOption.Accessible.description
                                    contentItem: Label {
                                        text: coreTip.text
                                        textFormat: Text.PlainText
                                        font: coreTip.font
                                        color: coreTip.palette.toolTipText
                                        wrapMode: Text.Wrap
                                    }
                                }
                            }
                        }
                        CheckBox {
                            objectName: "backgroundBalancing"
                            Layout.columnSpan: 2
                            text: qsTr("Background Balancing")
                            checked: !!dialog.draft.background_balancing
                            onToggled: dialog.update("background_balancing", checked)
                            ToolTip.visible: hovered
                            ToolTip.text: qsTr("Probe servers in Xray pools. When off, use the pool’s configured fallback server. Applying this change reconnects an active pool.")
                        }
                        CheckBox {
                            objectName: "blockQuic"
                            Layout.columnSpan: 2
                            text: qsTr("Block QUIC")
                            checked: !!dialog.draft.block_quic
                            onToggled: dialog.update("block_quic", checked)
                            Accessible.description: qsTr("Block UDP port 443 only for destinations routed through the proxy. Direct traffic is unaffected. Apps can fall back to HTTP/2 if supported.")
                            ToolTip.visible: hovered
                            ToolTip.text: Accessible.description
                        }
                        Label { text: qsTr("Refresh parallelism"); wrapMode: Text.Wrap }
                        SpinBox {
                            objectName: "refreshParallelism"
                            Layout.fillWidth: true
                            from: 1
                            to: dialog.context?.max_refresh_parallelism ?? dialog.draft.refresh_parallelism ?? from
                            value: dialog.draft.refresh_parallelism ?? from
                            enabled: !!dialog.context?.max_refresh_parallelism
                            editable: true
                            onValueModified: dialog.update("refresh_parallelism", value)
                            Accessible.name: qsTr("Refresh parallelism")
                            ToolTip.visible: hovered
                            ToolTip.text: qsTr("Maximum number of subscription and ruleset requests in each batch.")
                        }
                        RestoreButton {
                            objectName: "restoreGeneralDefaults"
                            Layout.columnSpan: 2
                            Layout.alignment: Qt.AlignLeft
                            text: qsTr("Restore General Defaults")
                            keys: ["autostart", "preferred_core", "background_balancing", "block_quic", "refresh_parallelism"]
                        }
                        FormDivider { Layout.columnSpan: 2 }
                        CheckBox {
                            Layout.columnSpan: 2
                            text: qsTr("Refresh subscriptions automatically")
                            checked: !!dialog.draft.auto_refresh
                            onToggled: dialog.update("auto_refresh", checked)
                        }
                        CheckBox {
                            Layout.columnSpan: 2
                            text: qsTr("Honor the subscription’s advertised update interval")
                            checked: !!dialog.draft.honor_source_interval
                            onToggled: dialog.update("honor_source_interval", checked)
                        }
                        Label { text: qsTr("Subscription refresh interval (seconds)"); wrapMode: Text.Wrap }
                        IntervalBox {
                            value: dialog.draft.refresh_interval_secs ?? from
                            onValueModified: dialog.update("refresh_interval_secs", value)
                            Accessible.name: qsTr("Subscription refresh interval in seconds")
                        }
                        RestoreButton {
                            Layout.columnSpan: 2
                            Layout.alignment: Qt.AlignLeft
                            text: qsTr("Restore Subscription Defaults")
                            keys: ["auto_refresh", "honor_source_interval", "refresh_interval_secs"]
                        }
                        FormDivider { Layout.columnSpan: 2 }
                        CheckBox {
                            objectName: "autoRefreshRulesets"
                            Layout.columnSpan: 2
                            text: qsTr("Refresh sing-box rulesets automatically")
                            checked: !!dialog.draft.auto_refresh_rulesets
                            onToggled: dialog.update("auto_refresh_rulesets", checked)
                        }
                        Label { text: qsTr("Ruleset refresh interval (seconds)"); wrapMode: Text.Wrap }
                        IntervalBox {
                            objectName: "rulesetRefreshInterval"
                            value: dialog.draft.ruleset_refresh_interval_secs ?? from
                            onValueModified: dialog.update("ruleset_refresh_interval_secs", value)
                            Accessible.name: qsTr("Ruleset refresh interval in seconds")
                        }
                        RestoreButton {
                            objectName: "restoreRoutingDefaults"
                            Layout.columnSpan: 2
                            Layout.alignment: Qt.AlignLeft
                            text: qsTr("Restore Routing Defaults")
                            keys: ["auto_refresh_rulesets", "ruleset_refresh_interval_secs"]
                        }
                        FormDivider { Layout.columnSpan: 2 }
                        Label { text: qsTr("GET headers multiplier (×)"); wrapMode: Text.Wrap }
                        MultiplierBox {
                            value: Math.round((dialog.draft.deadline_multipliers?.headers ?? 1) * 10)
                            Accessible.name: qsTr("GET headers deadline multiplier")
                            onValueModified: dialog.update("deadline_multipliers", Object.assign(
                                {}, dialog.draft.deadline_multipliers, {headers: value / 10}))
                        }
                        Label { text: qsTr("Download body multiplier (×)"); wrapMode: Text.Wrap }
                        MultiplierBox {
                            value: Math.round((dialog.draft.deadline_multipliers?.body ?? 1) * 10)
                            Accessible.name: qsTr("Download body deadline multiplier")
                            onValueModified: dialog.update("deadline_multipliers", Object.assign(
                                {}, dialog.draft.deadline_multipliers, {body: value / 10}))
                        }
                        RestoreButton {
                            Layout.columnSpan: 2
                            Layout.alignment: Qt.AlignLeft
                            text: qsTr("Restore Deadline Defaults")
                            keys: ["deadline_multipliers"]
                        }
                    }
                }
            }

            ScrollView {
                contentWidth: availableWidth
                ColumnLayout {
                    width: parent.width
                    spacing: 10
                    Repeater {
                        objectName: "probeEditors"
                        model: (dialog.draft.probes || []).length
                        ColumnLayout {
                            id: probe
                            required property int index
                            readonly property var value: dialog.draft.probes[index]
                            Layout.fillWidth: true
                            spacing: 8

                            FormDivider { visible: probe.index > 0 }

                            RowLayout {
                                TextField {
                                    Layout.fillWidth: true
                                    placeholderText: qsTr("HTTPS verification service URL")
                                    Accessible.name: qsTr("Verification service %1 URL").arg(probe.index + 1)
                                    text: probe.value.url
                                    onTextEdited: dialog.updateProbe(probe.index, {url: text})
                                }
                                Button {
                                    text: qsTr("Remove")
                                    enabled: dialog.draft.probes.length > 1
                                    onClicked: dialog.updateProbe(probe.index, null)
                                }
                            }
                            RowLayout {
                                ChoiceBox {
                                    id: expectation
                                    objectName: "probeExpectation"
                                    value: probe.value.expect.type
                                    model: [{name: qsTr("Plain IP address"), value: "ip"},
                                            {name: qsTr("JSON IP field"), value: "json_ip"},
                                            {name: qsTr("Exact response body"), value: "exact_body"}]
                                    Accessible.name: qsTr("Expected response")
                                    onValueEdited: value => dialog.updateProbe(probe.index, {
                                        expect: value === "ip" ? {type: value} : {type: value, value: ""}
                                    })
                                }
                                TextField {
                                    Layout.fillWidth: true
                                    visible: expectation.value !== "ip"
                                    placeholderText: expectation.value === "json_ip" ? qsTr("IP field") : qsTr("Expected body")
                                    Accessible.name: placeholderText
                                    text: probe.value.expect.value || ""
                                    onTextEdited: dialog.updateProbe(probe.index, {
                                        expect: {type: expectation.value, value: text}
                                    })
                                }
                            }
                        }
                    }
                    RowLayout {
                        Button {
                            text: qsTr("Add Service")
                            enabled: (dialog.draft.probes || []).length < 16
                            onClicked: dialog.update("probes", (dialog.draft.probes || []).concat([
                                {url: "", expect: {type: "ip"}}
                            ]))
                        }
                        RestoreButton {
                            text: qsTr("Restore Verification Defaults")
                            keys: ["probes"]
                        }
                    }
                }
            }

            ScrollView {
                contentWidth: availableWidth
                ColumnLayout {
                    width: parent.width
                    spacing: 8
                    RowLayout {
                        Label { text: qsTr("Client identity") }
                        ChoiceBox {
                            value: dialog.identity.preset || "happ_linux"
                            model: [{name: qsTr("Happ Desktop (Linux)"), value: "happ_linux"},
                                    {name: qsTr("Custom"), value: "custom"}]
                            Accessible.name: qsTr("Client identity")
                            onValueEdited: value => dialog.updateIdentity("preset", value)
                        }
                    }
                    TextField {
                        visible: dialog.identity.preset === "custom"
                        Layout.fillWidth: true
                        placeholderText: qsTr("Custom User-Agent")
                        Accessible.name: placeholderText
                        text: dialog.identity.custom_user_agent || ""
                        onTextEdited: dialog.updateIdentity("custom_user_agent", text)
                    }
                    Label {
                        Layout.fillWidth: true
                        wrapMode: Text.WrapAnywhere
                        textFormat: Text.PlainText
                        text: {
                            const effective = dialog.identity.preset === "custom" ? dialog.identity.custom_user_agent
                              : dialog.happAgent
                            return effective ? qsTr("Effective User-Agent: %1").arg(effective)
                                             : qsTr("The effective User-Agent appears after applying settings.")
                        }
                    }
                    CheckBox {
                        text: qsTr("Send device headers")
                        checked: !!dialog.identity.device_headers
                        onToggled: dialog.updateIdentity("device_headers", checked)
                    }
                    GridLayout {
                        id: deviceFields
                        columns: 2
                        columnSpacing: 8
                        rowSpacing: 8
                        Layout.fillWidth: true
                        readonly property var fields: [["hwid", qsTr("Hardware ID")], ["model", qsTr("Model")],
                                                       ["os", qsTr("Operating system")], ["os_version", qsTr("OS version")]]
                        Repeater {
                            model: deviceFields.fields
                            Label {
                                required property int index
                                required property var modelData
                                Layout.row: index
                                Layout.column: 0
                                text: modelData[1]
                            }
                        }
                        Repeater {
                            model: deviceFields.fields
                            TextField {
                                required property int index
                                required property var modelData
                                Layout.row: index
                                Layout.column: 1
                                Layout.fillWidth: true
                                Accessible.name: modelData[1]
                                text: dialog.identity[modelData[0]] || ""
                                onTextEdited: dialog.updateIdentity(modelData[0], text)
                            }
                        }
                        Label { Layout.row: deviceFields.fields.length; Layout.column: 0; text: qsTr("HTTP version") }
                        ChoiceBox {
                            Layout.row: deviceFields.fields.length
                            Layout.column: 1
                            value: dialog.identity.http || "auto"
                            model: [{name: qsTr("Auto"), value: "auto"}, {name: "HTTP/1.1", value: "http1"},
                                    {name: "HTTP/2", value: "http2"}]
                            Accessible.name: qsTr("HTTP version")
                            onValueEdited: value => dialog.updateIdentity("http", value)
                        }
                        Label { Layout.row: deviceFields.fields.length + 1; Layout.column: 0; text: qsTr("TLS version") }
                        ChoiceBox {
                            Layout.row: deviceFields.fields.length + 1
                            Layout.column: 1
                            value: dialog.identity.tls || "auto"
                            model: [{name: qsTr("Auto"), value: "auto"}, {name: "TLS 1.2", value: "tls12"},
                                    {name: "TLS 1.3", value: "tls13"}]
                            Accessible.name: qsTr("TLS version")
                            onValueEdited: value => dialog.updateIdentity("tls", value)
                        }
                    }
                    RestoreButton {
                        text: qsTr("Restore Identity Defaults")
                        keys: ["identity"]
                    }
                }
            }

            ColumnLayout {
                spacing: 8
                Button {
                    id: importState
                    Layout.preferredWidth: Math.max(implicitWidth, exportState.implicitWidth)
                    text: qsTr("Import Application State…")
                    enabled: backend.ready
                    onClicked: dialog.openArchive(false)
                }
                Button {
                    id: exportState
                    Layout.preferredWidth: Math.max(implicitWidth, importState.implicitWidth)
                    text: qsTr("Export Application State…")
                    enabled: backend.ready
                    onClicked: dialog.openArchive(true)
                }
                Label {
                    text: qsTr("Application state archives contain credentials.")
                    textFormat: Text.PlainText
                    Layout.fillWidth: true
                    wrapMode: Text.Wrap
                }
                Item { Layout.fillHeight: true }
            }
        }

        Label {
            Layout.fillWidth: true
            visible: text.length > 0
            text: dialog.error
            textFormat: Text.PlainText
            wrapMode: Text.Wrap
        }
    }

    footer: DialogButtonBox {
        Button {
            id: applyButton
            visible: tabs.currentIndex !== 3
            text: qsTr("Apply")
            enabled: backend.ready && dialog.requestId === 0
            DialogButtonBox.buttonRole: DialogButtonBox.ActionRole
            onClicked: {
                dialog.error = ""
                dialog.apply(dialog.draft)
            }
        }
        Button {
            text: qsTr("Close")
            DialogButtonBox.buttonRole: DialogButtonBox.RejectRole
        }
        onRejected: dialog.close()
    }
}
