import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

DialogWindow {
    id: dialog
    default property alias contents: body.data
    property int primaryStandardButton: DialogButtonBox.Ok
    signal accepted()
    signal closed()

    minimumWidth: 320
    minimumHeight: Math.ceil(Math.min(340, body.implicitHeight) + 2 * scroll.anchors.margins + footer.implicitHeight)
    height: minimumHeight
    primaryButton: visible ? footer.standardButton(primaryStandardButton) : null
    // Measure wrapped text before centering and showing the window.
    onAboutToOpen: body.ensurePolished()
    onVisibleChanged: if (!visible) closed()
    onActiveChanged: {
        if (!active && visible && canClose) close()
    }

    ScrollView {
        id: scroll
        anchors.fill: parent
        anchors.margins: 12
        contentWidth: availableWidth
        contentHeight: body.implicitHeight
        clip: true

        ColumnLayout {
            id: body
            width: scroll.availableWidth
        }
    }

    footer: DialogButtonBox {
        standardButtons: dialog.primaryStandardButton | DialogButtonBox.Cancel
        onAccepted: {
            if (dialog.confirmOnEnter) {
                dialog.accepted()
                dialog.close()
            }
        }
        onRejected: dialog.close()
    }
}
