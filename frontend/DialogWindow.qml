import QtQuick
import QtQuick.Controls

ApplicationWindow {
    id: dialog
    flags: Qt.Dialog
    modality: Qt.WindowModal
    minimumWidth: 620
    minimumHeight: 420

    required property Item primaryButton
    property bool confirmOnEnter: true
    property bool canClose: true
    readonly property bool acceptsShortcuts: desktop.focusWindow === dialog && !Overlay.overlay.visible
    signal aboutToOpen()

    function open() {
        aboutToOpen()
        desktop.positionDialog(dialog)
        show()
        requestActivate()
    }

    onClosing: function(event) {
        if (!canClose) {
            event.accepted = false
            return
        }
        if (active && transientParent.visible) transientParent.requestActivate()
    }

    ConfirmShortcut {
        enabled: dialog.acceptsShortcuts && dialog.confirmOnEnter
        primaryButton: dialog.primaryButton
        footer: dialog.footer
    }

    Shortcut {
        sequence: "Escape"
        enabled: dialog.acceptsShortcuts
        onActivated: dialog.close()
    }
}
