import QtQuick

Shortcut {
    required property Item primaryButton
    required property Item footer

    sequences: ["Return", "Enter"]
    autoRepeat: false
    onActivated: {
        const focused = footer?.Window.window?.activeFocusItem
        let button = primaryButton
        // Tab focus on a footer button is an explicit choice.
        if (focused && typeof focused.clicked === "function") {
            for (let item = focused.parent; item; item = item.parent) {
                if (item === footer) {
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
