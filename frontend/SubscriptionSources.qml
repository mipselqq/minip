import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

DialogWindow {
    id: dialog
    title: qsTr("Subscription Sources")
    width: 560
    minimumWidth: 500
    // Manual groups also host the removal confirmation.
    minimumHeight: group && !managed ? 220 : 120
    primaryButton: closeButton

    required property bool managed
    required property bool removingSource
    property string group: ""
    readonly property var sources: group ? (backend.state.sources || []).filter(source => source.group === group) : []
    signal removeRequested(string sourceId, string label)

    function edit(id) {
        group = id
        if (!sources.length) return
        sourceList.forceLayout()
        sourceList.positionViewAtBeginning()
        height = Math.max(minimumHeight, Math.min(360, Math.ceil(sourceList.contentHeight)
                                                 + 2 * sourceList.anchors.margins + buttons.implicitHeight))
        open()
    }

    onSourcesChanged: if (visible && !sources.length) close()
    onVisibleChanged: if (!visible && sources.length) group = ""

    PixelListView {
        id: sourceList
        objectName: "sourceList"
        anchors.fill: parent
        anchors.margins: 12
        readonly property int scrollbarGutter: contentHeight > height ? Math.ceil(sourceScroll.implicitWidth) : 0
        wheelStep: count ? contentHeight / count : 24
        model: dialog.sources
        clip: true
        ScrollBar.vertical: ScrollBar {
            id: sourceScroll
            policy: ScrollBar.AsNeeded
        }
        delegate: Item {
            id: source
            required property var modelData
            required property int index
            width: sourceList.width - sourceList.scrollbarGutter
            height: sourceRow.implicitHeight + 2 * sourceRow.spacing
            RowLayout {
                id: sourceRow
                anchors.fill: parent
                anchors.topMargin: spacing
                anchors.bottomMargin: spacing
                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 2
                    Label {
                        id: sourceTitle
                        Layout.fillWidth: true
                        textFormat: Text.PlainText
                        text: source.modelData.label || qsTr("Source %1").arg(source.index + 1)
                        elide: Text.ElideRight
                    }
                    Label {
                        Layout.fillWidth: true
                        text: source.modelData.last_refresh
                              ? qsTr("Updated %1").arg(new Date(source.modelData.last_refresh * 1000).toLocaleString(Qt.locale(), Locale.ShortFormat))
                              : qsTr("No recorded refresh")
                        elide: Text.ElideRight
                    }
                }
                CheckBox {
                    objectName: "automaticUpdates"
                    text: qsTr("Automatic updates")
                    enabled: backend.ready
                    checked: source.modelData.automatic
                    onToggled: backend.request("source_automatic", {source: source.modelData.id, enabled: checked})
                }
                Button {
                    objectName: "refreshSource"
                    text: qsTr("Refresh")
                    enabled: backend.ready
                    onClicked: backend.request("refresh", {source: source.modelData.id})
                }
                Button {
                    objectName: "removeSource"
                    text: qsTr("Remove…")
                    icon.name: "edit-delete"
                    enabled: backend.ready && !dialog.removingSource
                    visible: !dialog.managed
                    onClicked: dialog.removeRequested(source.modelData.id, sourceTitle.text)
                }
            }
            ToolSeparator {
                orientation: Qt.Horizontal
                verticalPadding: 0
                anchors.bottom: parent.bottom
                width: parent.width
                visible: source.index + 1 < sourceList.count
            }
        }
    }

    footer: DialogButtonBox {
        id: buttons
        Button {
            id: closeButton
            text: qsTr("Close")
            DialogButtonBox.buttonRole: DialogButtonBox.RejectRole
        }
        onRejected: dialog.close()
    }
}
