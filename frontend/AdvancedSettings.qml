import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

ConfirmDialog {
    id: dialog
    title: qsTr("Advanced Settings")
    primaryButton: applyButton

    property var currentSettings: ({})
    property var defaultSettings: ({})
    property string happAgent: ""
    property var draft: ({})
    property int requestId: 0
    property string error: ""
    readonly property var identity: draft.identity || ({})
    readonly property var defaultProbes: [
        {url: "https://api64.ipify.org/", expect: {type: "ip"}},
        {url: "https://api.ipify.org/?format=json", expect: {type: "json_ip", value: "ip"}}
    ]

    signal apply(var patch)
    signal openArchive(bool save)

    function edit() {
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

    function restore(keys, defaults) {
        const advertised = defaultSettings
        const patch = {}
        for (const key of keys)
            patch[key] = advertised[key] === undefined ? defaults[key] : advertised[key]
        draft = Object.assign({}, draft, patch)
    }

    function acceptsReply(id) { return id !== 0 && id === requestId }

    function handleReply(id, ok, failure) {
        if (!acceptsReply(id)) return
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

    contentItem: ColumnLayout {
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
                            value: dialog.draft.preferred_core || "xray"
                            model: [
                                {name: "Xray", value: "xray",
                                 recommendation: qsTr("Choose for XHTTP or Xray server pools."),
                                 feature: qsTr("Live reload for compatible profiles. Lowest RAM use in local benchmarks.")},
                                {name: "sing-box", value: "sing_box",
                                 recommendation: qsTr("Choose for Hysteria 2 or TUIC."),
                                 feature: qsTr("Lowest CPU use per GiB in local Hysteria 2 tests.")},
                                {name: "Mihomo", value: "mihomo",
                                 recommendation: qsTr("Choose for Snell, Mieru, or live reload with SOCKS5."),
                                 feature: qsTr("Used less CPU per GiB than Xray in local VLESS + TLS and SOCKS5 tests.")}
                            ]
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
                                Accessible.description: modelData.recommendation + "\n" + modelData.feature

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
                                        const root = dialog.parent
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
                        Button {
                            Layout.columnSpan: 2
                            Layout.alignment: Qt.AlignLeft
                            text: qsTr("Restore General Defaults")
                            onClicked: dialog.restore(["autostart", "preferred_core", "background_balancing"],
                                                       {autostart: false, preferred_core: "xray", background_balancing: false})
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
                            value: dialog.draft.refresh_interval_secs || 3600
                            onValueModified: dialog.update("refresh_interval_secs", value)
                            Accessible.name: qsTr("Subscription refresh interval in seconds")
                        }
                        Button {
                            Layout.columnSpan: 2
                            Layout.alignment: Qt.AlignLeft
                            text: qsTr("Restore Subscription Defaults")
                            onClicked: dialog.restore(["auto_refresh", "honor_source_interval", "refresh_interval_secs"],
                                                       {auto_refresh: false, honor_source_interval: true, refresh_interval_secs: 3600})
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
                            value: dialog.draft.ruleset_refresh_interval_secs || 3600
                            onValueModified: dialog.update("ruleset_refresh_interval_secs", value)
                            Accessible.name: qsTr("Ruleset refresh interval in seconds")
                        }
                        Button {
                            objectName: "restoreRoutingDefaults"
                            Layout.columnSpan: 2
                            Layout.alignment: Qt.AlignLeft
                            text: qsTr("Restore Routing Defaults")
                            onClicked: dialog.restore(["auto_refresh_rulesets", "ruleset_refresh_interval_secs"],
                                                       {auto_refresh_rulesets: false, ruleset_refresh_interval_secs: 3600})
                        }
                        FormDivider { Layout.columnSpan: 2 }
                        Label { text: qsTr("GET headers multiplier (×)"); wrapMode: Text.Wrap }
                        MultiplierBox {
                            value: Math.round((dialog.draft.deadline_multipliers?.headers ?? 2) * 10)
                            Accessible.name: qsTr("GET headers deadline multiplier")
                            onValueModified: dialog.update("deadline_multipliers", Object.assign(
                                {}, dialog.draft.deadline_multipliers, {headers: value / 10}))
                        }
                        Label { text: qsTr("Download body multiplier (×)"); wrapMode: Text.Wrap }
                        MultiplierBox {
                            value: Math.round((dialog.draft.deadline_multipliers?.body ?? 2) * 10)
                            Accessible.name: qsTr("Download body deadline multiplier")
                            onValueModified: dialog.update("deadline_multipliers", Object.assign(
                                {}, dialog.draft.deadline_multipliers, {body: value / 10}))
                        }
                        Button {
                            Layout.columnSpan: 2
                            Layout.alignment: Qt.AlignLeft
                            text: qsTr("Restore Deadline Defaults")
                            onClicked: dialog.restore(["deadline_multipliers"],
                                                       {deadline_multipliers: {headers: 2, body: 2}})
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
                        Button {
                            text: qsTr("Restore Verification Defaults")
                            onClicked: dialog.restore(["probes"], {probes: dialog.defaultProbes})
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
                    Button {
                        text: qsTr("Restore Identity Defaults")
                        onClicked: dialog.restore(["identity"], {identity: Object.assign({}, dialog.identity, {
                            preset: "happ_linux", custom_user_agent: "", device_headers: true,
                            model: "Desktop", os: "Linux", os_version: "Linux", http: "auto", tls: "auto"
                        })})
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
