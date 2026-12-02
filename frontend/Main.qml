import QtQuick
import QtQuick.Controls

ApplicationWindow {
    id: window
    visible: !startInTray || !desktop.trayAvailable
    title: "minip"
    width: 1100
    height: 680

    onClosing: function(close) {
        close.accepted = false
        if (desktop.trayAvailable)
            hide()
        else
            backend.shutdown(false)
    }

    Label {
        anchors.centerIn: parent
        text: desktop.status
    }

    Connections {
        target: desktop
        function onShowWindow() {
            window.show()
            window.raise()
            window.requestActivate()
        }
        function onCloseApplication(restart) { backend.shutdown(restart) }
    }
}
