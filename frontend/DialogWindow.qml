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
    readonly property bool acceptsShortcuts: active && !Overlay.overlay.visible

    function open() {
        desktop.positionDialog(dialog)
        show()
        requestActivate()
    }

    onClosing: if (active && transientParent.visible) transientParent.requestActivate()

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
