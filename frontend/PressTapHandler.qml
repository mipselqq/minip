import QtQuick

TapHandler {
    signal activated(point position, int modifiers)
    property bool activatedOnPress: false

    onPressedChanged: {
        if (!pressed) return
        const device = point.device?.type
        activatedOnPress = device === PointerDevice.Mouse || device === PointerDevice.TouchPad
        if (activatedOnPress) activated(point.position, point.modifiers)
    }
    onTapped: if (!activatedOnPress) activated(point.position, point.modifiers)
}
