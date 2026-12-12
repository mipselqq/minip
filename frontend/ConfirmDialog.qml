import QtQuick
import QtQuick.Controls

Dialog {
    id: dialog
    focus: true

    property Item primaryButton: null
    property int primaryStandardButton: Dialog.Ok
    property bool confirmOnEnter: true

    ConfirmShortcut {
        enabled: dialog.opened && dialog.activeFocus && dialog.confirmOnEnter
        primaryButton: enabled ? dialog.primaryButton || dialog.standardButton(dialog.primaryStandardButton) : null
        footer: dialog.footer
    }
}
