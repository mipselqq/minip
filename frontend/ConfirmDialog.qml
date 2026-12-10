import QtQuick
import QtQuick.Controls

Dialog {
    id: dialog
    focus: true

    property Item primaryButton: null
    property int primaryStandardButton: Dialog.Ok
    property bool confirmOnEnter: true

    Shortcut {
        sequences: ["Return", "Enter"]
        enabled: dialog.opened && dialog.activeFocus && dialog.confirmOnEnter
        autoRepeat: false
        onActivated: {
            const focused = dialog.contentItem.Window.window?.activeFocusItem
            let button = dialog.primaryButton || dialog.standardButton(dialog.primaryStandardButton)
            // Tab focus on a footer button is an explicit choice.
            if (focused && typeof focused.clicked === "function") {
                for (let item = focused.parent; item; item = item.parent) {
                    if (item === dialog.footer) {
                        button = focused
                        break
                    }
                }
            }
            if (button && button.visible && button.enabled) {
                button.forceActiveFocus()
                if (button.enabled)
                    button.clicked()
            }
        }
    }
}
