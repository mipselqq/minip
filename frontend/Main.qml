import QtQuick
import QtQuick.Controls
import QtQuick.Layouts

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

    header: ToolBar {
        RowLayout {
            anchors.fill: parent
            ToolButton {
                text: profileTable.grouped ? qsTr("Group View") : qsTr("List View")
                onClicked: profileTable.grouped = !profileTable.grouped
            }
            Label { text: desktop.status; Layout.fillWidth: true }
        }
    }

    ProfileView {
        anchors.fill: parent
        onActivation: profile => backend.request("connect", {profile: profile, mode: "proxy"})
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
