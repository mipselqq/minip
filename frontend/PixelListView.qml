import QtQuick

ListView {
    id: view
    property real wheelStep: 24
    property real wheelMultiplier: 1
    signal wheelScrolled()

    boundsBehavior: Flickable.StopAtBounds
    maximumFlickVelocity: 0

    function scrollPixels(event) {
        if (event.phase === Qt.ScrollMomentum) return
        const precise = !!(event.pixelDelta.x || event.pixelDelta.y)
        const units = precise ? event.pixelDelta : event.angleDelta
        const scale = wheelMultiplier * (precise ? 1 : Qt.styleHints.wheelScrollLines * wheelStep / 120)
        let dx = units.x
        let dy = units.y
        if (event.modifiers & Qt.ShiftModifier && !dx) {
            dx = dy
            dy = 0
        }

        const x = Math.max(originX, Math.min(originX + Math.max(0, contentWidth - width),
                                            contentX - dx * scale))
        const y = Math.max(originY, Math.min(originY + Math.max(0, contentHeight - height),
                                            contentY - dy * scale))
        if (x === contentX && y === contentY) return
        contentX = x
        contentY = y
        wheelScrolled()
    }

    WheelHandler {
        target: null
        acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
        onWheel: event => view.scrollPixels(event)
    }
    WheelHandler {
        target: null
        orientation: Qt.Horizontal
        acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
        onWheel: event => view.scrollPixels(event)
    }
}
